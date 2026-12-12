//! A portable, authenticated snapshot. Neither a provider URL nor a title is a wire field.
use crate::{generated_proto::SyncFile, sql};
use anyhow::{Result, ensure};
use ring::{
    aead, hmac,
    rand::{SecureRandom, SystemRandom},
};
use rusqlite::{Transaction, params};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

const HEADER: &[u8] = b"brenTV-sync-1";
const MAX: usize = 8 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
struct Entry {
    favorite: i64,
    watched: Option<i64>,
    seconds: Option<i64>,
}

type State = BTreeMap<String, Entry>;

fn key(code: &[u8; 16], purpose: &[u8]) -> hmac::Tag {
    hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, code), purpose)
}

fn cipher(code: &[u8; 16]) -> aead::LessSafeKey {
    aead::LessSafeKey::new(
        aead::UnboundKey::new(
            &aead::CHACHA20_POLY1305,
            key(code, b"brenTV file v1").as_ref(),
        )
        .expect("HMAC-SHA256 returns a 32-byte key"),
    )
}

fn decrypt(code: &[u8; 16], data: &mut [u8]) -> Result<State> {
    ensure!(data.len() <= MAX && data.len() >= HEADER.len() + 12 + 16 && data.starts_with(HEADER));
    let (nonce, body) = data[HEADER.len()..].split_at_mut(12);
    let nonce = aead::Nonce::try_assume_unique_for_key(nonce)?;
    let bytes = cipher(code).open_in_place(nonce, aead::Aad::from(HEADER), body)?;
    let mut state: State = serde_json::from_slice(bytes)?;
    // A misconfigured device clock should not invalidate favorites or positions.
    let cutoff = chrono::Utc::now().timestamp() + 86400;
    for entry in state.values_mut() {
        entry.watched = entry.watched.filter(|&w| w <= cutoff);
    }
    ensure!(state.values().all(|e| {
        e.favorite >= 0
            && e.watched.is_none_or(|w| w >= 0)
            && e.seconds.is_none_or(|p| (0..=31_536_000).contains(&p))
    }));
    Ok(state)
}

// Use the same provider identity on both machines, never a local SQLite ID.
// For file playlists use the configured source name instead of the device path.
fn visit(
    tx: &Transaction,
    code: &[u8; 16],
    export: bool,
    mut row: impl FnMut(String, bool, i64, Entry),
) -> Result<()> {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    let secret = key(code, b"brenTV catalog v1");
    let mac = hmac::Key::new(hmac::HMAC_SHA256, secret.as_ref());
    let mut stmt = tx.prepare(
        "WITH items(kind,id,source_id,mt,item,fav,watched,seconds) AS (
         SELECT 0,c.id,c.source_id,c.media_type,
           c.ext_key,
           c.favorite,c.last_watched,p.position
         FROM channels c LEFT JOIN movie_positions p ON p.channel_id=c.id
         WHERE NOT ?1 OR c.favorite>0 OR c.last_watched IS NOT NULL OR p.position>0
         UNION ALL SELECT 1,id,source_id,media_type,name,favorite,NULL,NULL FROM groups
         WHERE NOT ?1 OR favorite>0)
         SELECT i.kind,i.id,COALESCE(i.fav,0),i.watched,i.seconds,
            json_array(s.source_type, CASE WHEN s.source_type=0 THEN s.name ELSE s.url END,
              s.username,i.kind,i.mt,i.item)
         FROM items i JOIN sources s ON s.id=i.source_id
         WHERE i.item IS NOT NULL AND i.item!=''",
    )?;
    let mut rows = stmt.query([export])?;
    while let Some(r) = rows.next()? {
        let tag = hmac::sign(&mac, r.get_ref(5)?.as_str()?.as_bytes());
        row(
            URL_SAFE_NO_PAD.encode(tag),
            r.get(0)?,
            r.get(1)?,
            Entry {
                favorite: r.get(2)?,
                watched: r.get(3)?,
                seconds: r.get(4)?,
            },
        );
    }
    Ok(())
}

fn export(tx: &Transaction) -> Result<SyncFile> {
    let rng = SystemRandom::new();
    let mut code = [0; 16];
    rng.fill(&mut code)?;
    let mut rows = BTreeMap::new();
    visit(tx, &code, true, |k, _, _, e| {
        rows.entry(k).and_modify(|v| *v = None).or_insert(Some(e));
    })?;
    let state: State = rows
        .into_iter()
        .filter_map(|(key, value)| Some((key, value?)))
        .collect();
    let mut nonce = [0; 12];
    rng.fill(&mut nonce)?;
    let mut body = serde_json::to_vec(&state)?;
    ensure!(body.len() + HEADER.len() + 28 <= MAX);
    cipher(&code).seal_in_place_append_tag(
        aead::Nonce::assume_unique_for_key(nonce),
        aead::Aad::from(HEADER),
        &mut body,
    )?;
    Ok(SyncFile {
        code: format!("{:039}", u128::from_be_bytes(code)),
        payload: [HEADER, &nonce, &body].concat(),
        total: state.len() as u32,
        ..Default::default()
    })
}

fn merge(tx: &Transaction, code: &[u8; 16], state: State, apply: bool) -> Result<SyncFile> {
    let mut hits = BTreeMap::new();
    visit(tx, code, false, |k, group, id, local| {
        if state.contains_key(&k) {
            hits.entry(k)
                .and_modify(|h| *h = None)
                .or_insert(Some((group, id, local)));
        }
    })?;
    let mut result = SyncFile {
        total: state.len() as u32,
        ..Default::default()
    };
    let mut favorites = Vec::new();
    for (k, remote) in state {
        // Ambiguous matches stay local.
        let Some(Some((group, id, local))) = hits.remove(&k) else {
            continue;
        };
        result.matched += 1;
        if !apply {
            continue;
        }
        if remote.favorite > 0 && local.favorite == 0 {
            favorites.push((remote.favorite, group, id));
        }
        if group {
            continue;
        }
        if remote.watched > local.watched {
            tx.execute(
                "UPDATE channels SET last_watched=? WHERE id=?",
                params![remote.watched, id],
            )?;
        }
        // A later playback can be a deliberate rewind.
        if let Some(pos) = remote.seconds
            && pos > 0
            && (local.seconds.is_none() || remote.watched > local.watched)
        {
            tx.execute("INSERT INTO movie_positions(channel_id,position) SELECT id,? FROM channels WHERE id=? AND media_type=1
                ON CONFLICT(channel_id) DO UPDATE SET position=excluded.position",params![pos,id])?;
        }
    }
    favorites.sort_unstable();
    for (group, table) in [(false, "channels"), (true, "groups")] {
        let mut rank: i64 = tx.query_row(
            &format!("SELECT COALESCE(MAX(favorite),0) FROM {table}"),
            [],
            |r| r.get(0),
        )?;
        let mut set = tx.prepare(&format!("UPDATE {table} SET favorite=? WHERE id=?"))?;
        for &(_, is_group, id) in &favorites {
            if group == is_group {
                rank = rank
                    .checked_add(1)
                    .ok_or_else(|| anyhow::anyhow!("Favorite order overflow"))?;
                set.execute(params![rank, id])?;
            }
        }
    }
    if apply && result.matched > 0 {
        tx.execute("UPDATE channels SET last_watched=NULL WHERE id IN
         (SELECT id FROM channels WHERE last_watched IS NOT NULL ORDER BY last_watched DESC,id LIMIT -1 OFFSET 36)",[])?;
    }
    Ok(result)
}

pub fn exchange(mut msg: SyncFile) -> Result<SyncFile> {
    if msg.payload.is_empty() && msg.code.is_empty() && !msg.apply {
        return sql::do_tx(export);
    }
    ensure!(msg.code.len() == 39 && msg.code.bytes().all(|c| c.is_ascii_digit()));
    let code = msg.code.parse::<u128>()?.to_be_bytes();
    let state = decrypt(&code, &mut msg.payload)?;
    sql::do_tx(|tx| merge(tx, &code, state, msg.apply))
}
