//! What the person did, in SQLite: a row for each marked entry, and a row for
//! each other part of the state.

use std::collections::HashMap;
use std::path::Path;

use anyhow::Result;
use brentv::state::{Key, Mark, State};
use brentv::util::hash;
use rusqlite::{Connection, params};

pub struct User {
    pub db: Connection,
    /// The parts of the state as they are stored.
    known: HashMap<&'static str, u64>,
}

/// How sure it must be that a change stays.
#[derive(Clone, Copy, PartialEq)]
pub enum Sync {
    /// It survives the end of the program at once, and a power failure from
    /// the next checkpoint on.
    Normal,
    /// It survives a power failure at once.
    Full,
}

impl User {
    pub fn open(path: &Path, sync: Sync) -> Result<User> {
        let db = Connection::open(path)?;
        db.pragma_update(None, "journal_mode", "WAL")?;
        db.pragma_update(
            None,
            "synchronous",
            if sync == Sync::Full { "FULL" } else { "NORMAL" },
        )?;
        db.pragma_update(None, "temp_store", "MEMORY")?;
        db.set_prepared_statement_cache_capacity(64);
        let version: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if version == 0 {
            db.execute_batch(
                "BEGIN IMMEDIATE;
                CREATE TABLE mark(
                    source INTEGER NOT NULL, key TEXT NOT NULL,
                    favorite INTEGER NOT NULL DEFAULT 0, favorite_at INTEGER,
                    hidden INTEGER NOT NULL DEFAULT 0,
                    watched INTEGER, unwatched INTEGER,
                    position INTEGER, position_at INTEGER,
                    episode TEXT, kind INTEGER, ext INTEGER,
                    PRIMARY KEY(source, key)
                ) STRICT, WITHOUT ROWID;
                CREATE TABLE part(name TEXT PRIMARY KEY, value TEXT NOT NULL) STRICT, WITHOUT ROWID;
                PRAGMA user_version = 1;
                COMMIT;",
            )?;
        }
        Ok(User {
            db,
            known: HashMap::new(),
        })
    }

    pub fn write_mark(&self, m: &Mark) -> Result<()> {
        if !m.is_used() {
            let mut gone = self
                .db
                .prepare_cached("DELETE FROM mark WHERE source = ? AND key = ?")?;
            gone.execute(params![m.key.source, m.key.key])?;
            return Ok(());
        }
        let episode = m.episode.as_ref().map(serde_json::to_string).transpose()?;
        let (kind, ext) = place(&m.key).unzip();
        let mut put = self.db.prepare_cached(
            "INSERT INTO mark VALUES(?,?,?,?,?,?,?,?,?,?,?,?)
            ON CONFLICT DO UPDATE SET favorite = excluded.favorite, favorite_at = excluded.favorite_at,
                hidden = excluded.hidden, watched = excluded.watched, unwatched = excluded.unwatched,
                position = excluded.position, position_at = excluded.position_at, episode = excluded.episode",
        )?;
        put.execute(params![
            m.key.source,
            m.key.key,
            m.favorite,
            m.favorite_at,
            m.hidden,
            m.watched,
            m.unwatched,
            m.position,
            m.position_at,
            episode,
            kind,
            ext.map(|e| e as i64)
        ])?;
        Ok(())
    }

    /// Writes the parts that differ from what is stored, but for the marks.
    pub fn write_parts(&mut self, state: &State) -> Result<()> {
        self.write_texts(parts(state))
    }

    pub fn write_texts(&mut self, parts: Vec<(&'static str, String)>) -> Result<()> {
        for (name, value) in parts {
            let new = hash(&[value.as_bytes()]);
            if self.known.insert(name, new) != Some(new) {
                let mut put = self
                    .db
                    .prepare_cached("INSERT OR REPLACE INTO part VALUES(?, ?)")?;
                put.execute(params![name, value])?;
            }
        }
        Ok(())
    }

    pub fn begin(&self) -> Result<()> {
        Ok(self
            .db
            .prepare_cached("BEGIN IMMEDIATE")?
            .execute([])
            .map(|_| ())?)
    }

    pub fn commit(&self) -> Result<()> {
        Ok(self.db.prepare_cached("COMMIT")?.execute([]).map(|_| ())?)
    }
}

/// Kind and number of the entry a key names; for an episode of its series.
pub fn place(key: &Key) -> Option<(u8, u64)> {
    let text = &key.key;
    if let Some((url, name)) = text.split_once('\t') {
        return Some((
            brentv::refresh::kind_of(url),
            brentv::catalog::playlist_id(url, name),
        ));
    }
    let (kind, id) = match text.strip_prefix("episode:") {
        Some(rest) => (2, rest.split(':').next()?),
        None => (
            text.split(':').next()?.parse().ok()?,
            text.split_once(':')?.1,
        ),
    };
    Some((kind, id.parse::<i64>().ok()? as u64))
}

const PARTS: [&str; 13] = [
    "sources",
    "next",
    "groups",
    "overrides",
    "settings",
    "media",
    "recordings",
    "downloads",
    "sync",
    "local",
    "seen",
    "window",
    "fonts",
];

pub fn parts(s: &State) -> Vec<(&'static str, String)> {
    fn json(value: &impl serde::Serialize) -> String {
        serde_json::to_string(value).unwrap_or_default()
    }
    let texts = [
        json(&s.sources),
        json(&s.next),
        json(&s.groups),
        json(&s.overrides),
        json(&s.settings),
        json(&s.media),
        json(&s.recordings),
        json(&s.downloads),
        json(&s.sync),
        json(&s.local),
        json(&s.seen),
        json(&s.window),
        json(&s.fonts),
    ];
    PARTS.into_iter().zip(texts).collect()
}
