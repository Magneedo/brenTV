//! The whole library in SQLite: the lists in one database, what the person
//! did in another, so that a long import never keeps a short write waiting
//! and a damaged list never takes anything of the person's with it.

use std::cell::{OnceCell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use anyhow::{Context, Result};
use brentv::alike;
use brentv::kind::{PATHS, SERIES};
use brentv::state::{Key, Mark, Sort, SourceKind, State};
use brentv::store::{HISTORY, Item, View};
use memchr::memmem::{self, Finder};
use rusqlite::functions::FunctionFlags;
use rusqlite::{Connection, OptionalExtension, params};

use crate::data::{Data, Entry, List};
use crate::user::{Sync, User, place};
use crate::{Ask, Done, Library, Tile, Work};

/// The ways to look for a text.
#[derive(Clone, Copy, PartialEq)]
pub enum Search {
    /// SQLite's own LIKE on each name.
    Like,
    /// A function of the app's on each name.
    Function,
    /// An index of all triples of letters.
    Triples,
    /// The names in memory from the first search on.
    Memory,
}

#[derive(Clone, Copy)]
pub struct Tune {
    pub page: u32,
    /// Bytes of a database that may be mapped into memory.
    pub map: i64,
    /// KiB of pages a connection keeps.
    pub cache: i64,
    pub search: Search,
    /// An index of the names, for lists in their order.
    pub names: bool,
}

const SCHEMA: &str = "
CREATE TABLE part(
    id INTEGER PRIMARY KEY, source INTEGER NOT NULL, kind INTEGER NOT NULL,
    visible INTEGER NOT NULL DEFAULT 0, UNIQUE(source, kind)
) STRICT;
CREATE TABLE category(
    id INTEGER PRIMARY KEY, source INTEGER NOT NULL, name TEXT NOT NULL, kinds INTEGER NOT NULL,
    hidden INTEGER NOT NULL DEFAULT 0, UNIQUE(source, name)
) STRICT;
-- In the order of the providers' lists: id is order << 6 | part, with gaps for
-- entries that come later. hidden: 1 itself, 2 its category.
CREATE TABLE entry(
    id INTEGER PRIMARY KEY, part INTEGER NOT NULL, ext INTEGER NOT NULL, name TEXT NOT NULL,
    category INTEGER, hidden INTEGER NOT NULL, alike INTEGER NOT NULL, days INTEGER NOT NULL,
    link TEXT NOT NULL, guide TEXT, headers TEXT
) STRICT;";
const INDEXES: &str = "
CREATE UNIQUE INDEX entry_ext ON entry(part, ext);
CREATE INDEX entry_part ON entry(part) WHERE hidden = 0;
CREATE INDEX entry_category ON entry(category, hidden);
CREATE INDEX entry_alike ON entry(alike) WHERE alike <> 0;
CREATE INDEX entry_hidden ON entry(hidden) WHERE hidden > 0;";
const NAMES: &str = "CREATE INDEX entry_name ON entry(name, part) WHERE hidden = 0;";
const TRIPLES: &str = "
CREATE VIRTUAL TABLE entry_text USING fts5(
    name, content = 'entry', content_rowid = 'id', tokenize = 'trigram', detail = 'none', columnsize = 0
);
INSERT INTO entry_text(entry_text) VALUES('rebuild');";
/// Free places after each entry.
const GAP: i64 = 1 << 10;

/// The names that can be seen, in lower case, in the order of the ids.
struct Names {
    ids: Vec<i64>,
    ends: Vec<u32>,
    text: Vec<u8>,
    /// Of names as they are.
    sorted: OnceCell<Vec<u32>>,
}

enum Shown {
    /// The table or its index of names, page by page: where the last ended.
    Pages {
        sort: Sort,
        parts: Vec<i64>,
        last: (usize, i64),
    },
    Rows(Vec<i64>),
    Tiles(Vec<(Tile, i64)>),
}

type Words = Rc<RefCell<(Vec<Finder<'static>>, Vec<u8>)>>;
struct Listed {
    id: i64,
    source: u32,
    kind: u8,
    visible: usize,
}

pub struct Lite {
    user: User,
    state: State,
    folder: PathBuf,
    tune: Tune,
    parts: Vec<Listed>,
    words: Words,
    names: OnceCell<Names>,
    shown: Shown,
    /// Ids of the last page, and where it began.
    page: (usize, Vec<i64>),
}

fn catalog(folder: &Path) -> PathBuf {
    folder.join("catalog.sqlite")
}

impl Lite {
    pub fn open(folder: &Path, tune: Tune, sync: Sync) -> Result<Lite> {
        let user = User::open(&folder.join("user.sqlite"), sync)?;
        user.db.execute_batch(
            "CREATE INDEX IF NOT EXISTS mark_favorite ON mark(source, kind, ext) WHERE favorite > 0;
            CREATE INDEX IF NOT EXISTS mark_watched ON mark(watched) WHERE watched IS NOT NULL;
            PRAGMA wal_autocheckpoint = 0;",
        )?;
        user.db.set_prepared_statement_cache_capacity(128);
        let words = Words::default();
        if tune.search == Search::Function {
            // Rusqlite wants what may move between threads; this never does.
            struct Still(Words);
            unsafe impl Send for Still {}
            let own = Still(words.clone());
            let flags = FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC;
            user.db.create_scalar_function("has", 1, flags, move |c| {
                let own = &own;
                let mut own = own.0.borrow_mut();
                let (words, lower) = &mut *own;
                lower.clear();
                lower.extend(
                    c.get_raw(0)
                        .as_bytes()
                        .unwrap_or(b"")
                        .iter()
                        .map(u8::to_ascii_lowercase),
                );
                Ok(words.iter().all(|w| w.find(lower).is_some()))
            })?;
        }
        let mut lite = Lite {
            user,
            state: State::default(),
            folder: folder.into(),
            tune,
            parts: vec![],
            words,
            names: OnceCell::new(),
            shown: Shown::Rows(vec![]),
            page: (0, vec![]),
        };
        lite.read_parts()?;
        if catalog(folder).exists() {
            lite.attach()?;
            // Two files are not written at once: a crash between them shows here.
            let flags = |db: &str| lite.number(&format!("PRAGMA {db}.application_id"));
            if flags("main")? != flags("c")? {
                lite.user.begin()?;
                apply_marks(&lite.user.db, "c", "main", &hidden_groups(&lite.state))?;
                lite.user.commit()?;
                lite.count()?;
            }
        }
        Ok(lite)
    }

    fn number(&self, sql: &str) -> Result<i64> {
        Ok(self.user.db.query_row(sql, [], |r| r.get(0))?)
    }

    /// The state but for the marks, which stay where they are.
    fn read_parts(&mut self) -> Result<()> {
        let mut state = serde_json::Map::new();
        let mut parts = self.user.db.prepare("SELECT name, value FROM main.part")?;
        let mut rows = parts.query([])?;
        while let Some(row) = rows.next()? {
            state.insert(
                row.get(0)?,
                serde_json::from_str(row.get_ref(1)?.as_str()?)?,
            );
        }
        self.state = serde_json::from_value(serde_json::Value::Object(state))?;
        Ok(())
    }

    fn db(&self) -> &Connection {
        &self.user.db
    }

    fn attach(&mut self) -> Result<()> {
        self.db()
            .execute("ATTACH ? AS c", [catalog(&self.folder).to_str()])?;
        settings(self.db(), "c", self.tune)?;
        self.count()
    }

    fn count(&mut self) -> Result<()> {
        let mut all = self
            .user
            .db
            .prepare_cached("SELECT id, source, kind, visible FROM c.part ORDER BY id")?;
        let listed = |r: &rusqlite::Row| {
            Ok(Listed {
                id: r.get(0)?,
                source: r.get(1)?,
                kind: r.get(2)?,
                visible: r.get::<_, u32>(3)? as usize,
            })
        };
        self.parts = all
            .query_map([], listed)?
            .collect::<rusqlite::Result<_>>()?;
        self.names = OnceCell::new();
        Ok(())
    }

    // --- Lists ---

    /// The parts of these kinds, and how many of their entries can be seen.
    fn chosen(&self, kinds: [bool; 3]) -> (Vec<i64>, usize) {
        let on = |p: &&Listed| {
            let source = self.state.sources.iter().find(|s| s.id == p.source);
            kinds[p.kind as usize]
                && source.is_some_and(|s| s.enabled && s.imports[p.kind as usize])
        };
        let chosen: Vec<_> = self.parts.iter().filter(on).collect();
        (
            chosen.iter().map(|p| p.id).collect(),
            chosen.iter().map(|p| p.visible).sum(),
        )
    }

    /// A condition, if not all parts are chosen. The plus keeps SQLite from
    /// using an index for it.
    fn among(&self, parts: &[i64], plus: &str) -> String {
        if parts.len() == self.parts.len() {
            return String::new();
        }
        let ids: Vec<String> = parts.iter().map(i64::to_string).collect();
        format!(" AND {plus}e.part IN ({})", ids.join(","))
    }

    fn ids(&self, sql: &str, with: impl rusqlite::Params) -> Result<Vec<i64>> {
        let mut found = self.db().prepare_cached(sql)?;
        let mut rows = found.query(with)?;
        let mut all = vec![];
        while let Some(row) = rows.next()? {
            all.push(row.get_ref(0)?.as_i64()?);
        }
        Ok(all)
    }

    /// All names in memory; their order too when it is asked for.
    fn names(&mut self, ordered: bool) -> Result<&Names> {
        let ordered = ordered && !self.tune.names;
        if ordered && self.names.get().is_some_and(|n| n.sorted.get().is_none()) {
            self.names.take();
        }
        if self.names.get().is_none() {
            let mut names = Names {
                ids: vec![],
                ends: vec![],
                text: vec![],
                sorted: OnceCell::new(),
            };
            let mut all = self
                .db()
                .prepare("SELECT id, name FROM c.entry NOT INDEXED WHERE hidden = 0 ORDER BY id")?;
            let mut rows = all.query([])?;
            while let Some(r) = rows.next()? {
                names.ids.push(r.get_ref(0)?.as_i64()?);
                names.text.extend_from_slice(r.get_ref(1)?.as_bytes()?);
                names.ends.push(names.text.len() as u32);
                names.text.push(b'\n');
            }
            if ordered {
                names.sort();
            }
            names.text.make_ascii_lowercase();
            let _ = self.names.set(names);
        }
        self.names.get().context("no names")
    }

    fn try_list(&mut self, ask: &Ask) -> Result<usize> {
        let (parts, count) = self.chosen(ask.kinds);
        let among = self.among(&parts, "+");
        let text = ask.text.to_ascii_lowercase();
        let words: Vec<&str> = match ask.words {
            true => text.split(' ').filter(|w| !w.is_empty()).collect(),
            false => Some(&text[..])
                .filter(|t| !t.is_empty())
                .into_iter()
                .collect(),
        };
        let like = |name: &str| -> String {
            let escape = |w: &str| {
                w.replace('\'', "''")
                    .replace('\\', "\\\\")
                    .replace('%', "\\%")
                    .replace('_', "\\_")
            };
            words
                .iter()
                .map(|w| format!(" AND {name} LIKE '%{}%' ESCAPE '\\'", escape(w)))
                .collect()
        };
        let has = match self.tune.search {
            _ if words.is_empty() => String::new(),
            Search::Function => {
                self.words.borrow_mut().0 =
                    words.iter().map(|w| Finder::new(w).into_owned()).collect();
                " AND has(e.name)".into()
            }
            _ => like("e.name"),
        };
        let order = match ask.sort {
            Sort::Provider => "e.id",
            Sort::Up => "e.name, e.part, e.id",
            Sort::Down => "e.name DESC, e.part DESC, e.id DESC",
        };
        self.page.1.clear();
        self.shown = match ask.view {
            View::Favorites | View::History => {
                let (index, which, order) = match (ask.view, ask.sort) {
                    (View::History, _) => (
                        "mark_watched",
                        "m.watched IS NOT NULL",
                        "m.watched DESC, m.source, m.key DESC",
                    ),
                    (_, Sort::Provider) => ("mark_favorite", "m.favorite > 0", "m.favorite, e.id"),
                    (_, Sort::Up) => ("mark_favorite", "m.favorite > 0", "1, e.id"),
                    (_, Sort::Down) => ("mark_favorite", "m.favorite > 0", "1 DESC, e.id"),
                };
                let sql = format!(
                    "SELECT coalesce(m.episode ->> '$.name', e.name), p.kind, m.favorite > 0, e.id
                    FROM main.mark m INDEXED BY {index} CROSS JOIN c.part p ON p.source = m.source AND p.kind = m.kind
                    CROSS JOIN c.entry e INDEXED BY entry_ext ON e.part = p.id AND e.ext = m.ext
                    WHERE {which} AND e.hidden = 0{among}{} ORDER BY {order}",
                    has.replace("e.name", "coalesce(m.episode ->> '$.name', e.name)")
                );
                let mut found = self.db().prepare_cached(&sql)?;
                let tiles = found.query_map([], |r| {
                    Ok((
                        Tile {
                            name: r.get(0)?,
                            kind: r.get(1)?,
                            favorite: r.get(2)?,
                        },
                        r.get(3)?,
                    ))
                })?;
                Shown::Tiles(tiles.collect::<rusqlite::Result<_>>()?)
            }
            View::Categories | View::FavoriteCategories if ask.group.is_none() => {
                self.categories(ask, &words)?
            }
            _ if ask.group.is_some() => {
                let sql = format!(
                    "SELECT e.id FROM c.entry e INDEXED BY entry_category WHERE e.category IN
                    (SELECT id FROM c.category WHERE name = ?) AND e.hidden = 0{among}{has} ORDER BY {order}"
                );
                Shown::Rows(self.ids(&sql, [ask.group.as_deref()])?)
            }
            _ if ask.hidden => {
                let sql = format!(
                    "SELECT e.id FROM c.entry e INDEXED BY entry_hidden WHERE e.hidden > 0{among}{has} ORDER BY {order}"
                );
                Shown::Rows(self.ids(&sql, [])?)
            }
            _ if words.is_empty() && (ask.sort == Sort::Provider || self.tune.names) => {
                self.shown = Shown::Pages {
                    sort: ask.sort,
                    parts,
                    last: (0, 0),
                };
                return Ok(count);
            }
            _ if self.tune.search == Search::Memory => {
                let chosen = parts.iter().fold(0u64, |all, p| all | 1 << p);
                let by_name = ask.sort != Sort::Provider;
                Shown::Rows(self.names(by_name)?.search(&words, ask.sort, chosen))
            }
            _ if self.tune.search == Search::Triples
                && words.iter().all(|w| w.len() > 2)
                && !words.is_empty() =>
            {
                let sql = format!(
                    "SELECT e.id FROM c.entry_text t CROSS JOIN c.entry e ON e.id = t.rowid
                    WHERE e.hidden = 0{among}{} ORDER BY {order}",
                    like("t.name").replace(" ESCAPE '\\'", "")
                );
                Shown::Rows(self.ids(&sql, [])?)
            }
            _ => {
                // The index of names has all that is needed, close together.
                let sql = format!(
                    "SELECT e.id FROM c.entry e INDEXED BY entry_name WHERE e.hidden = 0{}{has}{}",
                    self.among(&parts, ""),
                    if ask.sort == Sort::Provider {
                        ""
                    } else {
                        " ORDER BY e.name, e.part, e.id"
                    }
                );
                let mut rows = self.ids(&sql, [])?;
                match ask.sort {
                    Sort::Provider => rows.sort_unstable(),
                    Sort::Up => {}
                    Sort::Down => rows.reverse(),
                }
                Shown::Rows(rows)
            }
        };
        Ok(match &self.shown {
            Shown::Pages { .. } => count,
            Shown::Rows(rows) => rows.len(),
            Shown::Tiles(tiles) => tiles.len(),
        })
    }

    fn categories(&self, ask: &Ask, words: &[&str]) -> Result<Shown> {
        let mut found = self
            .db()
            .prepare_cached("SELECT source, name, kinds, hidden FROM c.category ORDER BY id")?;
        let mut rows = found.query([])?;
        let mut all: Vec<(i64, usize, String)> = vec![];
        while let Some(r) = rows.next()? {
            let (source, name, kinds, hidden): (u32, String, u8, bool) =
                (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?);
            let mark = self
                .state
                .groups
                .iter()
                .find(|m| m.key.source == source && m.key.key == name);
            let favorite = mark.map_or(0, |m| m.favorite);
            let fits =
                kinds.count_ones() > 1 || (0..3).any(|k| kinds >> k & 1 != 0 && ask.kinds[k]);
            let lower = name.to_ascii_lowercase();
            let wanted = ask.view == View::Categories || favorite > 0;
            if hidden == ask.hidden && fits && wanted && words.iter().all(|w| lower.contains(w)) {
                all.push((favorite, all.len(), name));
            }
        }
        all.sort_by(|a, b| {
            (a.0 == 0).cmp(&(b.0 == 0)).then_with(|| match ask.sort {
                Sort::Provider => (a.0, a.1).cmp(&(b.0, b.1)),
                Sort::Up => a.2.cmp(&b.2),
                Sort::Down => b.2.cmp(&a.2),
            })
        });
        let tile = |g: (i64, usize, String)| {
            (
                Tile {
                    name: g.2,
                    kind: 9,
                    favorite: g.0 > 0,
                },
                0,
            )
        };
        Ok(Shown::Tiles(all.into_iter().map(tile).collect()))
    }

    /// All ids of the list, for a jump into the middle of it.
    fn all_ids(&self, sort: Sort, parts: &[i64]) -> Result<Vec<i64>> {
        if sort != Sort::Provider {
            let among = self.among(parts, "");
            let sql = format!(
                "SELECT id FROM c.entry e INDEXED BY entry_name WHERE hidden = 0{among} ORDER BY name, part, id"
            );
            let mut all = self.ids(&sql, [])?;
            if sort == Sort::Down {
                all.reverse();
            }
            return Ok(all);
        }
        let sql = "SELECT id FROM c.entry INDEXED BY entry_part WHERE part = ? AND hidden = 0 ORDER BY id";
        let mut all = vec![];
        for part in parts {
            all.extend(self.ids(sql, [part])?);
        }
        // Runs that are in order already.
        all.sort();
        Ok(all)
    }

    fn try_page(&mut self, from: usize, count: usize, out: &mut Vec<Tile>) -> Result<()> {
        const ROW: &str = "SELECT e.name, p.kind, EXISTS(SELECT 1 FROM main.mark m INDEXED BY mark_favorite WHERE
            m.source = p.source AND m.kind = p.kind AND m.ext = e.ext AND m.favorite > 0 AND m.episode IS NULL),
            e.id FROM c.entry e";
        const PART: &str = "CROSS JOIN c.part p ON p.id = e.part";
        fn tile(r: &rusqlite::Row) -> Result<(Tile, i64)> {
            Ok((
                Tile {
                    name: r.get(0)?,
                    kind: r.get(1)?,
                    favorite: r.get(2)?,
                },
                r.get(3)?,
            ))
        }
        self.page = (from, vec![]);
        if let Shown::Pages {
            sort, parts, last, ..
        } = &mut self.shown
        {
            let (sort, parts, last) = (*sort, std::mem::take(parts), *last);
            let goes_on = from == last.0 && sort == Sort::Provider;
            if from == 0 || goes_on {
                let after = if from == 0 { i64::MIN } else { last.1 };
                let among = self.among(&parts, "+");
                let sql = match (sort, &parts[..]) {
                    (Sort::Provider, [part]) => format!(
                        "{ROW} INDEXED BY entry_part {PART} WHERE e.part = {part} AND e.hidden = 0 AND e.id > ? ORDER BY e.id LIMIT ?"
                    ),
                    (Sort::Provider, _) => format!(
                        "{ROW} NOT INDEXED {PART} WHERE e.hidden = 0{among} AND e.id > ? ORDER BY e.id LIMIT ?"
                    ),
                    (Sort::Up, _) => format!(
                        "{ROW} INDEXED BY entry_name {PART} WHERE e.hidden = 0{among} AND +e.id > ? ORDER BY e.name, e.part, e.id LIMIT ?"
                    ),
                    (Sort::Down, _) => format!(
                        "{ROW} INDEXED BY entry_name {PART} WHERE e.hidden = 0{among} AND +e.id > ? ORDER BY e.name DESC, e.part DESC, e.id DESC LIMIT ?"
                    ),
                };
                let mut ids = vec![];
                {
                    let mut found = self.db().prepare_cached(&sql)?;
                    let mut rows = found.query(params![after, count as i64])?;
                    while let Some(row) = rows.next()? {
                        let (tile, id) = tile(row)?;
                        out.push(tile);
                        ids.push(id);
                    }
                }
                self.shown = Shown::Pages {
                    sort,
                    parts,
                    last: (from + count, *ids.last().unwrap_or(&i64::MAX)),
                };
                self.page.1 = ids;
                return Ok(());
            }
            self.shown = Shown::Rows(self.all_ids(sort, &parts)?);
        }
        match &self.shown {
            Shown::Rows(all) => {
                let mut one = self
                    .db()
                    .prepare_cached(&format!("{ROW} {PART} WHERE e.id = ?"))?;
                let mut ids = vec![];
                for id in all.iter().skip(from).take(count) {
                    let mut rows = one.query([id])?;
                    if let Some(row) = rows.next()? {
                        out.push(tile(row)?.0);
                        ids.push(*id);
                    }
                }
                drop(one);
                self.page.1 = ids;
            }
            Shown::Tiles(tiles) => {
                let (new, ids): (Vec<_>, Vec<_>) =
                    tiles.iter().skip(from).take(count).cloned().unzip();
                out.extend(new);
                self.page.1 = ids;
            }
            Shown::Pages { .. } => unreachable!(),
        }
        Ok(())
    }

    fn try_item(&mut self, at: usize) -> Result<Item> {
        if at < self.page.0 || at >= self.page.0 + self.page.1.len() {
            self.try_page(at, 1, &mut vec![])?;
        }
        let id = self.page.1.get(at - self.page.0).context("nothing there")?;
        let sql = "SELECT p.source, p.kind, e.ext, e.name, e.link, e.days & 0x1fff FROM c.entry e JOIN c.part p ON p.id = e.part WHERE e.id = ?";
        let mut one = self.db().prepare_cached(sql)?;
        Ok(one.query_row([id], |r| {
            let (source, kind, ext, name, link): (u32, u8, i64, String, String) =
                (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?);
            let from = self.state.sources.iter().find(|s| s.id == source).unwrap();
            let xtream = from.kind == SourceKind::Xtream;
            let server = brentv::address::server(&from.url).unwrap_or_default();
            Ok(Item {
                key: Key {
                    source,
                    key: if xtream {
                        format!("{kind}:{ext}")
                    } else {
                        format!("{link}\t{name}")
                    },
                },
                url: match xtream {
                    true if kind == SERIES => String::new(),
                    true => format!(
                        "{server}/{}/{}/{}/{ext}.{link}",
                        PATHS[kind as usize], from.username, from.password
                    ),
                    false => link,
                },
                name,
                kind,
                episode: None,
                days: r.get(5)?,
            })
        })?)
    }

    // --- What the person does ---

    fn mark(&self, key: &Key) -> Result<Option<Mark>> {
        let sql = "SELECT favorite, favorite_at, hidden, watched, unwatched, position, position_at, episode
            FROM main.mark WHERE source = ? AND key = ?";
        let mut found = self.db().prepare_cached(sql)?;
        let mark = found.query_row(params![key.source, key.key], |r| {
            let episode: Option<String> = r.get(7)?;
            Ok(Mark {
                key: key.clone(),
                favorite: r.get(0)?,
                favorite_at: r.get(1)?,
                hidden: r.get(2)?,
                watched: r.get(3)?,
                unwatched: r.get(4)?,
                position: r.get(5)?,
                position_at: r.get(6)?,
                episode: episode.and_then(|e| serde_json::from_str(&e).ok()),
                kind: None,
            })
        });
        Ok(mark.optional()?)
    }

    fn change(&self, key: &Key, change: impl FnOnce(&mut Mark)) -> Result<()> {
        let mut mark = self.mark(key)?.unwrap_or_else(|| Mark {
            key: key.clone(),
            ..Default::default()
        });
        change(&mut mark);
        self.user.write_mark(&mark)
    }

    /// Only locks the files that `work` writes to.
    fn within(&self, work: impl FnOnce(&Lite) -> Result<()>) -> Result<()> {
        self.db().prepare_cached("BEGIN")?.execute([])?;
        work(self)?;
        self.user.commit()
    }

    /// Notes that what is hidden changed, in both files.
    fn flagged(&self) -> Result<()> {
        let next = self.number("PRAGMA main.application_id")? + 1;
        self.db().execute_batch(&format!(
            "PRAGMA main.application_id = {next}; PRAGMA c.application_id = {next}"
        ))?;
        Ok(())
    }

    fn try_hide(&mut self, item: &Item, on: bool) -> Result<()> {
        self.within(|own| {
            own.change(&item.key, |m| m.hidden = on)?;
            let (kind, ext) = place(&item.key).context("no place")?;
            let part = own
                .parts
                .iter()
                .find(|p| p.source == item.key.source && p.kind == kind)
                .context("no part")?;
            let mut set = own.db().prepare_cached(
                "UPDATE c.entry SET hidden = (hidden & 2) | ? WHERE part = ? AND ext = ?",
            )?;
            set.execute(params![on, part.id, ext as i64])?;
            own.recount()?;
            own.flagged()
        })?;
        self.count()
    }

    fn recount(&self) -> Result<()> {
        let sql = "UPDATE c.part SET visible = (SELECT count(*) FROM c.entry INDEXED BY entry_part WHERE part = part.id AND hidden = 0)";
        self.db().prepare_cached(sql)?.execute([])?;
        Ok(())
    }

    fn try_hide_group(&mut self, name: &str, on: bool) -> Result<()> {
        for source in self.state.sources.iter().map(|s| s.id).collect::<Vec<_>>() {
            let key = Key {
                source,
                key: name.into(),
            };
            match self.state.groups.iter_mut().find(|m| m.key == key) {
                Some(mark) => mark.hidden = on,
                None => self.state.groups.push(Mark {
                    key,
                    hidden: on,
                    ..Default::default()
                }),
            }
        }
        self.user.begin()?;
        self.user.write_parts(&self.state)?;
        let run = |sql: &str, with: &[&dyn rusqlite::ToSql]| {
            self.user.db.prepare_cached(sql)?.execute(with)
        };
        run(
            "UPDATE c.category SET hidden = ? WHERE name = ?",
            &[&on, &name],
        )?;
        let own = "category IN (SELECT id FROM c.category WHERE name = ?)";
        run(
            &format!("UPDATE c.entry SET hidden = (hidden & 1) | ? WHERE {own}"),
            &[&(on as i64 * 2), &name],
        )?;
        self.recount()?;
        self.flagged()?;
        self.user.commit()?;
        self.count()
    }

    fn try_feeds(&mut self, item: &Item) -> Result<Vec<String>> {
        let Some(common) = alike::describe(&item.name).1.filter(|_| item.is_live()) else {
            return Ok(vec![]);
        };
        let (parts, _) = self.chosen([true, false, false]);
        let sql = "SELECT e.name, e.days >> 13, p.source, e.ext, p.id FROM c.entry e INDEXED BY entry_alike
            JOIN c.part p ON p.id = e.part WHERE e.alike = ? AND e.alike <> 0 AND e.hidden = 0";
        let mut found = self.db().prepare_cached(sql)?;
        let mut rows = found.query([alike::mark(&common)])?;
        let own = place(&item.key).map(|p| p.1 as i64);
        let mut all: Vec<(i64, bool, String)> = vec![];
        while let Some(r) = rows.next()? {
            let (name, quality, source, ext, part): (String, i64, u32, i64, i64) =
                (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?);
            let same = source == item.key.source;
            let known = parts.contains(&part) && !(same && Some(ext) == own);
            if known && alike::describe(&name).1.as_ref() == Some(&common) {
                all.push((quality, same, name));
            }
        }
        all.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then(b.1.cmp(&a.1))
                .then_with(|| a.2.cmp(&b.2))
        });
        Ok(all.into_iter().map(|r| r.2).collect())
    }
}

impl Names {
    fn name(&self, at: usize) -> &[u8] {
        let from = at.checked_sub(1).map_or(0, |b| self.ends[b] as usize + 1);
        &self.text[from..self.ends[at] as usize]
    }

    /// Sorts the names while they are as they are.
    fn sort(&self) {
        let mut all: Vec<(u64, u32)> = (0..self.ids.len())
            .map(|at| {
                let (name, mut first) = (self.name(at), [0; 8]);
                let n = name.len().min(8);
                first[..n].copy_from_slice(&name[..n]);
                (u64::from_be_bytes(first), at as u32)
            })
            .collect();
        let part = |at: u32| self.ids[at as usize] & 63;
        all.sort_unstable_by(|a, b| {
            let rest = || self.name(a.1 as usize).cmp(self.name(b.1 as usize));
            a.0.cmp(&b.0)
                .then_with(rest)
                .then(part(a.1).cmp(&part(b.1)))
                .then(a.1.cmp(&b.1))
        });
        let _ = self.sorted.set(all.into_iter().map(|a| a.1).collect());
    }

    fn search(&self, words: &[&str], sort: Sort, parts: u64) -> Vec<i64> {
        let mut finders: Vec<_> = words
            .iter()
            .map(|w| memmem::Finder::new(w.as_bytes()))
            .collect();
        let some = &self.text[..self.text.len().min(1 << 15)];
        finders.sort_by_cached_key(|f| f.find_iter(some).count());
        let fits = |at: usize| parts >> (self.ids[at] & 63) & 1 != 0;
        let mut found: Vec<u32> = vec![];
        match finders.split_first() {
            None if sort != Sort::Provider => {
                let sorted = self.sorted.get().map_or(&[][..], |s| s);
                found.extend(sorted.iter().filter(|at| fits(**at as usize)));
            }
            None => found.extend((0..self.ids.len() as u32).filter(|at| fits(*at as usize))),
            Some((finder, others)) => {
                let (mut from, mut at) = (0, 0);
                while let Some(hit) = finder.find(&self.text[from..]) {
                    let hit = from + hit;
                    at += match self.ends[at..]
                        .iter()
                        .take(8)
                        .position(|e| *e as usize >= hit)
                    {
                        Some(near) => near,
                        None => self.ends[at..].partition_point(|e| (*e as usize) < hit),
                    };
                    if fits(at) && others.iter().all(|f| f.find(self.name(at)).is_some()) {
                        found.push(at as u32);
                    }
                    from = self.ends[at] as usize + 1;
                    at += 1;
                }
                if sort != Sort::Provider {
                    // The places in the order of the names.
                    let sorted = self.sorted.get().map_or(&[][..], |s| s);
                    let mut wanted = vec![false; self.ids.len()];
                    found.iter().for_each(|at| wanted[*at as usize] = true);
                    found = sorted
                        .iter()
                        .copied()
                        .filter(|at| wanted[*at as usize])
                        .collect();
                }
            }
        }
        if sort == Sort::Down {
            found.reverse();
        }
        found.into_iter().map(|at| self.ids[at as usize]).collect()
    }
}

// --- Imports ---

fn settings(db: &Connection, name: &str, tune: Tune) -> Result<()> {
    db.execute_batch(&format!(
        "PRAGMA {name}.synchronous = NORMAL; PRAGMA {name}.mmap_size = {}; PRAGMA {name}.cache_size = -{};",
        tune.map, tune.cache
    ))?;
    Ok(())
}

fn hidden_groups(state: &State) -> Vec<Key> {
    state
        .groups
        .iter()
        .filter(|m| m.hidden)
        .map(|m| m.key.clone())
        .collect()
}

/// Sets the flags of what is hidden in the lists `name`, by the marks in
/// `user`.
fn apply_marks(db: &Connection, name: &str, user: &str, groups: &[Key]) -> Result<()> {
    let sql = format!(
        "UPDATE {name}.category SET hidden = 0 WHERE hidden;
        UPDATE {name}.entry SET hidden = 1 WHERE hidden = 0 AND (part, ext) IN
            (SELECT p.id, m.ext FROM {user}.mark m JOIN {name}.part p ON p.source = m.source AND p.kind = m.kind
            WHERE m.hidden AND m.episode IS NULL);
        UPDATE {name}.entry SET hidden = 0 WHERE hidden & 1 AND NOT EXISTS (SELECT 1 FROM {name}.part p JOIN {user}.mark m
            ON m.source = p.source AND m.kind = p.kind AND m.ext = entry.ext AND m.hidden AND m.episode IS NULL WHERE p.id = part);"
    );
    db.execute_batch(&sql)?;
    for key in groups {
        db.execute(
            &format!("UPDATE {name}.category SET hidden = 1 WHERE source = ? AND name = ?"),
            params![key.source, key.key],
        )?;
    }
    db.execute_batch(&format!(
        "UPDATE {name}.entry SET hidden = hidden & 1 WHERE hidden & 2 AND category IN (SELECT id FROM {name}.category WHERE NOT hidden);
        UPDATE {name}.entry SET hidden = hidden | 2 WHERE NOT hidden & 2 AND category IN (SELECT id FROM {name}.category WHERE hidden);
        UPDATE {name}.part SET visible = (SELECT count(*) FROM {name}.entry WHERE part = part.id AND hidden = 0);"
    ))?;
    let flags: i64 = db.query_row(&format!("PRAGMA {user}.application_id"), [], |r| r.get(0))?;
    db.execute_batch(&format!("PRAGMA {name}.application_id = {flags}"))?;
    Ok(())
}

/// What another thread needs for an import.
struct Worker {
    folder: PathBuf,
    tune: Tune,
    groups: Vec<Key>,
}

impl Worker {
    /// The lists, with the person's file as `u`, which is only read here and
    /// so never locked.
    fn open(&self, lists: &Path) -> Result<Connection> {
        let db = Connection::open(lists)?;
        let user = format!("file:{}?mode=ro", self.folder.join("user.sqlite").display());
        db.execute("ATTACH ? AS u", [user])?;
        settings(&db, "main", self.tune)?;
        // What is written goes to the file once, at the end.
        db.execute_batch("PRAGMA main.cache_size = -32768; PRAGMA temp_store = MEMORY; PRAGMA wal_autocheckpoint = 0;")?;
        Ok(db)
    }

    /// Writes a new file and puts it in its place.
    fn fill(&self, lists: &[List]) -> Result<()> {
        let new = self.folder.join("catalog.new");
        let _ = std::fs::remove_file(&new);
        let db = Connection::open(&new)?;
        db.execute_batch(&format!(
            "PRAGMA page_size = {}; PRAGMA journal_mode = OFF; PRAGMA synchronous = OFF; PRAGMA locking_mode = EXCLUSIVE;
            PRAGMA cache_size = -65536; PRAGMA temp_store = MEMORY; BEGIN; {SCHEMA}",
            self.tune.page
        ))?;
        let mut categories = Categories::default();
        for (id, list) in lists.iter().enumerate() {
            db.execute(
                "INSERT INTO part(id, source, kind) VALUES(?, ?, ?)",
                params![id as i64, list.source, list.kind],
            )?;
            for name in &list.groups {
                categories.add(&db, "main", list.source, list.kind, name)?;
            }
        }
        {
            let mut put = db.prepare(&put("main"))?;
            // In the order of the table, so that every page is filled once.
            let mut next = vec![0; lists.len()];
            loop {
                let ahead = (0..lists.len()).filter(|l| next[*l] < lists[*l].rows.len());
                let Some(l) = ahead.min_by_key(|l| lists[*l].places[next[*l]]) else {
                    break;
                };
                let (list, row) = (&lists[l], next[l]);
                next[l] += 1;
                let id = ((list.places[row] as i64 + 1) * GAP) << 6 | l as i64;
                insert(
                    &mut put,
                    id,
                    l as i64,
                    list,
                    &list.rows[row],
                    &categories,
                    0,
                )?;
            }
        }
        db.execute_batch(INDEXES)?;
        if self.tune.names {
            db.execute_batch(NAMES)?;
        }
        if self.tune.search == Search::Triples {
            db.execute_batch(TRIPLES)?;
        }
        db.execute_batch("COMMIT; PRAGMA locking_mode = NORMAL; PRAGMA journal_mode = DELETE;")?;
        drop(db);
        let db = self.open(&new)?;
        db.execute_batch("PRAGMA main.journal_mode = MEMORY; BEGIN IMMEDIATE")?;
        apply_marks(&db, "main", "u", &self.groups)?;
        db.execute_batch("COMMIT; PRAGMA main.journal_mode = WAL;")?;
        drop(db);
        std::fs::File::open(&new)?.sync_data()?;
        std::fs::rename(&new, catalog(&self.folder))?;
        Ok(())
    }

    /// Writes what differs from the list there is.
    fn update(&self, db: &Connection, list: &List) -> Result<()> {
        let sql = "SELECT id FROM part WHERE source = ? AND kind = ?";
        let part: i64 = db.query_row(sql, params![list.source, list.kind], |r| r.get(0))?;
        db.execute_batch("BEGIN IMMEDIATE")?;
        let mut categories = Categories::load(db)?;
        for name in &list.groups {
            categories.add(db, "main", list.source, list.kind, name)?;
        }
        // What there is, and whether it is what the list says.
        let mut known: HashMap<i64, u32> = HashMap::with_capacity(list.rows.len());
        for (at, e) in list.rows.iter().enumerate() {
            known.insert(e.ext as i64, at as u32);
        }
        let mut old: Vec<(i64, bool, i64)> = vec![];
        let mut places: Vec<Option<u32>> = vec![None; list.rows.len()];
        {
            let sql = "SELECT id, ext, name, category, alike, days, link, guide, headers, hidden FROM entry NOT INDEXED WHERE part = ? ORDER BY id";
            let mut found = db.prepare(sql)?;
            let mut rows = found.query([part])?;
            while let Some(r) = rows.next()? {
                let mut same = false;
                if let Some(at) = known.get(&r.get(1)?) {
                    places[*at as usize] = Some(old.len() as u32);
                    let e = &list.rows[*at as usize];
                    let text = |i: usize| {
                        Ok::<_, rusqlite::Error>(r.get_ref(i)?.as_bytes_or_null()?.unwrap_or(b""))
                    };
                    same = text(2)? == e.name.as_bytes()
                        && r.get::<_, Option<i64>>(3)? == categories.id(list, e)
                        && r.get::<_, u32>(4)? == e.alike
                        && r.get::<_, u16>(5)? == days(e)
                        && text(6)? == e.link.as_bytes()
                        && text(7)? == e.guide.as_bytes()
                        && text(8)? == e.headers.as_bytes();
                }
                old.push((r.get(0)?, same, r.get::<_, i64>(9)? & 1));
            }
        }
        let stay = longest(&places);
        // New places between those that stay.
        let mut ids = vec![0i64; list.rows.len()];
        let (mut from, mut before, mut fits) = (0, 0i64, true);
        while from < ids.len() {
            let to = (from..ids.len()).find(|i| stay[*i]).unwrap_or(ids.len());
            let count = (to - from) as i64;
            let kept = places.get(to).copied().flatten().map(|p| old[p as usize].0);
            let after = kept.map_or(before + (count + 1) * GAP, |id| id >> 6);
            let step = (after - before) / (count + 1);
            fits &= step > 0;
            for i in 0..to - from {
                ids[from + i] = (before + (i as i64 + 1) * step) << 6 | part;
            }
            if let Some(kept) = kept {
                ids[to] = kept;
            }
            (before, from) = (after, to + 1);
        }
        if !fits {
            // No room left: everything gets a new place.
            ids.iter_mut()
                .enumerate()
                .for_each(|(i, id)| *id = ((i as i64 + 1) * GAP) << 6 | part);
        }
        let stays = |at: usize| fits && stay[at] && places[at].is_some_and(|p| old[p as usize].1);
        {
            let mut gone = db.prepare("DELETE FROM entry WHERE id = ?")?;
            let triples = self.tune.search == Search::Triples;
            let forget = "INSERT INTO entry_text(entry_text, rowid, name) SELECT 'delete', id, name FROM entry WHERE id = ?";
            let learn = "INSERT INTO entry_text(rowid, name) VALUES(?, ?)";
            let mut forget = triples.then(|| db.prepare(forget)).transpose()?;
            let mut learn = triples.then(|| db.prepare(learn)).transpose()?;
            let mut keep = vec![false; old.len()];
            for (_, place) in places.iter().enumerate().filter(|p| stays(p.0)) {
                keep[place.unwrap_or(0) as usize] = true;
            }
            for (o, _) in old.iter().zip(&keep).filter(|o| !o.1) {
                if let Some(forget) = &mut forget {
                    forget.execute([o.0])?;
                }
                gone.execute([o.0])?;
            }
            let mut put = db.prepare(&put("main"))?;
            for (at, id) in ids.iter().enumerate().filter(|i| !stays(i.0)) {
                let hidden = places[at].map_or(0, |p| old[p as usize].2);
                insert(
                    &mut put,
                    *id,
                    part,
                    list,
                    &list.rows[at],
                    &categories,
                    hidden,
                )?;
                if let Some(learn) = &mut learn {
                    learn.execute(params![id, list.rows[at].name])?;
                }
            }
        }
        db.execute("DELETE FROM category WHERE NOT EXISTS (SELECT 1 FROM entry INDEXED BY entry_category WHERE category = category.id)", [])?;
        apply_marks(db, "main", "u", &self.groups)?;
        db.execute_batch("COMMIT")?;
        Ok(())
    }

    fn run(&self, lists: &[List]) -> Result<()> {
        let path = catalog(&self.folder);
        if !path.exists() {
            return self.fill(lists);
        }
        let db = self.open(&path)?;
        for list in lists {
            self.update(&db, list)?;
        }
        db.query_row("PRAGMA main.wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
        Ok(())
    }
}

/// Which of the places make the longest row in order.
fn longest(places: &[Option<u32>]) -> Vec<bool> {
    let mut ends: Vec<(u32, usize)> = vec![];
    let mut before: Vec<usize> = vec![usize::MAX; places.len()];
    for (at, place) in places.iter().enumerate() {
        let Some(place) = place else { continue };
        let i = ends.partition_point(|e| e.0 < *place);
        before[at] = i.checked_sub(1).map_or(usize::MAX, |i| ends[i].1);
        match ends.get_mut(i) {
            Some(end) => *end = (*place, at),
            None => ends.push((*place, at)),
        }
    }
    let mut stay = vec![false; places.len()];
    let mut at = ends.last().map_or(usize::MAX, |e| e.1);
    while at != usize::MAX {
        stay[at] = true;
        at = before[at];
    }
    stay
}

fn put(name: &str) -> String {
    format!("INSERT INTO {name}.entry VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)")
}

fn days(e: &Entry) -> u16 {
    e.days | (e.quality as u16) << 13
}

fn insert(
    put: &mut rusqlite::Statement,
    id: i64,
    part: i64,
    list: &List,
    e: &Entry,
    groups: &Categories,
    hidden: i64,
) -> Result<()> {
    let some = |text: &String| (!text.is_empty()).then(|| text.clone());
    put.execute(params![
        id,
        part,
        e.ext as i64,
        e.name,
        groups.id(list, e),
        hidden,
        e.alike,
        days(e),
        e.link,
        some(&e.guide),
        some(&e.headers)
    ])?;
    Ok(())
}

#[derive(Default)]
struct Categories(HashMap<u32, HashMap<String, (i64, u8)>>);

impl Categories {
    fn load(db: &Connection) -> Result<Categories> {
        let mut all = db.prepare("SELECT source, name, id, kinds FROM category")?;
        let mut rows = all.query([])?;
        let mut categories = Categories::default();
        while let Some(r) = rows.next()? {
            categories
                .0
                .entry(r.get(0)?)
                .or_default()
                .insert(r.get(1)?, (r.get(2)?, r.get(3)?));
        }
        Ok(categories)
    }

    fn id(&self, list: &List, e: &Entry) -> Option<i64> {
        Some(self.0.get(&list.source)?.get(list.group(e)?)?.0)
    }

    fn add(
        &mut self,
        db: &Connection,
        schema: &str,
        source: u32,
        kind: u8,
        name: &str,
    ) -> Result<()> {
        let own = self.0.entry(source).or_default();
        match own.get_mut(name) {
            Some((_, kinds)) if *kinds >> kind & 1 != 0 => {}
            Some((id, kinds)) => {
                *kinds |= 1 << kind;
                db.execute(
                    &format!("UPDATE {schema}.category SET kinds = ? WHERE id = ?"),
                    params![*kinds, *id],
                )?;
            }
            None => {
                let sql =
                    format!("INSERT INTO {schema}.category(source, name, kinds) VALUES(?, ?, ?)");
                db.execute(&sql, params![source, name, 1 << kind])?;
                own.insert(name.into(), (db.last_insert_rowid(), 1 << kind));
            }
        }
        Ok(())
    }
}

impl Library for Lite {
    fn list(&mut self, ask: &Ask) -> usize {
        self.try_list(ask).unwrap()
    }

    fn page(&mut self, from: usize, count: usize, out: &mut Vec<Tile>) {
        self.try_page(from, count, out).unwrap();
    }

    fn item(&mut self, at: usize) -> Item {
        self.try_item(at).unwrap()
    }

    fn feeds(&mut self, item: &Item) -> Vec<String> {
        self.try_feeds(item).unwrap()
    }

    fn favorite(&mut self, item: &Item, on: bool) {
        self.within(|own| {
            let last = "SELECT coalesce(max(favorite), 0) FROM main.mark INDEXED BY mark_favorite WHERE favorite > 0";
            let last: i64 = own.db().prepare_cached(last)?.query_row([], |r| r.get(0))?;
            own.change(&item.key, |m| {
                m.favorite = if !on { 0 } else if m.favorite > 0 { m.favorite } else { last + 1 };
                m.favorite_at = Some(brentv::util::millis());
            })
        })
        .unwrap();
    }

    fn watched(&mut self, item: &Item) {
        self.within(|own| {
            own.change(&item.key, |m| m.watched = Some(brentv::util::now()))?;
            // Only what the library has now counts.
            let sql = "SELECT m.source, m.key FROM main.mark m INDEXED BY mark_watched
                CROSS JOIN c.part p ON p.source = m.source AND p.kind = m.kind
                CROSS JOIN c.entry e INDEXED BY entry_ext ON e.part = p.id AND e.ext = m.ext
                WHERE m.watched IS NOT NULL ORDER BY m.watched DESC LIMIT -1 OFFSET ?";
            let mut old = own.db().prepare_cached(sql)?;
            let old = old.query_map([HISTORY as i64], |r| {
                Ok(Key {
                    source: r.get(0)?,
                    key: r.get(1)?,
                })
            })?;
            for key in old.collect::<rusqlite::Result<Vec<_>>>()? {
                own.change(&key, |m| m.watched = None)?;
            }
            Ok(())
        })
        .unwrap();
    }

    fn set_position(&mut self, item: &Item, seconds: i64) {
        self.within(|own| {
            own.change(&item.key, |m| {
                (m.position, m.position_at) = (Some(seconds), Some(brentv::util::millis()))
            })
        })
        .unwrap();
    }

    fn position(&mut self, key: &Key) -> Option<i64> {
        self.mark(key).unwrap()?.position
    }

    fn hide(&mut self, item: &Item, on: bool) {
        self.try_hide(item, on).unwrap();
    }

    fn hide_group(&mut self, name: &str, on: bool) {
        self.try_hide_group(name, on).unwrap();
    }

    fn work(&self) -> Work {
        let worker = Worker {
            folder: self.folder.clone(),
            tune: self.tune,
            groups: hidden_groups(&self.state),
        };
        Box::new(move |lists| {
            worker.run(lists).unwrap();
            Done(vec![])
        })
    }

    fn apply(&mut self, _: Done) {
        if self.parts.is_empty() {
            self.attach().unwrap();
        }
        self.count().unwrap();
        self.shown = Shown::Rows(vec![]);
    }

    fn begin(&mut self, data: &Data) {
        self.user.begin().unwrap();
        self.user.write_parts(&data.state).unwrap();
        data.state
            .marks
            .iter()
            .for_each(|m| self.user.write_mark(m).unwrap());
        self.user.commit().unwrap();
        self.read_parts().unwrap();
        self.tidy();
    }

    fn settle(&mut self) -> bool {
        true
    }

    fn tidy(&mut self) {
        self.db()
            .query_row("PRAGMA main.wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
            .unwrap();
    }

    fn marks(&mut self) -> Vec<String> {
        let all = "SELECT json_array(json(json_quote(key)), source, favorite, favorite_at, hidden, watched,
            unwatched, position, position_at, episode) FROM main.mark";
        let mut all = self.db().prepare(all).unwrap();
        let rows = all.query_map([], |r| r.get(0)).unwrap();
        rows.map(|r| r.unwrap()).collect()
    }

    fn faults(&mut self) -> Vec<String> {
        let mut all = vec![];
        for db in ["main", "c"] {
            let mut check = self
                .db()
                .prepare(&format!("PRAGMA {db}.integrity_check"))
                .unwrap();
            let found = check.query_map([], |r| r.get::<_, String>(0)).unwrap();
            all.extend(
                found
                    .map(|f| f.unwrap_or_else(|e| e.to_string()))
                    .filter(|f| f != "ok"),
            );
        }
        all
    }
}
