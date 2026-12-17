//! A portable, authenticated snapshot. Neither a provider URL nor a title is a wire field.
use crate::{generated_proto::SyncFile, sql};
use anyhow::{Result, ensure};
use ring::{
    aead, hmac,
    rand::{SecureRandom, SystemRandom},
};
use rusqlite::{Transaction, params};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

const HEADER: &[u8] = b"brenTV-sync-1";
const MAX: usize = 8 * 1024 * 1024;

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Entry {
    pub(crate) favorite: i64,
    pub(crate) watched: Option<i64>,
    pub(crate) seconds: Option<i64>,
    // Favorite choices and position saves have separate millisecond clocks.
    // Both History dates use seconds for compatibility with earlier files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) position_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) favorite_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) unwatched: Option<i64>,
}

impl Entry {
    // Discard bad dates on both sides of a merge, preserving the choices.
    fn limit_dates(&mut self, cutoff: i64) {
        self.watched = self.watched.filter(|&t| t <= cutoff);
        self.unwatched = self.unwatched.filter(|&t| t <= cutoff);
        self.favorite_at = self.favorite_at.filter(|&t| t <= cutoff * 1000);
        self.position_at = self.position_at.filter(|&t| t <= cutoff * 1000);
    }

    // Both the upload fast path and the database merge use these decisions.
    pub(crate) fn resolved(&self, remote: &Self) -> Self {
        let mut next = self.clone();
        // Exact dated ties favor removal. An undated file can only add.
        if remote.favorite_at > self.favorite_at
            || (remote.favorite_at == self.favorite_at
                && if remote.favorite_at.is_some() {
                    remote.favorite == 0
                } else {
                    remote.favorite > 0
                })
        {
            if (remote.favorite > 0) != (self.favorite > 0) {
                next.favorite = remote.favorite;
            }
            next.favorite_at = remote.favorite_at;
        }
        next.unwatched = remote.unwatched.max(self.unwatched);
        next.watched = remote
            .watched
            .max(self.watched)
            .filter(|&w| next.unwatched.is_none_or(|u| w > u));
        if remote
            .seconds
            .is_some_and(|pos| pos > 0 || remote.position_at.is_some())
            && remote.newer_position(self)
        {
            next.seconds = remote.seconds;
            next.position_at = remote.position_at;
        }
        next
    }

    fn newer_position(&self, local: &Self) -> bool {
        if local.seconds.is_none() {
            return true;
        }
        match (self.position_at, local.position_at) {
            // A later save wins even after a deliberate rewind. Break an
            // exact tie the same way on both devices.
            (Some(a), Some(b)) => (a, self.seconds) > (b, local.seconds),
            // Legacy files only recorded the start of playback.
            _ => {
                (self.watched, self.position_at, self.seconds)
                    > (local.watched, local.position_at, local.seconds)
            }
        }
    }
}

pub(crate) type State = BTreeMap<String, Entry>;

pub(crate) fn key(code: &[u8; 16], purpose: &[u8]) -> hmac::Tag {
    hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, code), purpose)
}

pub(crate) fn cipher(code: &[u8; 16], purpose: &[u8]) -> aead::LessSafeKey {
    aead::LessSafeKey::new(
        aead::UnboundKey::new(&aead::CHACHA20_POLY1305, key(code, purpose).as_ref())
            .expect("HMAC-SHA256 returns a 32-byte key"),
    )
}

/// header ‖ nonce ‖ ciphertext. The JSON is padded with spaces to a multiple
/// of `pad` bytes so the size reveals less about the number of items.
pub(crate) fn seal(
    key: &aead::LessSafeKey,
    header: &[u8],
    aad: &[u8],
    state: &State,
    pad: usize,
) -> Result<Vec<u8>> {
    let mut nonce = [0; 12];
    SystemRandom::new().fill(&mut nonce)?;
    let mut body = serde_json::to_vec(state)?;
    body.resize(body.len().next_multiple_of(pad.max(1)), b' ');
    ensure!(body.len() + header.len() + 28 <= MAX);
    key.seal_in_place_append_tag(
        aead::Nonce::assume_unique_for_key(nonce),
        aead::Aad::from(aad),
        &mut body,
    )?;
    Ok([header, &nonce, &body].concat())
}

fn decrypt(code: &[u8; 16], data: &mut [u8]) -> Result<State> {
    open(&cipher(code, b"brenTV file v1"), HEADER, HEADER, data)
}

pub(crate) fn open(
    key: &aead::LessSafeKey,
    header: &[u8],
    aad: &[u8],
    data: &mut [u8],
) -> Result<State> {
    ensure!(data.len() <= MAX && data.len() >= header.len() + 12 + 16 && data.starts_with(header));
    let (nonce, body) = data[header.len()..].split_at_mut(12);
    let nonce = aead::Nonce::try_assume_unique_for_key(nonce)?;
    let bytes = key.open_in_place(nonce, aead::Aad::from(aad), body)?;
    let mut state: State = serde_json::from_slice(bytes)?;
    // A misconfigured device clock should not invalidate favorites or positions.
    let cutoff = chrono::Utc::now().timestamp() + 86400;
    for entry in state.values_mut() {
        entry.limit_dates(cutoff);
    }
    ensure!(state.values().all(|e| {
        e.favorite >= 0
            && [e.watched, e.favorite_at, e.unwatched, e.position_at]
                .iter()
                .all(|t| t.is_none_or(|t| t >= 0))
            && e.seconds.is_none_or(|p| (0..=31_536_000).contains(&p))
    }));
    Ok(state)
}

// Use the same provider identity on both machines, never a local SQLite ID.
// For file playlists use the configured source name instead of the device path.
fn push_json_str(out: &mut Vec<u8>, s: &str) {
    out.push(b'"');
    let bytes = s.as_bytes();
    let mut start = 0;
    for (i, &b) in bytes.iter().enumerate() {
        let esc: &[u8] = match b {
            b'"' => b"\\\"",
            b'\\' => b"\\\\",
            0x08 => b"\\b",
            0x0c => b"\\f",
            b'\n' => b"\\n",
            b'\r' => b"\\r",
            b'\t' => b"\\t",
            0x00..=0x1f => {
                if i > start {
                    out.extend_from_slice(&bytes[start..i]);
                }
                const HEX: &[u8; 16] = b"0123456789abcdef";
                out.extend_from_slice(&[
                    b'\\',
                    b'u',
                    b'0',
                    b'0',
                    HEX[(b >> 4) as usize],
                    HEX[(b & 0x0f) as usize],
                ]);
                start = i + 1;
                continue;
            }
            _ => continue,
        };
        if i > start {
            out.extend_from_slice(&bytes[start..i]);
        }
        out.extend_from_slice(esc);
        start = i + 1;
    }
    if start < bytes.len() {
        out.extend_from_slice(&bytes[start..]);
    }
    out.push(b'"');
}

fn push_json_opt_str(out: &mut Vec<u8>, s: Option<&str>) {
    match s {
        Some(s) => push_json_str(out, s),
        None => out.extend_from_slice(b"null"),
    }
}

fn push_json_opt_i64(out: &mut Vec<u8>, v: Option<i64>) {
    use std::io::Write;
    match v {
        Some(n) => {
            let _ = write!(out, "{n}");
        }
        None => out.extend_from_slice(b"null"),
    }
}

struct SourceMeta {
    prefix: Vec<u8>,
}

fn load_source_meta(tx: &Transaction) -> Result<HashMap<i64, SourceMeta>> {
    let mut stmt = tx.prepare_cached(
        "SELECT id, source_type, CASE WHEN source_type=0 THEN name ELSE url END, username FROM sources",
    )?;
    let mut map = HashMap::new();
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        let id: i64 = r.get(0)?;
        let st: Option<i64> = r.get(1)?;
        let loc: Option<String> = r.get(2)?;
        let user: Option<String> = r.get(3)?;
        let mut prefix = Vec::with_capacity(64);
        prefix.push(b'[');
        push_json_opt_i64(&mut prefix, st);
        prefix.push(b',');
        push_json_opt_str(&mut prefix, loc.as_deref());
        prefix.push(b',');
        push_json_opt_str(&mut prefix, user.as_deref());
        prefix.push(b',');
        map.insert(id, SourceMeta { prefix });
    }
    Ok(map)
}

fn visit_tags(
    tx: &Transaction,
    code: &[u8; 16],
    export: bool,
    mut row: impl FnMut([u8; 32], bool, i64, Entry),
) -> Result<()> {
    let secret = key(code, b"brenTV catalog v1");
    let mac = hmac::Key::new(hmac::HMAC_SHA256, secret.as_ref());
    let sources = load_source_meta(tx)?;
    if sources.is_empty() {
        return Ok(());
    }

    // Load saved movie positions once (typically small) to avoid joining 160k rows.
    let mut positions: HashMap<i64, (Option<i64>, Option<i64>)> = HashMap::new();
    {
        let mut pstmt =
            tx.prepare_cached("SELECT channel_id, position, updated_at FROM movie_positions")?;
        let mut prows = pstmt.query([])?;
        while let Some(r) = prows.next()? {
            if let Some(cid) = r.get::<_, Option<i64>>(0)? {
                positions.insert(cid, (r.get(1)?, r.get(2)?));
            }
        }
    }

    // Cache pre-hashed HMAC contexts per `(source_id, kind, media_type)` so the
    // hot loop only hashes the item string + closing `]`.
    let mut ctx_cache: HashMap<(i64, u8, Option<i64>), hmac::Context> = HashMap::new();
    let mut item_buf: Vec<u8> = Vec::with_capacity(128);

    let sign_item = |ctx_cache: &mut HashMap<(i64, u8, Option<i64>), hmac::Context>,
                     item_buf: &mut Vec<u8>,
                     source_id: i64,
                     kind: u8,
                     mt: Option<i64>,
                     item: &str|
     -> Option<[u8; 32]> {
        let base_ctx = match ctx_cache.get(&(source_id, kind, mt)) {
            Some(c) => c,
            None => {
                let meta = sources.get(&source_id)?;
                let mut hdr = meta.prefix.clone();
                hdr.push(b'0' + kind);
                hdr.push(b',');
                push_json_opt_i64(&mut hdr, mt);
                hdr.push(b',');
                let mut ctx = hmac::Context::with_key(&mac);
                ctx.update(&hdr);
                ctx_cache.entry((source_id, kind, mt)).or_insert(ctx)
            }
        };
        item_buf.clear();
        push_json_str(item_buf, item);
        item_buf.push(b']');
        let mut ctx = base_ctx.clone();
        ctx.update(item_buf);
        let tag = ctx.sign();
        let mut out = [0u8; 32];
        out.copy_from_slice(tag.as_ref());
        Some(out)
    };

    // Channels
    let channel_sql = if export {
        "SELECT id, source_id, media_type, ext_key, COALESCE(favorite,0), last_watched, favorite_at, unwatched_at
         FROM channels
         WHERE ext_key IS NOT NULL AND ext_key != ''
           AND id IN (
             SELECT id FROM channels WHERE favorite>0 OR last_watched IS NOT NULL
               OR favorite_at IS NOT NULL OR unwatched_at IS NOT NULL
             UNION SELECT channel_id FROM movie_positions WHERE position>0 OR updated_at IS NOT NULL)"
    } else {
        "SELECT id, source_id, media_type, ext_key, COALESCE(favorite,0), last_watched, favorite_at, unwatched_at
         FROM channels
         WHERE ext_key IS NOT NULL AND ext_key != ''"
    };
    {
        let mut stmt = tx.prepare_cached(channel_sql)?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let id: i64 = r.get(0)?;
            let Some(source_id) = r.get::<_, Option<i64>>(1)? else {
                continue;
            };
            let mt: Option<i64> = r.get(2)?;
            let item = r.get_ref(3)?.as_str()?;
            let Some(tag) = sign_item(&mut ctx_cache, &mut item_buf, source_id, 0, mt, item) else {
                continue;
            };
            let (seconds, position_at) = positions.get(&id).copied().unwrap_or((None, None));
            row(
                tag,
                false,
                id,
                Entry {
                    favorite: r.get(4)?,
                    watched: r.get(5)?,
                    seconds,
                    favorite_at: r.get(6)?,
                    unwatched: r.get(7)?,
                    position_at,
                },
            );
        }
    }

    // Groups
    let group_sql = if export {
        "SELECT id, source_id, media_type, name, COALESCE(favorite,0), favorite_at
         FROM groups
         WHERE name IS NOT NULL AND name != '' AND (favorite>0 OR favorite_at IS NOT NULL)"
    } else {
        "SELECT id, source_id, media_type, name, COALESCE(favorite,0), favorite_at
         FROM groups
         WHERE name IS NOT NULL AND name != ''"
    };
    {
        let mut stmt = tx.prepare_cached(group_sql)?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let id: i64 = r.get(0)?;
            let Some(source_id) = r.get::<_, Option<i64>>(1)? else {
                continue;
            };
            let mt: Option<i64> = r.get(2)?;
            let item = r.get_ref(3)?.as_str()?;
            let Some(tag) = sign_item(&mut ctx_cache, &mut item_buf, source_id, 1, mt, item) else {
                continue;
            };
            row(
                tag,
                true,
                id,
                Entry {
                    favorite: r.get(4)?,
                    watched: None,
                    seconds: None,
                    favorite_at: r.get(5)?,
                    unwatched: None,
                    position_at: None,
                },
            );
        }
    }

    Ok(())
}

/// This device's shareable activity. Ambiguous identities are left out.
pub(crate) fn snapshot(tx: &Transaction, code: &[u8; 16]) -> Result<State> {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    let mut rows = BTreeMap::new();
    let cutoff = chrono::Utc::now().timestamp() + 86400;
    visit_tags(tx, code, true, |tag, _, _, mut e| {
        e.limit_dates(cutoff);
        let k = URL_SAFE_NO_PAD.encode(tag);
        rows.entry(k).and_modify(|v| *v = None).or_insert(Some(e));
    })?;
    Ok(rows
        .into_iter()
        .filter_map(|(key, value)| Some((key, value?)))
        .collect())
}

pub(crate) fn new_code() -> Result<[u8; 16]> {
    let mut code = [0; 16];
    SystemRandom::new().fill(&mut code)?;
    Ok(code)
}

pub(crate) fn show_code(code: &[u8; 16]) -> String {
    format!("{:039}", u128::from_be_bytes(*code))
}

pub(crate) fn parse_code(code: &str) -> Result<[u8; 16]> {
    ensure!(code.len() == 39 && code.bytes().all(|c| c.is_ascii_digit()));
    Ok(code.parse::<u128>()?.to_be_bytes())
}

fn export(tx: &Transaction) -> Result<SyncFile> {
    let code = new_code()?;
    let state = snapshot(tx, &code)?;
    Ok(SyncFile {
        code: show_code(&code),
        payload: seal(&cipher(&code, b"brenTV file v1"), HEADER, HEADER, &state, 1)?,
        total: state.len() as u32,
        ..Default::default()
    })
}

pub(crate) fn merge(
    tx: &Transaction,
    code: &[u8; 16],
    state: &State,
    apply: bool,
) -> Result<SyncFile> {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    if state.is_empty() {
        return Ok(SyncFile {
            total: 0,
            ..Default::default()
        });
    }
    // Pre-decode remote Base64 keys once so the catalog scan matches raw 32-byte tags
    // with zero Base64 encoding or String allocations per non-matching row.
    let mut remote_by_tag: HashMap<[u8; 32], (&String, &Entry)> =
        HashMap::with_capacity(state.len());
    for (k, entry) in state {
        if let Ok(raw) = URL_SAFE_NO_PAD.decode(k)
            && raw.len() == 32
        {
            let mut tag = [0u8; 32];
            tag.copy_from_slice(&raw);
            // Verify canonical round-trip so non-canonical Base64 never matches.
            if URL_SAFE_NO_PAD.encode(tag) == *k {
                remote_by_tag.insert(tag, (k, entry));
            }
        }
    }
    let mut hits: HashMap<&str, Option<(bool, i64, Entry)>> = HashMap::new();
    let mut history_keys = HashMap::new();
    if !remote_by_tag.is_empty() {
        visit_tags(tx, code, false, |tag, group, id, local| {
            let remote = remote_by_tag.get(&tag);
            if apply
                && !group
                && (local.watched.is_some() || remote.is_some_and(|(_, e)| e.watched.is_some()))
            {
                let key = match remote {
                    Some((k, _)) => (*k).clone(),
                    None => URL_SAFE_NO_PAD.encode(tag),
                };
                history_keys.insert(id, key);
            }
            if let Some((k, _)) = remote {
                hits.entry(k.as_str())
                    .and_modify(|h| *h = None)
                    .or_insert(Some((group, id, local)));
            }
        })?;
    }
    let mut result = SyncFile {
        total: state.len() as u32,
        ..Default::default()
    };
    let mut favorites = Vec::new();
    let cutoff = chrono::Utc::now().timestamp() + 86400;
    for (k, remote) in state {
        // Ambiguous matches stay local.
        let Some(Some((group, id, mut local))) = hits.remove(k.as_str()) else {
            continue;
        };
        result.matched += 1;
        if !apply {
            continue;
        }
        let table = if group { "groups" } else { "channels" };
        let stored = local.clone();
        local.limit_dates(cutoff);
        let next = local.resolved(remote);
        if next.favorite > 0 && stored.favorite == 0 {
            favorites.push((next.favorite, group, id));
        } else if next.favorite == 0 && stored.favorite > 0 {
            tx.execute(&format!("UPDATE {table} SET favorite=0 WHERE id=?"), [id])?;
        }
        if next.favorite_at != stored.favorite_at {
            tx.execute(
                &format!("UPDATE {table} SET favorite_at=? WHERE id=?"),
                params![next.favorite_at, id],
            )?;
        }
        if group {
            continue;
        }
        if (next.watched, next.unwatched) != (stored.watched, stored.unwatched) {
            tx.execute(
                "UPDATE channels SET last_watched=?, unwatched_at=? WHERE id=?",
                params![next.watched, next.unwatched, id],
            )?;
        }
        if let Some(pos) = next.seconds
            && (next.seconds, next.position_at) != (stored.seconds, stored.position_at)
        {
            tx.execute(
                "INSERT INTO movie_positions(channel_id,position,updated_at)
                 SELECT id,?1,?2 FROM channels WHERE id=?3 AND media_type=1
                 ON CONFLICT(channel_id) DO UPDATE SET position=excluded.position, updated_at=excluded.updated_at",
                params![pos,next.position_at,id])?;
        }
    }
    favorites.sort_unstable();
    for (group, table) in [(false, "channels"), (true, "groups")] {
        let mut rank: i64 = tx.query_row(
            &format!("SELECT COALESCE(MAX(favorite),0) FROM {table} WHERE favorite > 0"),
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
        sql::trim_history(tx, &history_keys)?;
    }
    Ok(result)
}

pub fn exchange(mut msg: SyncFile) -> Result<SyncFile> {
    if msg.payload.is_empty() && msg.code.is_empty() && !msg.apply {
        return sql::do_tx(export);
    }
    let code = parse_code(&msg.code)?;
    let state = decrypt(&code, &mut msg.payload)?;
    sql::do_tx(|tx| merge(tx, &code, &state, msg.apply))
}

#[cfg(test)]
mod tests {
    use super::*;

    type Row = (i64, Option<i64>, Option<i64>, Option<i64>);

    fn run(statement: &str, params: impl rusqlite::Params) {
        sql::get_conn().unwrap().execute(statement, params).unwrap();
    }

    fn movie(id: i64) -> Row {
        sql::get_conn()
            .unwrap()
            .query_row(
                "SELECT favorite,favorite_at,last_watched,unwatched_at FROM channels WHERE id=?",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap()
    }

    fn group(id: i64) -> (i64, Option<i64>) {
        sql::get_conn()
            .unwrap()
            .query_row(
                "SELECT favorite,favorite_at FROM groups WHERE id=?",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
    }

    fn set_movie(id: i64, (favorite, favorite_at, watched, unwatched): Row) {
        run(
            "UPDATE channels SET favorite=?,favorite_at=?,last_watched=?,unwatched_at=? WHERE id=?",
            params![favorite, favorite_at, watched, unwatched, id],
        );
    }

    fn snapshot() -> SyncFile {
        exchange(SyncFile::default()).unwrap()
    }

    fn merge_file(file: &SyncFile) {
        let done = exchange(SyncFile {
            payload: file.payload.clone(),
            code: file.code.clone(),
            apply: true,
            ..Default::default()
        })
        .unwrap();
        assert!(done.matched > 0);
    }

    fn library(name: &str) -> (i64, i64) {
        sql::do_tx(|tx| {
            // A local playlist (type 0) is identified by its name.
            tx.execute("INSERT INTO sources(name,enabled,source_type) VALUES (?,1,0)", [name])?;
            let source = tx.last_insert_rowid();
            tx.execute(
                "INSERT INTO channels(source_id,ext_key,name,url,media_type,favorite) VALUES (?,'1:900','Sync movie','http://localhost/m',1,0)",
                [source],
            )?;
            let movie = tx.last_insert_rowid();
            tx.execute(
                "INSERT INTO groups(name,source_id,media_type,favorite) VALUES ('Sync group',?,1,0)",
                [source],
            )?;
            Ok((movie, tx.last_insert_rowid()))
        })
        .unwrap()
    }

    #[test]
    fn latest_change_wins_including_removals() {
        let _db_guard = sql::test_lock();
        sql::test_db();
        let (id, group_id) = library("sync-removals");
        // The other device removed the favorite and the History entry.
        set_movie(id, (0, Some(200), None, Some(500)));
        run(
            "UPDATE groups SET favorite=0,favorite_at=200 WHERE id=?",
            [group_id],
        );
        let removed = snapshot();

        set_movie(id, (3, Some(150), Some(400), None));
        run(
            "UPDATE groups SET favorite=2,favorite_at=150 WHERE id=?",
            [group_id],
        );
        merge_file(&removed);
        assert_eq!(movie(id), (0, Some(200), None, Some(500)));
        assert_eq!(group(group_id), (0, Some(200)));

        // Choices made here after the removal stay.
        set_movie(id, (1, Some(250), Some(600), None));
        merge_file(&removed);
        assert_eq!(movie(id), (1, Some(250), Some(600), Some(500)));

        // A later watch elsewhere brings the item back to History.
        set_movie(id, (0, None, Some(700), None));
        let watched = snapshot();
        set_movie(id, (0, None, None, Some(650)));
        merge_file(&watched);
        assert_eq!(movie(id), (0, None, Some(700), Some(650)));
    }

    #[test]
    fn undated_favorites_only_add() {
        let _db_guard = sql::test_lock();
        sql::test_db();
        let (id, _) = library("sync-undated");
        // A favorite from before favorites were dated, or from an older file.
        set_movie(id, (1, None, None, None));
        let undated = snapshot();

        set_movie(id, (0, Some(300), None, None));
        merge_file(&undated);
        assert_eq!(
            movie(id).0,
            0,
            "a dated removal outranks an undated favorite"
        );

        set_movie(id, (0, None, None, None));
        merge_file(&undated);
        assert!(movie(id).0 > 0);
        assert_eq!(movie(id).1, None);
    }

    #[test]
    fn later_checkpoints_and_rewinds_survive_the_same_playback_start() {
        let _guard = sql::test_lock();
        sql::test_db();
        let (id, _) = library("sync-checkpoints");
        set_movie(id, (0, None, Some(100), None));
        sql::set_movie_position(id, 60).unwrap();
        let early = snapshot();
        sql::set_movie_position(id, 1800).unwrap();
        let stopped = snapshot();
        // Another device already imported the one-minute checkpoint.
        run("DELETE FROM movie_positions WHERE channel_id=?", [id]);
        merge_file(&early);
        assert_eq!(sql::get_movie_position(id).unwrap(), Some(60));
        merge_file(&stopped);
        assert_eq!(sql::get_movie_position(id).unwrap(), Some(1800));
        sql::set_movie_position(id, 300).unwrap();
        let rewind = snapshot();
        merge_file(&stopped);
        assert_eq!(sql::get_movie_position(id).unwrap(), Some(300));
        run("DELETE FROM movie_positions WHERE channel_id=?", [id]);
        merge_file(&stopped);
        merge_file(&rewind);
        assert_eq!(sql::get_movie_position(id).unwrap(), Some(300));
        assert_eq!(movie(id).2, Some(100));
    }

    #[test]
    fn ties_and_clock_correction_converge() {
        let _guard = sql::test_lock();
        sql::test_db();
        let (id, _) = library("sync-clocks");
        let now = chrono::Utc::now().timestamp_millis();
        set_movie(id, (1, Some(now), Some(100), None));
        let added = snapshot();
        set_movie(id, (0, Some(now), None, Some(100)));
        let removed = snapshot();
        merge_file(&added);
        assert_eq!(movie(id), (0, Some(now), None, Some(100)));
        set_movie(id, (1, Some(now), Some(100), None));
        merge_file(&removed);
        assert_eq!(movie(id), (0, Some(now), None, Some(100)));

        let future = now + 172_800_000;
        set_movie(id, (1, Some(future), Some(future / 1000), None));
        let skewed = snapshot();
        merge_file(&removed);
        assert_eq!(movie(id), (0, Some(now), None, Some(100)));
        merge_file(&skewed);
        assert_eq!(movie(id), (0, Some(now), None, Some(100)));

        sql::favorite_channel(id, true).unwrap();
        assert!(movie(id).1 > Some(now));
        sql::add_last_watched(id).unwrap();
        sql::remove_last_watched(id).unwrap();
        let cleared = snapshot();
        sql::add_last_watched(id).unwrap();
        merge_file(&cleared);
        assert!(movie(id).2 > movie(id).3);
    }

    #[test]
    fn category_removal_and_legacy_dates_survive_a_refresh() {
        let _guard = sql::test_lock();
        sql::test_db();
        let (id, group_id) = library("sync-refresh");
        sql::favorite_group(group_id, true).unwrap();
        let old = snapshot();
        sql::favorite_group(group_id, false).unwrap();
        let removal = group(group_id);
        set_movie(id, (3, Some(100), Some(100), None));
        sql::do_tx(|tx| {
            let source: i64=tx.query_row("SELECT source_id FROM channels WHERE id=?", [id], |r|r.get(0))?;
            tx.execute("INSERT INTO channels(name,source_id,media_type,favorite,favorite_at,unwatched_at)
                        SELECT name,source_id,media_type,0,200,300 FROM channels WHERE id=?", [id])?;
            let duplicate=tx.last_insert_rowid();
            tx.execute("INSERT INTO movie_positions(channel_id,position,updated_at) VALUES (?,1000,10),(?,300,20)",params![id,duplicate])?;
            let mut refresh = sql::RefreshState::begin(tx, source)?;
            let input = sql::ChannelInput {
                name: "Sync movie",
                group_id: None,
                image: None,
                url: Some("http://localhost/m"),
                source_id: source,
                media_type: 1,
                stream_id: None,
                tv_archive: None,
                archive_days: None,
                epg_id: None,
            };
            assert_eq!(refresh.upsert(tx, &input, "1:900", 0)?, id);
            refresh.finish_type(tx, 1)?;
            refresh.finish_refresh(tx)?;
            tx.execute("INSERT INTO groups(name,source_id,media_type) VALUES ('Sync group',?,1)
                        ON CONFLICT(name,source_id) DO NOTHING", [source])?;
            tx.execute("UPDATE channels SET group_id=? WHERE id=?",params![group_id,id])?;
            Ok(())
        }).unwrap();
        merge_file(&old);
        assert_eq!(group(group_id), removal);
        assert_eq!(movie(id), (0, Some(200), None, Some(300)));
        assert_eq!(sql::get_movie_position(id).unwrap(), Some(300));
    }

    #[test]
    fn files_without_dates_still_open() {
        let code = [7; 16];
        let mut nonce = [0; 12];
        SystemRandom::new().fill(&mut nonce).unwrap();
        let mut body = br#"{"k":{"favorite":2,"watched":10,"seconds":30}}"#.to_vec();
        cipher(&code, b"brenTV file v1")
            .seal_in_place_append_tag(
                aead::Nonce::assume_unique_for_key(nonce),
                aead::Aad::from(HEADER),
                &mut body,
            )
            .unwrap();
        let mut file = [HEADER, &nonce, &body].concat();
        let state = decrypt(&code, &mut file).unwrap();
        let entry = &state["k"];
        assert_eq!(
            (entry.favorite, entry.watched, entry.seconds),
            (2, Some(10), Some(30))
        );
        assert_eq!((entry.favorite_at, entry.unwatched), (None, None));
    }

    #[test]
    fn user_changes_are_dated() {
        let _db_guard = sql::test_lock();
        sql::test_db();
        let (id, group_id) = library("sync-dated");
        let before = chrono::Utc::now().timestamp();
        sql::favorite_channel(id, true).unwrap();
        sql::favorite_group(group_id, true).unwrap();
        let (favorite, at, ..) = movie(id);
        assert!(favorite > 0 && at >= Some(before));
        assert!(group(group_id).1 >= Some(before));
        sql::favorite_channel(id, false).unwrap();
        assert_eq!(movie(id).0, 0);
        assert!(movie(id).1 >= Some(before));

        // Only an entry that was in History gets a removal date.
        sql::remove_last_watched(id).unwrap();
        assert_eq!(movie(id).3, None);
        sql::add_last_watched(id).unwrap();
        sql::remove_last_watched(id).unwrap();
        let (_, _, watched, unwatched) = movie(id);
        assert!(watched.is_none() && unwatched >= Some(before));
    }

    #[test]
    fn json_formatter_matches_sqlite_json_array() {
        let db = sql::memory_db();
        for (st, loc, user, kind, mt, item) in [
            (
                Some(0i64),
                Some("My \"Quoted\"\\Playlist"),
                None,
                0u8,
                Some(0i64),
                "http://x/1\tCh\n1",
            ),
            (
                Some(2),
                Some("http://ex.com/a/b"),
                Some("u\x08\x0c\x01"),
                1,
                None,
                "Cat/Name \u{00e9}",
            ),
            (None, None, Some(""), 0, Some(2), "2:42"),
            (
                Some(1),
                Some("https://a.test/x"),
                Some("usr"),
                0,
                Some(1),
                "a\rb\x1fc",
            ),
        ] {
            let expected: String = db
                .query_row(
                    "SELECT json_array(?1, ?2, ?3, ?4, ?5, ?6)",
                    params![st, loc, user, kind as i64, mt, item],
                    |r| r.get(0),
                )
                .unwrap();
            let mut got = Vec::new();
            got.push(b'[');
            push_json_opt_i64(&mut got, st);
            got.push(b',');
            push_json_opt_str(&mut got, loc);
            got.push(b',');
            push_json_opt_str(&mut got, user);
            got.push(b',');
            got.push(b'0' + kind);
            got.push(b',');
            push_json_opt_i64(&mut got, mt);
            got.push(b',');
            push_json_str(&mut got, item);
            got.push(b']');
            assert_eq!(String::from_utf8(got).unwrap(), expected);
        }
    }
}
