//! Alternate feeds grouped by name, with refresh-stable provider overrides.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use anyhow::{Result, anyhow, bail};
use regex::Regex;
use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};

use crate::generated_proto::AltOverride;
use crate::types::Channel;

static SEPARATORS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[|:\-_\.\[\](){}\s]+").unwrap());
static SUPERSCRIPTS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[ᴬ-ᵿᶛ-ᶿ⁰-⁹ˢˣ]+").unwrap());
static CODEC: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\bh\.26([45])\b").unwrap());
/// The ASCII characters SEPARATORS matches.
const ASCII_SEPARATORS: &[u8] = b"|:-_.[](){} \t\n\r\x0b\x0c";

/// Lowercase words of `name` as `buf` spans. Superscripts become spaces and
/// "H.264"/"H.265" become "h264"/"h265". Plain ASCII names skip the regexes.
fn tokens_into(name: &str, buf: &mut String, spans: &mut Vec<(usize, usize)>) {
    buf.clear();
    spans.clear();
    let codec = name
        .as_bytes()
        .windows(4)
        .any(|w| w.eq_ignore_ascii_case(b"h.26"));
    if !name.is_ascii() || codec {
        let name = SUPERSCRIPTS.replace_all(name, " ");
        let name = CODEC.replace_all(&name, "h26$1").to_lowercase();
        for word in SEPARATORS.split(&name).filter(|s| !s.is_empty()) {
            let start = buf.len();
            buf.push_str(word);
            spans.push((start, buf.len()));
        }
        return;
    }
    for word in name
        .split(|c| ASCII_SEPARATORS.contains(&(c as u8)))
        .filter(|s| !s.is_empty())
    {
        let start = buf.len();
        buf.extend(word.chars().map(|c| c.to_ascii_lowercase()));
        spans.push((start, buf.len()));
    }
}

#[inline]
fn rank(token: &str) -> u8 {
    match token {
        "uhd" | "4k" | "8k" | "2160p" => 4,
        "fhd" | "1080p" | "1080i" => 3,
        "hd" | "720p" => 2,
        "sd" | "576p" | "576i" | "480p" => 1,
        _ => 0,
    }
}

/// Computes `(quality, alt_key)` in a single pass with reusable scratch buffers.
pub(crate) fn alt_info_with_scratch(
    name: &str,
    buf: &mut String,
    spans: &mut Vec<(usize, usize)>,
) -> (u8, Option<String>) {
    let mut best = if name.is_ascii() {
        0
    } else if name.contains("ᵁᴴᴰ") {
        4
    } else if name.contains("ᶠᴴᴰ") {
        3
    } else if name.contains("ᴴᴰ") {
        2
    } else if name.contains("ˢᴰ") {
        1
    } else {
        0
    };
    tokens_into(name, buf, spans);
    let words = spans.as_slice();
    let word_at = |idx: usize| -> &str {
        let (s, e) = words[idx];
        &buf[s..e]
    };

    for idx in 0..words.len() {
        let r = rank(word_at(idx));
        if r > best {
            best = r;
        }
    }

    let mut key = String::new();
    let mut alnum_count = 0usize;
    let mut i = 0;
    while i < words.len() {
        let word = word_at(i);
        // Backup tags never lead a name: "ALT TV" keeps "alt".
        let backup = i > 0 && matches!(word, "backup" | "bkp" | "bk" | "alt" | "alternative");
        let fps = matches!(word, "25" | "30" | "50" | "60" | "24" | "120")
            && i + 1 < words.len()
            && word_at(i + 1) == "fps";
        if backup || fps {
            i += 1;
            if fps || (i < words.len() && word_at(i).bytes().all(|c| c.is_ascii_digit())) {
                i += 1;
            }
            continue;
        }
        let numbered_backup = i > 0
            && word
                .strip_prefix('b')
                .is_some_and(|s| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()));
        if rank(word) == 0
            && !numbered_backup
            && !matches!(
                word,
                "qhd"
                    | "1440p"
                    | "hq"
                    | "lq"
                    | "hevc"
                    | "h265"
                    | "x265"
                    | "h264"
                    | "x264"
                    | "avc"
                    | "24fps"
                    | "25fps"
                    | "30fps"
                    | "50fps"
                    | "60fps"
                    | "120fps"
            )
        {
            if !key.is_empty() {
                key.push(' ');
            }
            key.push_str(word);
            if alnum_count < 2 {
                alnum_count += word.chars().filter(|c| c.is_alphanumeric()).count();
            }
        }
        i += 1;
    }
    (best, (alnum_count >= 2).then_some(key))
}

pub(crate) fn alt_info(name: &str) -> (u8, Option<String>) {
    let mut buf = String::with_capacity(name.len());
    let mut spans = Vec::with_capacity(8);
    alt_info_with_scratch(name, &mut buf, &mut spans)
}

/// Preserve numbers, timeshifts, country prefixes and ordinary words such as
/// raw, plus, vip and multi. Superscript decorations (including RAW) are tags.
pub fn alt_key(name: &str) -> Option<String> {
    alt_info(name).1
}

#[cfg(test)]
pub fn quality(name: &str) -> u8 {
    alt_info(name).0
}

pub fn get_alternates_with_preferred(channel_id: i64) -> Result<(Vec<Channel>, Option<i64>)> {
    let conn = crate::sql::get_conn()?;
    let base: Option<(Option<String>, u8, i64)> = conn
        .prepare_cached("SELECT alt_key, media_type, source_id FROM channels WHERE id = ?1")?
        .query_row([channel_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .optional()?;
    let Some((Some(alt_key), 0, base_source)) = base else {
        return Ok((Vec::new(), None));
    };

    let mut pref_overrides: HashMap<(i64, String), i64> = HashMap::new();
    {
        let mut ostmt =
            conn.prepare_cached("SELECT source_id, ext_key, id FROM alt_overrides WHERE kind = 2")?;
        let mut orows = ostmt.query([])?;
        while let Some(r) = orows.next()? {
            let sid: i64 = r.get(0)?;
            let ext: String = r.get(1)?;
            let oid: i64 = r.get(2)?;
            pref_overrides
                .entry((sid, ext))
                .and_modify(|e| {
                    if oid > *e {
                        *e = oid;
                    }
                })
                .or_insert(oid);
        }
    }

    let mut stmt = conn.prepare_cached(
        "SELECT c.id, c.name, c.url, g.name, c.image, c.media_type, c.source_id,
                c.series_id, c.group_id, c.hidden, c.archive_days, c.epg_id,
                c.favorite, c.stream_id, c.tv_archive, c.season_id, c.episode_num,
                c.quality, c.alt_key, c.ext_key
         FROM channels c
         JOIN sources s ON s.id = c.source_id
         LEFT JOIN groups g ON g.id = c.group_id
         WHERE c.alt_key = ?1
           AND c.media_type = 0
           AND c.hidden = 0
           AND COALESCE(g.hidden, 0) = 0
           AND s.enabled = 1
           AND s.import_live = 1
           AND c.url IS NOT NULL",
    )?;

    let mut rows = stmt.query([alt_key.as_str()])?;
    let mut alternates: Vec<(bool, Channel)> = Vec::new();
    let mut preferred: Option<(i64, i64)> = None;
    while let Some(r) = rows.next()? {
        let id: i64 = r.get(0)?;
        let source_id: i64 = r.get(6)?;
        let ext_key: Option<String> = r.get(19)?;
        let pref_oid = ext_key
            .as_deref()
            .and_then(|ek| pref_overrides.get(&(source_id, ek.to_owned())).copied());
        if let Some(oid) = pref_oid
            && preferred.is_none_or(|(best_oid, _)| oid > best_oid)
        {
            preferred = Some((oid, id));
        }
        if id == channel_id {
            continue;
        }
        let url: String = r.get(2)?;
        if url.is_empty() {
            continue;
        }
        alternates.push((
            pref_oid.is_some(),
            Channel {
                id: Some(id),
                name: r.get(1)?,
                url: Some(url),
                group: r.get(3)?,
                image: r.get(4)?,
                media_type: r.get(5)?,
                source_id: Some(source_id),
                series_id: r.get(7)?,
                group_id: r.get(8)?,
                hidden: r.get(9)?,
                archive_days: r.get(10)?,
                epg_id: r.get(11)?,
                favorite: r.get::<_, Option<bool>>(12)?.unwrap_or(false),
                stream_id: r.get(13)?,
                tv_archive: r.get(14)?,
                season_id: r.get(15)?,
                episode_num: r.get(16)?,
                quality: r.get(17)?,
                alt_key: r.get(18)?,
            },
        ));
    }
    alternates.sort_by(|(ap, ac), (bp, bc)| {
        bp.cmp(ap)
            .then_with(|| bc.quality.cmp(&ac.quality))
            .then_with(|| {
                (bc.source_id == Some(base_source)).cmp(&(ac.source_id == Some(base_source)))
            })
            .then_with(|| ac.name.cmp(&bc.name))
            .then_with(|| ac.id.cmp(&bc.id))
    });
    Ok((
        alternates.into_iter().map(|(_, c)| c).collect(),
        preferred.map(|(_, id)| id),
    ))
}

#[cfg(test)]
pub fn get_alternates(channel_id: i64) -> Result<Vec<Channel>> {
    Ok(get_alternates_with_preferred(channel_id)?.0)
}

#[cfg(test)]
pub fn preferred_channel(channel_id: i64) -> Result<Option<i64>> {
    Ok(get_alternates_with_preferred(channel_id)?.1)
}

fn identity(tx: &Transaction, id: i64) -> Result<(i64, String)> {
    let (source, ext, media): (i64, Option<String>, u8) = tx.query_row(
        "SELECT source_id, ext_key, media_type FROM channels WHERE id=?",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    if media != 0 {
        bail!("Only live feeds can have alternate overrides");
    }
    Ok((
        source,
        ext.ok_or_else(|| anyhow!("Refresh the source first before overriding this feed"))?,
    ))
}

// Reserve the writer before reading identities; deferred read-to-write
// upgrades can fail immediately when a refresh is writing concurrently.
fn write_override(f: impl FnOnce(&Transaction) -> Result<()>) -> Result<()> {
    let mut conn = crate::sql::get_conn()?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    f(&tx)?;
    tx.commit()?;
    Ok(())
}

pub fn set_override(msg: AltOverride) -> Result<()> {
    write_override(|tx| {
        let (source, ext) = identity(tx, msg.channel_id)?;
        if !(0..=2).contains(&msg.kind) {
            bail!("Unknown alternate override kind");
        }
        let target = if msg.kind == 1 {
            let target = identity(
                tx,
                msg.target_channel_id
                    .ok_or_else(|| anyhow!("A link needs a target feed"))?,
            )?;
            if target == (source, ext.clone()) {
                bail!("A feed cannot link to itself");
            }
            Some(target)
        } else {
            None
        };
        if msg.kind != 2 {
            tx.execute(
                "DELETE FROM alt_overrides WHERE source_id=? AND ext_key=? AND kind IN (0,1)",
                params![source, ext],
            )?;
            reset_key(tx, source, &ext)?;
        } else {
            tx.execute("DELETE FROM alt_overrides WHERE kind=2 AND EXISTS (
                SELECT 1 FROM channels c WHERE c.source_id=alt_overrides.source_id AND c.ext_key=alt_overrides.ext_key
                AND c.alt_key=(SELECT alt_key FROM channels WHERE id=?))", [msg.channel_id])?;
        }
        tx.execute("INSERT OR REPLACE INTO alt_overrides(source_id,ext_key,kind,target_source_id,target_ext_key) VALUES (?,?,?,?,?)",
            params![source, ext, msg.kind, target.as_ref().map(|t| t.0), target.as_ref().map(|t| &t.1)])?;
        apply_overrides(tx, source)
    })
}

fn reset_key(tx: &Transaction, source: i64, ext: &str) -> Result<()> {
    let name: Option<String> = tx
        .query_row(
            "SELECT name FROM channels WHERE source_id=? AND ext_key=?",
            params![source, ext],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(name) = name {
        tx.execute(
            "UPDATE channels SET alt_key=? WHERE source_id=? AND ext_key=?",
            params![alt_key(&name), source, ext],
        )?;
    }
    Ok(())
}

pub fn clear_overrides(channel_id: i64) -> Result<()> {
    write_override(|tx| {
        let (source, ext) = identity(tx, channel_id)?;
        tx.execute(
            "DELETE FROM alt_overrides WHERE source_id=? AND ext_key=?",
            params![source, ext],
        )?;
        reset_key(tx, source, &ext)?;
        apply_overrides(tx, source)
    })
}

fn resolve_link(
    tx: &Transaction,
    source: i64,
    ext: &str,
    visiting: &mut HashSet<(i64, String)>,
) -> Result<Option<String>> {
    let exists: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM channels WHERE source_id=? AND ext_key=?)",
        params![source, ext],
        |r| r.get(0),
    )?;
    if !exists {
        return Ok(None);
    }
    if !visiting.insert((source, ext.to_owned())) {
        bail!("Alternate links contain a cycle");
    }
    let target: Option<(i64,String)> = tx.query_row("SELECT target_source_id,target_ext_key FROM alt_overrides WHERE source_id=? AND ext_key=? AND kind=1",
        params![source,ext], |r| Ok((r.get(0)?,r.get(1)?))).optional()?;
    let key = if let Some((ts, te)) = target {
        let exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM channels WHERE source_id=? AND ext_key=?)",
            params![ts, te],
            |r| r.get(0),
        )?;
        if exists {
            let key =
                resolve_link(tx, ts, &te, visiting)?.unwrap_or_else(|| format!("link:{ts}:{te}"));
            tx.execute("UPDATE channels SET alt_key=? WHERE (source_id=? AND ext_key=?) OR (source_id=? AND ext_key=?)", params![key,source,ext,ts,te])?;
            Some(key)
        } else {
            reset_key(tx, source, ext)?;
            tx.query_row(
                "SELECT alt_key FROM channels WHERE source_id=? AND ext_key=?",
                params![source, ext],
                |r| r.get(0),
            )?
        }
    } else {
        tx.query_row(
            "SELECT alt_key FROM channels WHERE source_id=? AND ext_key=?",
            params![source, ext],
            |r| r.get(0),
        )
        .optional()?
        .flatten()
    };
    visiting.remove(&(source, ext.to_owned()));
    Ok(key)
}

/// Resolve the stored graph, including incoming links from other sources.
/// Missing feeds retain their overrides until a later refresh restores them.
pub fn apply_overrides(tx: &Transaction, source_id: i64) -> Result<()> {
    let has_overrides: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM alt_overrides LIMIT 1)",
        [],
        |r| r.get(0),
    )?;
    if !has_overrides {
        return Ok(());
    }
    tx.execute(
        "UPDATE channels SET alt_key=NULL
         WHERE source_id=?1 AND ext_key IN (SELECT ext_key FROM alt_overrides WHERE source_id=?1 AND kind=0)",
        [source_id],
    )?;
    let mut stmt = tx.prepare(
        "WITH RECURSIVE affected(source_id,ext_key) AS (
        SELECT source_id,ext_key FROM alt_overrides WHERE source_id=?1 OR target_source_id=?1
        UNION
        SELECT o.source_id,o.ext_key FROM alt_overrides o JOIN affected a
        ON o.target_source_id=a.source_id AND o.target_ext_key=a.ext_key WHERE o.kind=1)
        SELECT a.source_id,a.ext_key FROM affected a JOIN alt_overrides o
        ON o.source_id=a.source_id AND o.ext_key=a.ext_key WHERE o.kind=1 ORDER BY o.id",
    )?;
    let links = stmt
        .query_map([source_id], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (source, ext) in links {
        resolve_link(tx, source, &ext, &mut HashSet::new())?;
    }
    tx.execute(
        "DELETE FROM alt_overrides WHERE kind=2 AND id IN (
        SELECT older.id FROM alt_overrides older
        CROSS JOIN channels a ON a.source_id=older.source_id AND a.ext_key=older.ext_key
        CROSS JOIN channels b ON b.alt_key=a.alt_key
        CROSS JOIN alt_overrides newer ON newer.source_id=b.source_id AND newer.ext_key=b.ext_key
        WHERE older.kind=2 AND newer.kind=2 AND newer.id>older.id)",
        [],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalisation() {
        let _db_guard = crate::sql::test_lock();
        for name in [
            "ESPN FHD",
            "ESPN HD",
            "ESPN ᴴᴰ",
            "ESPN ᶠᴴᴰ",
            "ESPN ᵁᴴᴰ",
            "ESPN ˢᴰ",
            "ESPN ᴿᴬᵂ",
            "ESPN (Backup)",
            "ESPN 1080p 50fps",
            "ESPN [backup 2]",
            "ESPN alt 1",
            "ESPN b2",
            "ESPN H.265 50 fps",
            " ESPN__HEVC...HQ ",
        ] {
            assert_eq!(alt_key(name).as_deref(), Some("espn"), "{name}");
        }
        assert_eq!(alt_key("US| ESPN HEVC").as_deref(), Some("us espn"));
        assert_eq!(alt_key("UK:Sky-News_HD").as_deref(), Some("uk sky news"));
        for (a, b) in [
            ("ESPN", "ESPN 2"),
            ("BBC One", "BBC One Scotland"),
            ("Sky Sports Main Event", "Sky Sports Main Event +1"),
            ("CNN", "CNN International"),
            ("UK: Sky News", "US: Sky News"),
            ("Channel", "HDTV Channel"),
            ("TV", "SHDTV"),
            ("Canal", "Canal plus"),
            ("Feed", "Feed raw"),
            ("Feed", "Feed vip"),
            ("Feed", "Feed multi"),
            ("Sky +1", "Sky +2"),
            ("TV", "ALT TV"),
            ("Bk", "BK Sports"),
            ("Radio", "Radio 576"),
        ] {
            assert_ne!(alt_key(a), alt_key(b), "{a} / {b}");
        }
        for name in ["", "HD FHD backup 2", "ᴴᴰ", "a", "[4K] 50 fps", "-"] {
            assert_eq!(alt_key(name), None, "{name}");
        }
    }

    #[test]
    fn qualities() {
        let _db_guard = crate::sql::test_lock();
        for (name, expected) in [
            ("ESPN", 0),
            ("HDTV Channel", 0),
            ("SHDTV", 0),
            ("ESPN sd", 1),
            ("ESPN 576i", 1),
            ("ESPN 480p", 1),
            ("ESPN ˢᴰ", 1),
            ("ESPN hd", 2),
            ("ESPN 720p", 2),
            ("ESPN ᴴᴰ", 2),
            ("ESPN ᶠᴴᴰ", 3),
            ("ESPN 1080i", 3),
            ("ESPN FHD", 3),
            ("ESPN UHD HD", 4),
            ("ESPN ᵁᴴᴰ", 4),
            ("ESPN 2160p", 4),
            ("ESPN 4k", 4),
            ("ESPN 8k", 4),
        ] {
            assert_eq!(quality(name), expected, "{name}");
        }
    }

    fn source(tx: &Transaction, name: &str, enabled: bool) -> i64 {
        tx.execute(
            "INSERT INTO sources(name,enabled) VALUES (?,?)",
            params![name, enabled],
        )
        .unwrap();
        tx.last_insert_rowid()
    }

    fn feed(tx: &Transaction, source: i64, ext: &str, name: &str) -> i64 {
        tx.execute("INSERT INTO channels(source_id,ext_key,name,url,media_type,favorite,quality,alt_key) VALUES (?,?,?,'http://localhost/feed',0,0,?,?)",params![source,ext,name,quality(name),alt_key(name)]).unwrap();
        tx.last_insert_rowid()
    }

    fn key(id: i64) -> Option<String> {
        crate::sql::get_conn()
            .unwrap()
            .query_row("SELECT alt_key FROM channels WHERE id=?", [id], |r| {
                r.get(0)
            })
            .unwrap()
    }

    fn override_feed(id: i64, kind: i32, target: Option<i64>) {
        set_override(AltOverride {
            channel_id: id,
            kind,
            target_channel_id: target,
        })
        .unwrap();
    }

    #[test]
    fn alternates_order_and_filter() {
        let _db_guard = crate::sql::test_lock();
        crate::sql::test_db();
        let (base, same, other, uhd, preferred) = crate::sql::do_tx(|tx| {
            let s = source(tx, "alt-order-a", true);
            let t = source(tx, "alt-order-b", true);
            let disabled = source(tx, "alt-order-disabled", false);
            let base = feed(tx, s, "base", "OrderTest HD");
            let same = feed(tx, s, "same", "OrderTest FHD");
            let other = feed(tx, t, "other", "OrderTest FHD");
            let uhd = feed(tx, t, "uhd", "OrderTest UHD");
            let preferred = feed(tx, t, "pref", "OrderTest SD");
            feed(tx, disabled, "disabled", "OrderTest UHD");
            let no_url = feed(tx, s, "no-url", "OrderTest UHD");
            tx.execute("UPDATE channels SET url=NULL WHERE id=?", [no_url])?;
            let movie = feed(tx, s, "movie", "OrderTest UHD");
            tx.execute("UPDATE channels SET media_type=1 WHERE id=?", [movie])?;
            Ok((base, same, other, uhd, preferred))
        })
        .unwrap();
        override_feed(preferred, 2, None);
        let rows = get_alternates(base).unwrap();
        assert_eq!(
            rows.iter().map(|r| r.id.unwrap()).collect::<Vec<_>>(),
            [preferred, uhd, same, other]
        );
        assert_eq!(rows[1].quality, 4);
        assert_eq!(rows[1].alt_key.as_deref(), Some("ordertest"));
        override_feed(same, 2, None);
        assert_eq!(get_alternates(base).unwrap()[0].id, Some(same));
        let count: i64 = crate::sql::get_conn().unwrap().query_row(
            "SELECT COUNT(*) FROM alt_overrides o JOIN channels c ON c.source_id=o.source_id AND c.ext_key=o.ext_key WHERE o.kind=2 AND c.id=?",
            [preferred], |r| r.get(0)).unwrap();
        assert_eq!(count, 0);
    }

    #[test]
    fn overrides_survive_refresh_and_clear() {
        let _db_guard = crate::sql::test_lock();
        crate::sql::test_db();
        let (s, t, a, b, _short) = crate::sql::do_tx(|tx| {
            let s = source(tx, "alt-refresh-a", true);
            let t = source(tx, "alt-refresh-b", true);
            Ok((
                s,
                t,
                feed(tx, s, "a", "RefreshTest HD"),
                feed(tx, t, "b", "OtherTest FHD"),
                feed(tx, t, "short", "X"),
            ))
        })
        .unwrap();
        override_feed(a, 0, None);
        assert_eq!(key(a), None);
        override_feed(a, 1, Some(b));
        assert_eq!(key(a), key(b));
        override_feed(a, 2, None);
        let (a, b, short) = crate::sql::do_tx(|tx| {
            tx.execute(
                "DELETE FROM channels WHERE source_id IN (?,?)",
                params![s, t],
            )?;
            let a = feed(tx, s, "a", "RefreshTest UHD");
            let b = feed(tx, t, "b", "OtherTest HD");
            let short = feed(tx, t, "short", "X");
            apply_overrides(tx, s)?;
            Ok((a, b, short))
        })
        .unwrap();
        assert_eq!(key(a), key(b));
        assert_eq!(get_alternates(b).unwrap()[0].id, Some(a));
        assert_eq!(preferred_channel(b).unwrap(), Some(a));
        clear_overrides(a).unwrap();
        assert_eq!(key(a).as_deref(), Some("refreshtest"));
        override_feed(a, 1, Some(short));
        assert_eq!(key(a), key(short));
        assert!(key(a).unwrap().starts_with("link:"));
        override_feed(a, 0, None);
        assert_eq!(key(a), None);
        clear_overrides(a).unwrap();
        crate::sql::do_tx(|tx| {
            tx.execute("UPDATE channels SET ext_key=NULL WHERE id=?", [a])?;
            Ok(())
        })
        .unwrap();
        assert!(
            set_override(AltOverride {
                channel_id: a,
                kind: 0,
                target_channel_id: None
            })
            .unwrap_err()
            .to_string()
            .contains("Refresh")
        );
        assert!(
            clear_overrides(a)
                .unwrap_err()
                .to_string()
                .contains("Refresh")
        );
    }

    #[test]
    fn incoming_links_chains_missing_feeds_and_cycles() {
        let _db_guard = crate::sql::test_lock();
        crate::sql::test_db();
        let (s, t, a, b, c) = crate::sql::do_tx(|tx| {
            let s = source(tx, "alt-chain-a", true);
            let t = source(tx, "alt-chain-b", true);
            Ok((
                s,
                t,
                feed(tx, s, "a", "ChainA"),
                feed(tx, t, "b", "ChainB"),
                feed(tx, t, "c", "ChainC"),
            ))
        })
        .unwrap();
        override_feed(a, 1, Some(b));
        override_feed(b, 1, Some(c));
        assert_eq!(key(a), key(c));
        assert!(
            set_override(AltOverride {
                channel_id: c,
                kind: 1,
                target_channel_id: Some(a)
            })
            .is_err()
        );
        crate::sql::do_tx(|tx| {
            tx.execute(
                "UPDATE channels SET name='ChainNew',alt_key='chainnew' WHERE id=?",
                [c],
            )?;
            apply_overrides(tx, t)
        })
        .unwrap();
        assert_eq!(key(a).as_deref(), Some("chainnew"));
        crate::sql::do_tx(|tx| {
            tx.execute("DELETE FROM channels WHERE id=?", [c])?;
            apply_overrides(tx, t)
        })
        .unwrap();
        assert_eq!(key(a).as_deref(), Some("chainb"));
        crate::sql::do_tx(|tx| {
            feed(tx, t, "c", "ChainReturned");
            apply_overrides(tx, t)
        })
        .unwrap();
        assert_eq!(key(a).as_deref(), Some("chainreturned"));
        assert!(get_alternates(a).unwrap().len() >= 2);
        assert_ne!(s, t);
    }

    #[test]
    fn unlink_and_missing_feed_overrides_survive_refresh() {
        let _db_guard = crate::sql::test_lock();
        crate::sql::test_db();
        let (source, a, b) = crate::sql::do_tx(|tx| {
            let source = source(tx, "alt-absent", true);
            Ok((
                source,
                feed(tx, source, "a", "AbsentTest HD"),
                feed(tx, source, "b", "AbsentTest SD"),
            ))
        })
        .unwrap();
        override_feed(a, 0, None);
        let a = crate::sql::do_tx(|tx| {
            tx.execute("DELETE FROM channels WHERE id=?", [a])?;
            apply_overrides(tx, source)?;
            let a = feed(tx, source, "a", "AbsentTest FHD");
            apply_overrides(tx, source)?;
            Ok(a)
        })
        .unwrap();
        assert_eq!(key(a), None);
        override_feed(a, 1, Some(b));
        assert_eq!(key(a), key(b));
        let a = crate::sql::do_tx(|tx| {
            tx.execute("DELETE FROM channels WHERE id=?", [a])?;
            apply_overrides(tx, source)?;
            let count: i64 = tx.query_row(
                "SELECT COUNT(*) FROM alt_overrides WHERE source_id=? AND ext_key='a'",
                [source],
                |r| r.get(0),
            )?;
            assert_eq!(count, 1);
            let a = feed(tx, source, "a", "AbsentTest UHD");
            apply_overrides(tx, source)?;
            Ok(a)
        })
        .unwrap();
        assert_eq!(key(a), key(b));
        clear_overrides(a).unwrap();
        assert_eq!(key(a).as_deref(), Some("absenttest"));
    }

    #[test]
    fn fast_path_matches_regex_reference() {
        use regex::Regex;
        let sep = Regex::new(r"[|:\-_\.\[\](){}\s]+").unwrap();
        let sup = Regex::new(r"[ᴬ-ᵿᶛ-ᶿ⁰-⁹ˢˣ]+").unwrap();
        let codec = Regex::new(r"(?i)\bh\.26([45])\b").unwrap();
        let ref_tokens = |name: &str| -> Vec<String> {
            let n = sup.replace_all(name, " ");
            let n = codec.replace_all(&n, "h26$1").to_lowercase();
            sep.split(&n)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect()
        };
        let mut buf = String::new();
        let mut spans = Vec::new();
        for sample in [
            "ESPN H.265 50 fps",
            "ESPN h.264!",
            "ESPN ah.265",
            "ESPN h.265a",
            "ESPN _h.265",
            "ESPN H.265_HD",
            "UK:Sky-News_HD ᴴᴰ ᴿᴬᵂ",
            "Café München ᶠᴴᴰ (Backup 2)",
            "H.264",
            "h.265.1080p",
            "Channel\twith\u{00A0}nbsp",
            "ᵁᴴᴰ ESPN 8k",
            "ΑΝΤΙΣ HD",
            "a\x0bb\x0cc\x1cd|e:f(g)h{i}j[k]",
            "",
            "---",
        ] {
            tokens_into(sample, &mut buf, &mut spans);
            let got: Vec<&str> = spans.iter().map(|&(s, e)| &buf[s..e]).collect();
            let expected = ref_tokens(sample);
            assert_eq!(got, expected, "token mismatch for {sample:?}");
        }
    }
}
