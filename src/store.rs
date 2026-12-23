//! The library: the providers' lists, what the person did with their entries,
//! and the questions the interface asks about both. It belongs to the
//! interface's thread; other threads get copies of what they need.

use std::collections::HashMap;
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::catalog::{self, FAVORITE, HIDDEN, Part};
use crate::jobs;
use crate::kind::{LIVE, MOVIE, PATHS, SERIES};
use crate::refresh::Refresh;
use crate::state::*;
use crate::sync::Target;
use crate::util::{hash, millis, now};
use crate::{address, alike, old};

/// Entries the history keeps.
pub const HISTORY: usize = 36;
const DAY: i64 = 86_400;

/// Something in a list.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Id {
    /// A row of the catalog.
    Row(u32),
    /// A category.
    Group(u32),
    /// A season of the open series, by its place there.
    Season(u32),
    /// An episode of the open series.
    Shown(u32),
    /// An episode a mark tells of.
    Marked(u32),
}

pub struct Group {
    pub source: u32,
    pub name: Box<str>,
    /// Nothing for several kinds.
    pub kind: Option<u8>,
    pub hidden: bool,
    pub favorite: i64,
    /// Whether the provider has it now.
    listed: bool,
}

/// A channel, movie, series or episode, apart from the store.
#[derive(Clone, Default)]
pub struct Item {
    pub key: Key,
    pub name: String,
    /// Episodes count as movies here, see `episode`.
    pub kind: u8,
    /// Nothing for a series that has to be opened.
    pub url: String,
    pub episode: Option<Episode>,
    pub days: u16,
}

impl Item {
    pub fn is_live(&self) -> bool {
        self.kind == LIVE
    }
}

/// A series with its episodes.
#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct Show {
    pub source: u32,
    pub series: i64,
    pub name: String,
    /// When the provider listed them.
    pub fetched: i64,
    pub episodes: Vec<Episode>,
}

impl Show {
    pub fn seasons(&self) -> Vec<i64> {
        let mut all: Vec<i64> = self.episodes.iter().map(|e| e.season).collect();
        all.sort_unstable();
        all.dedup();
        all
    }
}

pub fn season_name(season: i64) -> String {
    match season {
        NO_SEASON => "Uncategorized".into(),
        n => format!("Season {n}"),
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum View {
    All,
    Categories,
    Favorites,
    FavoriteCategories,
    History,
}

#[derive(Clone, PartialEq)]
pub struct Query {
    pub view: View,
    pub kinds: [bool; 3],
    pub group: Option<u32>,
    pub text: String,
    /// All words in any order, not the text as it is.
    pub words: bool,
    pub sort: Sort,
    /// Only what is hidden, not only what isn't.
    pub hidden: bool,
}

pub struct Store {
    pub folder: PathBuf,
    pub state: State,
    parts: Vec<Part>,
    pub groups: Vec<Group>,
    /// The rows of the marks.
    rows: Vec<Option<u32>>,
    mark_of: HashMap<u32, u32>,
    /// Changes whenever rows do.
    pub generation: u32,
    /// Changes whenever a list could look different.
    pub version: u32,
    changed: bool,
    /// Why nothing may be saved: the file was there but could not be read.
    pub broken: Option<String>,
    /// The person changed something that other devices should know.
    pub shared: bool,
}

impl Store {
    pub fn open(folder: &Path) -> Store {
        let mut state = State::default();
        let (mut broken, mut taken_over) = (None, false);
        let path = folder.join("state.json");
        match std::fs::read(&path) {
            Ok(bytes) => match serde_json::from_slice(&bytes) {
                Ok(read) => {
                    state = read;
                    old::forget(folder);
                }
                Err(e) => broken = Some(format!("{} cannot be read: {e}", path.display())),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let path = folder.join(old::FILE);
                match path.exists().then(|| old::read(folder)) {
                    Some(Ok(read)) => (state, taken_over) = (read, true),
                    Some(Err(e)) => {
                        broken = Some(format!("{} cannot be read: {e:#}", path.display()))
                    }
                    None => {}
                }
            }
            Err(e) => broken = Some(format!("{} cannot be read: {e}", path.display())),
        }
        state.settings.arrange();
        state.marks.retain(Mark::is_used);
        state.groups.retain(Mark::is_used);
        let mut store = Store {
            folder: folder.into(),
            state,
            parts: vec![],
            groups: vec![],
            rows: vec![],
            mark_of: HashMap::new(),
            generation: 0,
            version: 0,
            changed: false,
            broken,
            shared: false,
        };
        store.load();
        if taken_over {
            store.adopt_jobs();
            store.changed = true;
        }
        store
    }

    /// Recordings and downloads of an earlier version know their streams by
    /// other means.
    fn adopt_jobs(&mut self) {
        let identity = |key: &Key| self.find(key).map_or(0, |item| self.identity(&item));
        let recordings: Vec<u64> = self
            .state
            .recordings
            .iter()
            .map(|r| identity(&r.key))
            .collect();
        let downloads: Vec<u64> = self
            .state
            .downloads
            .iter()
            .map(|d| d.key.as_ref().map_or(0, identity))
            .collect();
        for (job, identity) in self.state.recordings.iter_mut().zip(recordings) {
            job.identity = identity;
        }
        for (job, identity) in self.state.downloads.iter_mut().zip(downloads) {
            job.identity = identity;
        }
    }

    /// Opens the files of all sources anew.
    pub fn load(&mut self) {
        self.parts.clear();
        for source in &self.state.sources {
            for kind in 0..3 {
                let path = Part::path(&self.folder, source.id, kind);
                if source.imports[kind as usize]
                    && let Ok(part) = Part::open(&path, source.id, kind)
                {
                    self.parts.push(part);
                }
            }
        }
        self.index();
    }

    /// Finds the rows of the marks and puts the categories together.
    fn index(&mut self) {
        self.generation += 1;
        self.version += 1;
        self.groups.clear();
        self.mark_of.clear();
        self.rows = vec![None; self.state.marks.len()];
        let mut names: HashMap<(u32, Box<str>), u32> = HashMap::new();
        let mut base = 0;
        for part in &mut self.parts {
            part.base = base;
            base += part.count as u32;
            part.flags.fill(0);
            let mut numbers = vec![];
            for name in part.group_names() {
                let number = *names.entry((part.source, name.into())).or_insert_with(|| {
                    self.groups.push(Group {
                        source: part.source,
                        name: name.into(),
                        kind: Some(part.kind),
                        hidden: false,
                        favorite: 0,
                        listed: true,
                    });
                    self.groups.len() as u32 - 1
                });
                let group = &mut self.groups[number as usize];
                if group.kind != Some(part.kind) {
                    group.kind = None;
                }
                numbers.push(number);
            }
            part.groups = numbers;
        }
        for mark in &self.state.groups {
            let id = (mark.key.source, mark.key.key.as_str().into());
            let known = names.get(&id).map(|n| *n as usize);
            // A favorite category stays when the provider drops it for now.
            let number = known.unwrap_or_else(|| {
                self.groups.push(Group {
                    source: id.0,
                    name: id.1,
                    kind: mark.kind,
                    hidden: false,
                    favorite: 0,
                    listed: false,
                });
                self.groups.len() - 1
            });
            self.groups[number].hidden = mark.hidden;
            self.groups[number].favorite = mark.favorite;
        }
        for part in &mut self.parts {
            // The numbers looked for, and the marks they belong to.
            let mut wanted: Vec<(u64, u32)> = vec![];
            for (i, mark) in self.state.marks.iter().enumerate() {
                if mark.key.source == part.source
                    && let Some(id) = row_id(mark, part.kind)
                {
                    wanted.push((id, i as u32));
                }
            }
            if wanted.is_empty() {
                continue;
            }
            wanted.sort_unstable();
            let mut few = [0u64; 64];
            for (id, _) in &wanted {
                few[(id >> 6) as usize & 63] |= 1 << (id & 63);
            }
            let mut found = vec![];
            for (row, id) in part.ids().iter().enumerate() {
                if few[(id >> 6) as usize & 63] >> (id & 63) & 1 == 0 {
                    continue;
                }
                let first = wanted.partition_point(|w| w.0 < *id);
                for (_, mark) in wanted[first..].iter().take_while(|w| w.0 == *id) {
                    found.push((row, *mark));
                }
            }
            for (row, i) in found {
                let mark = &self.state.marks[i as usize];
                self.rows[i as usize] = Some(part.base + row as u32);
                if mark.episode.is_none() {
                    self.mark_of.insert(part.base + row as u32, i);
                    part.flags[row] = flags(mark);
                }
            }
        }
    }

    /// Has the state written soon.
    pub fn touch(&mut self) {
        self.changed = true;
        self.version += 1;
    }

    /// Hands the state to the thread that writes, if it changed.
    pub fn save(&mut self) {
        if !std::mem::take(&mut self.changed) || self.broken.is_some() {
            return;
        }
        let Ok(text) = serde_json::to_vec(&self.state) else {
            return;
        };
        let path = self.folder.join("state.json");
        jobs::run(jobs::Kind::Write, move || {
            if let Err(e) = replace(&path, &text) {
                let text = format!("Could not save: {e}. Check the free disk space.");
                jobs::reply(move |app: &mut crate::app::App| app.trouble(text));
            }
        });
    }

    pub fn source(&self, id: u32) -> Option<&Source> {
        self.state.sources.iter().find(|s| s.id == id)
    }

    pub fn source_mut(&mut self, id: u32) -> Option<&mut Source> {
        self.changed = true;
        self.version += 1;
        self.state.sources.iter_mut().find(|s| s.id == id)
    }

    fn at(&self, row: u32) -> (&Part, usize) {
        let after = self.parts.partition_point(|p| p.base <= row);
        let part = &self.parts[after - 1];
        (part, (row - part.base) as usize)
    }

    /// Whether the parts of `source` show entries of `kind`.
    fn is_on(&self, source: u32, kind: u8) -> bool {
        self.source(source)
            .is_some_and(|s| s.enabled && s.imports[kind as usize])
    }

    pub fn has(&self, source: u32, kind: u8) -> bool {
        self.parts
            .iter()
            .any(|p| p.source == source && p.kind == kind && p.count > 0)
    }

    fn is_hidden(&self, part: &Part, row: usize) -> bool {
        part.flags[row] & HIDDEN != 0
            || self
                .groups
                .get(part.whole_group(row) as usize)
                .is_some_and(|g| g.hidden)
    }

    pub fn list(&self, q: &Query) -> Vec<Id> {
        let text = q.text.to_ascii_lowercase();
        let words: Vec<&[u8]> = match q.words {
            true => text
                .split(' ')
                .filter(|w| !w.is_empty())
                .map(str::as_bytes)
                .collect(),
            false => Some(text.as_bytes())
                .filter(|t| !t.is_empty())
                .into_iter()
                .collect(),
        };
        match q.view {
            View::Categories | View::FavoriteCategories if q.group.is_none() => {
                self.list_groups(q, &words)
            }
            View::Favorites | View::History => self.list_marks(q, &words),
            _ => self.list_rows(q, &words),
        }
    }

    fn list_rows(&self, q: &Query, words: &[&[u8]]) -> Vec<Id> {
        let any_hidden = self.groups.iter().any(|g| g.hidden);
        let mut lists: Vec<(&Part, Vec<u32>)> = vec![];
        for part in &self.parts {
            if !q.kinds[part.kind as usize] || !self.is_on(part.source, part.kind) {
                continue;
            }
            let group = match q.group {
                None => None,
                Some(g) => match part.groups.iter().position(|own| *own == g) {
                    Some(own) => Some(own as u32),
                    None => continue,
                },
            };
            let plain = !any_hidden && !part.flags.iter().any(|f| f & HIDDEN != 0);
            if q.hidden && plain {
                continue;
            }
            let fits = |row: usize| {
                group.is_none_or(|g| part.group(row) == g)
                    && (plain || self.is_hidden(part, row) == q.hidden)
            };
            let mut rows: Vec<u32> = Vec::new();
            if words.is_empty() && q.sort != Sort::Provider {
                rows.extend(part.by_name().iter().filter(|r| fits(**r as usize)));
            } else if words.is_empty() && plain && group.is_none() {
                rows.extend(0..part.count as u32);
            } else {
                part.search(words, |row| {
                    if fits(row) {
                        rows.push(row as u32);
                    }
                });
                if q.sort != Sort::Provider {
                    rows.sort_by(|a, b| part.name(*a as usize).cmp(part.name(*b as usize)));
                }
            }
            if !rows.is_empty() {
                lists.push((part, rows));
            }
        }
        let mut all = match lists.len() {
            0 => vec![],
            1 => lists[0]
                .1
                .iter()
                .map(|r| Id::Row(lists[0].0.base + r))
                .collect(),
            _ if q.sort == Sort::Provider => merge(&lists, |p, r| p.place(r as usize)),
            _ => merge(&lists, |p, r| p.name(r as usize)),
        };
        if q.sort == Sort::Down {
            all.reverse();
        }
        all
    }

    fn list_groups(&self, q: &Query, words: &[&[u8]]) -> Vec<Id> {
        let mut all: Vec<u32> = vec![];
        for (i, g) in self.groups.iter().enumerate() {
            let Some(source) = self.source(g.source).filter(|s| s.enabled) else {
                continue;
            };
            let fits = |k: u8| q.kinds[k as usize] && source.imports[k as usize];
            if g.hidden == q.hidden
                && g.kind.map_or(source.imports != [false; 3], fits)
                && (g.listed || g.favorite > 0 || g.hidden)
                && (q.view == View::Categories || g.favorite > 0)
                && has_words(&g.name, words)
            {
                all.push(i as u32);
            }
        }
        let group = |i: &u32| &self.groups[*i as usize];
        // Favorites first, in any order.
        all.sort_by(|a, b| {
            let (x, y) = (group(a), group(b));
            (x.favorite == 0)
                .cmp(&(y.favorite == 0))
                .then_with(|| match q.sort {
                    Sort::Provider => (x.favorite, *a).cmp(&(y.favorite, *b)),
                    Sort::Up => x.name.cmp(&y.name),
                    Sort::Down => y.name.cmp(&x.name),
                })
        });
        all.into_iter().map(Id::Group).collect()
    }

    fn list_marks(&self, q: &Query, words: &[&[u8]]) -> Vec<Id> {
        let mut all: Vec<(u32, u32, &Mark)> = vec![];
        for (i, mark) in self.state.marks.iter().enumerate() {
            let wanted = match q.view {
                View::History => mark.watched.is_some(),
                _ => mark.favorite > 0,
            };
            // An episode goes with its series.
            let Some(row) = self.rows[i].filter(|_| wanted) else {
                continue;
            };
            let (part, r) = self.at(row);
            let name = mark.episode.as_ref().map_or(part.name(r), |e| &e.name);
            if q.kinds[part.kind as usize]
                && self.is_on(part.source, part.kind)
                && self.is_hidden(part, r) == q.hidden
                && q.group.is_none_or(|g| part.whole_group(r) == g)
                && has_words(name, words)
            {
                all.push((i as u32, part.place(r), mark));
            }
        }
        let name = |m: &(u32, u32, &Mark)| match &m.2.episode {
            Some(e) => e.name.clone(),
            None => self.rows[m.0 as usize].map_or(String::new(), |r| self.row_name(r).into()),
        };
        match (q.view, q.sort) {
            (View::History, _) => all.sort_by_key(|m| std::cmp::Reverse(m.2.watched)),
            (_, Sort::Provider) => all.sort_by_key(|m| (m.2.favorite, m.1)),
            (_, Sort::Up) => all.sort_by_cached_key(name),
            (_, Sort::Down) => all.sort_by_cached_key(|m| std::cmp::Reverse(name(m))),
        }
        let id = |m: (u32, u32, &Mark)| match (m.2.episode.is_some(), self.rows[m.0 as usize]) {
            (false, Some(row)) => Id::Row(row),
            _ => Id::Marked(m.0),
        };
        all.into_iter().map(id).collect()
    }

    fn row_name(&self, row: u32) -> &str {
        let (part, row) = self.at(row);
        part.name(row)
    }

    /// The name of anything but what is in an open series.
    pub fn name(&self, id: Id) -> &str {
        match id {
            Id::Row(row) => self.row_name(row),
            Id::Group(g) => &self.groups[g as usize].name,
            Id::Marked(m) => {
                let mark = self.state.marks.get(m as usize);
                mark.and_then(|m| m.episode.as_ref())
                    .map_or("", |e| &e.name)
            }
            Id::Season(_) | Id::Shown(_) => "",
        }
    }

    /// Live, movie or series; episodes are movies.
    pub fn kind(&self, id: Id) -> Option<u8> {
        match id {
            Id::Row(row) => Some(self.at(row).0.kind),
            Id::Marked(_) | Id::Shown(_) => Some(MOVIE),
            Id::Group(_) | Id::Season(_) => None,
        }
    }

    /// Whether it opens a list of episodes instead of playing.
    pub fn is_series(&self, id: Id) -> bool {
        matches!(id, Id::Row(row) if self.at(row).0.kind == SERIES
            && self.source(self.at(row).0.source).is_some_and(|s| s.kind == SourceKind::Xtream))
    }

    pub fn is_favorite(&self, id: Id) -> bool {
        match id {
            Id::Row(row) => {
                let (part, row) = self.at(row);
                part.flags[row] & FAVORITE != 0
            }
            Id::Group(g) => self.groups[g as usize].favorite > 0,
            Id::Marked(m) => self
                .state
                .marks
                .get(m as usize)
                .is_some_and(|m| m.favorite > 0),
            Id::Season(_) | Id::Shown(_) => false,
        }
    }

    fn row_key(&self, part: &Part, row: usize) -> Key {
        let xtream = self
            .source(part.source)
            .is_some_and(|s| s.kind == SourceKind::Xtream);
        Key {
            source: part.source,
            key: match xtream {
                true => format!("{}:{}", part.kind, part.ids()[row] as i64),
                false => format!("{}\t{}", part.link(row), part.name(row)),
            },
        }
    }

    pub fn item(&self, id: Id) -> Option<Item> {
        match id {
            Id::Row(row) => {
                let (part, r) = self.at(row);
                let source = self.source(part.source)?;
                let url = match source.kind {
                    SourceKind::Xtream if part.kind == SERIES => String::new(),
                    SourceKind::Xtream => {
                        let id = part.ids()[r] as i64;
                        stream_address(source, PATHS[part.kind as usize], id, part.link(r))
                    }
                    _ => part.link(r).into(),
                };
                Some(Item {
                    key: self.row_key(part, r),
                    name: part.name(r).into(),
                    kind: part.kind,
                    url,
                    episode: None,
                    days: part.days(r),
                })
            }
            Id::Marked(m) => {
                let mark = self.state.marks.get(m as usize)?;
                self.episode_item(mark.key.source, mark.episode.as_ref()?)
            }
            Id::Group(_) | Id::Season(_) | Id::Shown(_) => None,
        }
    }

    pub fn episode_item(&self, source: u32, e: &Episode) -> Option<Item> {
        let from = self.source(source)?;
        Some(Item {
            key: Key {
                source,
                key: episode_key(e),
            },
            name: e.name.clone(),
            kind: MOVIE,
            url: stream_address(from, PATHS[2], e.id, &e.file),
            episode: Some(e.clone()),
            days: 0,
        })
    }

    /// The entry `key` names, if the library still has it and it is not
    /// hidden or turned off.
    pub fn find(&self, key: &Key) -> Option<Item> {
        let id = self.find_row(key)?;
        let Id::Row(row) = id else { return None };
        let (part, r) = self.at(row);
        if !self.is_on(part.source, part.kind) || self.is_hidden(part, r) {
            return None;
        }
        match self.mark(key).and_then(|m| m.episode.clone()) {
            Some(e) => self.episode_item(key.source, &e),
            // Without a mark: from the list of the series.
            None if key.key.starts_with("episode:") => {
                let show = self.show(key.source, part.ids()[r] as i64)?;
                let e = show.episodes.iter().find(|e| episode_key(e) == key.key)?;
                self.episode_item(key.source, e)
            }
            None => self.item(id),
        }
    }

    /// The row of `key`, or for an episode the one of its series.
    pub fn find_row(&self, key: &Key) -> Option<Id> {
        let mark = Mark {
            key: key.clone(),
            ..Default::default()
        };
        self.parts
            .iter()
            .filter(|p| p.source == key.source)
            .find_map(|part| {
                let id = row_id(&mark, part.kind)?;
                let row = part.ids().iter().position(|own| *own == id)?;
                Some(Id::Row(part.base + row as u32))
            })
    }

    pub fn mark(&self, key: &Key) -> Option<&Mark> {
        self.state.marks.iter().find(|m| m.key == *key)
    }

    fn mark_index(&mut self, item: &Item) -> usize {
        if let Some(i) = self.state.marks.iter().position(|m| m.key == item.key) {
            if item.episode.is_some() && self.state.marks[i].episode != item.episode {
                self.state.marks[i].episode = item.episode.clone();
            }
            return i;
        }
        let row = self.find_row(&item.key);
        self.state.marks.push(Mark {
            key: item.key.clone(),
            episode: item.episode.clone(),
            ..Default::default()
        });
        let i = self.state.marks.len() - 1;
        self.rows.push(None);
        if let Some(Id::Row(row)) = row {
            self.rows[i] = Some(row);
            if item.episode.is_none() {
                self.mark_of.insert(row, i as u32);
            }
        }
        i
    }

    /// Lets `change` change what is remembered of `item`.
    fn change(&mut self, item: &Item, change: impl FnOnce(&mut Mark)) {
        let i = self.mark_index(item);
        change(&mut self.state.marks[i]);
        self.show_flags(i);
        self.shared = true;
        self.touch();
    }

    fn show_flags(&mut self, mark: usize) {
        let new = flags(&self.state.marks[mark]);
        if let Some(row) = self.rows[mark].filter(|_| self.state.marks[mark].episode.is_none()) {
            let after = self.parts.partition_point(|p| p.base <= row);
            let part = &mut self.parts[after - 1];
            part.flags[(row - part.base) as usize] = new;
        }
    }

    /// Shows the flags of all marks again, after many were changed.
    pub fn show_marks(&mut self) {
        for i in self.rows.len()..self.state.marks.len() {
            let row = self.find_row(&self.state.marks[i].key);
            self.rows.push(row.and_then(|id| match id {
                Id::Row(row) => Some(row),
                _ => None,
            }));
        }
        (0..self.state.marks.len()).for_each(|i| self.show_flags(i));
        for mark in &self.state.groups {
            let same = |g: &&mut Group| g.source == mark.key.source && *g.name == *mark.key.key;
            if let Some(g) = self.groups.iter_mut().find(same) {
                (g.favorite, g.hidden) = (mark.favorite, mark.hidden);
            }
        }
        self.touch();
    }

    /// A new favorite goes last.
    pub fn set_favorite(&mut self, item: &Item, on: bool) {
        let last = self
            .state
            .marks
            .iter()
            .map(|m| m.favorite)
            .max()
            .unwrap_or(0);
        self.change(item, |m| favor(m, on, last));
    }

    fn group_mark(&mut self, group: u32) -> usize {
        let g = &self.groups[group as usize];
        let key = Key {
            source: g.source,
            key: g.name.to_string(),
        };
        let known = self.state.groups.iter().position(|m| m.key == key);
        let i = known.unwrap_or_else(|| {
            self.state.groups.push(Mark {
                key,
                ..Default::default()
            });
            self.state.groups.len() - 1
        });
        self.state.groups[i].kind = self.groups[group as usize].kind;
        i
    }

    pub fn set_favorite_group(&mut self, group: u32, on: bool) {
        let last = self
            .state
            .groups
            .iter()
            .map(|m| m.favorite)
            .max()
            .unwrap_or(0);
        let i = self.group_mark(group);
        favor(&mut self.state.groups[i], on, last);
        self.groups[group as usize].favorite = self.state.groups[i].favorite;
        self.shared = true;
        self.touch();
    }

    /// Changes many marks; [`Store::show_marks`] has to follow.
    pub fn adjust(&mut self, what: Target, change: impl FnOnce(&mut Mark)) {
        match what {
            Target::Entry(item) => {
                let i = self.mark_index(&item);
                change(&mut self.state.marks[i]);
            }
            Target::Group(g) => {
                let i = self.group_mark(g);
                change(&mut self.state.groups[i]);
            }
        }
    }

    /// Puts it last among the favorites.
    pub fn append_favorite(&mut self, what: Target) {
        let marks = match what {
            Target::Group(_) => &self.state.groups,
            Target::Entry(_) => &self.state.marks,
        };
        let last = marks.iter().map(|m| m.favorite).max().unwrap_or(0);
        self.adjust(what, |m| m.favorite = last + 1);
    }

    pub fn group_mark_of(&self, group: u32) -> Option<&Mark> {
        let key = self.group_key(group);
        self.state.groups.iter().find(|m| m.key == key)
    }

    pub fn hide(&mut self, item: &Item, hidden: bool) {
        self.change(item, |m| m.hidden = hidden);
    }

    pub fn hide_group(&mut self, group: u32, hidden: bool) {
        let i = self.group_mark(group);
        self.state.groups[i].hidden = hidden;
        self.groups[group as usize].hidden = hidden;
        self.touch();
    }

    pub fn show_all_hidden(&mut self) {
        let marks = self.state.marks.iter_mut().chain(&mut self.state.groups);
        marks.for_each(|m| m.hidden = false);
        self.groups.iter_mut().for_each(|g| g.hidden = false);
        self.show_marks();
    }

    /// Has two favorites change places.
    pub fn swap_favorites(&mut self, a: Id, b: Id) {
        let place = |id: Id| match id {
            Id::Row(row) => self.mark_of.get(&row).map(|m| *m as usize),
            Id::Marked(m) => Some(m as usize),
            Id::Group(g) => {
                let g = &self.groups[g as usize];
                let same = |m: &Mark| m.key.source == g.source && *m.key.key == *g.name;
                self.state.groups.iter().position(same)
            }
            _ => None,
        };
        let (Some(a_mark), Some(b_mark)) = (place(a), place(b)) else {
            return;
        };
        let groups = matches!(a, Id::Group(_));
        let marks = match groups {
            true => &mut self.state.groups,
            false => &mut self.state.marks,
        };
        // Count them anew, so that no two have the same place.
        let mut order: Vec<usize> = (0..marks.len())
            .filter(|i| marks[*i].favorite > 0)
            .collect();
        order.sort_by_key(|i| (marks[*i].favorite, *i));
        let at = |mark| order.iter().position(|i| *i == mark);
        let (Some(x), Some(y)) = (at(a_mark), at(b_mark)) else {
            return;
        };
        order.swap(x, y);
        for (place, i) in order.into_iter().enumerate() {
            marks[i].favorite = place as i64 + 1;
        }
        self.show_marks();
    }

    pub fn watched(&mut self, item: &Item) {
        self.change(item, |m| {
            let now = now();
            m.unwatched = m.unwatched.filter(|t| *t <= now + DAY);
            m.watched = Some(m.unwatched.filter(|t| *t >= now).map_or(now, |t| t + 1));
        });
        self.trim_history(|_, _| std::cmp::Ordering::Equal);
    }

    /// Keeps the newest; `tie` decides between equally old ones.
    pub fn trim_history(&mut self, tie: impl Fn(&Mark, &Mark) -> std::cmp::Ordering) {
        // What the library doesn't have now does not count.
        let all = 0..self.state.marks.len();
        let mut recent: Vec<usize> = all
            .filter(|i| self.state.marks[*i].watched.is_some() && self.rows[*i].is_some())
            .collect();
        let marks = &mut self.state.marks;
        recent.sort_by(|a, b| {
            let (a, b) = (&marks[*a], &marks[*b]);
            b.watched.cmp(&a.watched).then_with(|| tie(a, b))
        });
        for i in recent.into_iter().skip(HISTORY) {
            marks[i].watched = None;
        }
    }

    pub fn forget_watched(&mut self, item: &Item) {
        self.change(item, unwatch);
    }

    pub fn clear_history(&mut self) {
        self.state.marks.iter_mut().for_each(unwatch);
        self.shared = true;
        self.touch();
    }

    pub fn position(&self, key: &Key) -> Option<i64> {
        self.mark(key)?.position
    }

    pub fn set_position(&mut self, item: &Item, seconds: i64) {
        self.change(item, |m| {
            m.position = Some(seconds.max(0));
            m.position_at = Some(later(m.position_at));
        });
        self.version -= 1; // No list shows positions.
    }

    /// Changes with what is asked of the provider for an entry.
    pub fn identity(&self, item: &Item) -> u64 {
        let Some(s) = self.source(item.key.source) else {
            return 0;
        };
        let parts = [&s.url, &s.username, &s.password, &item.key.key, &item.url];
        hash(&parts.map(|p| p.as_bytes()))
    }

    /// The headers a stream needs: referrer, user agent and origin.
    pub fn headers(&self, item: &Item) -> [String; 3] {
        let mut all: [String; 3] = Default::default();
        if let Some(Id::Row(row)) = self.find_row(&item.key) {
            let (part, row) = self.at(row);
            for (to, from) in all.iter_mut().zip(part.headers(row).split('\t')) {
                *to = from.into();
            }
        }
        if let Some(s) = self.source(item.key.source).filter(|_| all[1].is_empty()) {
            let own = [&s.stream_agent, &s.agent];
            all[1] = own
                .into_iter()
                .find(|a| !a.trim().is_empty())
                .cloned()
                .unwrap_or_default();
        }
        all
    }

    pub fn group_of(&self, item: &Item) -> Option<&Group> {
        let Some(Id::Row(row)) = self.find_row(&item.key) else {
            return None;
        };
        let (part, row) = self.at(row);
        self.groups.get(part.whole_group(row) as usize)
    }

    /// Source, number and name in the XMLTV guide of a live channel.
    pub fn guide_of(&self, row: u32) -> (u32, i64, &str) {
        let (part, r) = self.at(row);
        (part.source, part.ids()[r] as i64, part.guide(r))
    }

    pub fn quality(&self, id: Id) -> u8 {
        match id {
            Id::Row(row) => {
                let (part, row) = self.at(row);
                part.quality(row)
            }
            _ => 0,
        }
    }

    pub fn find_group(&self, key: &Key) -> Option<u32> {
        let same = |g: &Group| g.source == key.source && *g.name == *key.key;
        Some(self.groups.iter().position(same)? as u32)
    }

    pub fn group_key(&self, group: u32) -> Key {
        let g = &self.groups[group as usize];
        Key {
            source: g.source,
            key: g.name.to_string(),
        }
    }
}

/// Alternate feeds: live channels whose names say they show the same.
impl Store {
    fn override_of(&self, key: &Key, preferred: bool) -> Option<&Choice> {
        let of = |o: &&Override| o.key == *key && (o.what == Choice::Preferred) == preferred;
        self.state.overrides.iter().find(of).map(|o| &o.what)
    }

    /// What the feeds of a channel have in common, after the person's
    /// choices. `depth` ends links in a circle.
    fn common(&self, key: &Key, name: &str, depth: usize) -> Option<String> {
        let own = || {
            let linked = |o: &Override| matches!(&o.what, Choice::With(to) if to == key);
            // Feeds linked to one without a proper name have that link in common.
            alike::describe(name).1.or_else(|| {
                let any = self.state.overrides.iter().any(linked);
                any.then(|| format!("link:{}:{}", key.source, key.key))
            })
        };
        match self.override_of(key, false) {
            Some(Choice::Alone) => None,
            Some(Choice::With(to)) if depth > 0 => match self.find_row(to) {
                Some(id) => self.common(to, self.name(id), depth - 1),
                None => alike::describe(name).1,
            },
            _ => own(),
        }
    }

    /// The other feeds of a channel, the best first, and the one the person
    /// prefers, which can be the channel itself.
    pub fn feeds(&self, item: &Item) -> (Vec<Id>, Option<Id>) {
        if !item.is_live() {
            return (vec![], None);
        }
        let Some(common) = self.common(&item.key, &item.name, 32) else {
            return (vec![], None);
        };
        let mark = alike::mark(&common);
        let overridden: Vec<Id> = self
            .state
            .overrides
            .iter()
            .flat_map(|o| match &o.what {
                Choice::With(to) => vec![&o.key, to],
                _ => vec![],
            })
            .filter_map(|k| self.find_row(k))
            .collect();
        let mut all = vec![];
        for part in self
            .parts
            .iter()
            .filter(|p| p.kind == LIVE && self.is_on(p.source, LIVE))
        {
            for (row, alike) in part.alike().iter().enumerate() {
                let id = Id::Row(part.base + row as u32);
                if *alike != mark && !overridden.contains(&id) || self.is_hidden(part, row) {
                    continue;
                }
                let key = self.row_key(part, row);
                if self.common(&key, part.name(row), 32).as_deref() == Some(&common) {
                    let last = |o: &Override| o.key == key && o.what == Choice::Preferred;
                    let preferred = self.state.overrides.iter().rposition(last);
                    all.push((preferred, part.quality(row), part, row, id));
                }
            }
        }
        let own = |p: &Part| p.source == item.key.source;
        all.sort_by(|a, b| {
            (b.0.is_some().cmp(&a.0.is_some()))
                .then(b.1.cmp(&a.1))
                .then_with(|| own(b.2).cmp(&own(a.2)))
                .then_with(|| a.2.name(a.3).cmp(b.2.name(b.3)))
        });
        let preferred = all
            .iter()
            .filter(|f| f.0.is_some())
            .max_by_key(|f| f.0)
            .map(|f| f.4);
        let this = self.find_row(&item.key);
        (
            all.into_iter()
                .map(|f| f.4)
                .filter(|id| Some(*id) != this)
                .collect(),
            preferred,
        )
    }

    pub fn choose_feed(&mut self, key: &Key, what: Choice) -> Result<()> {
        if let Choice::With(to) = &what {
            if to == key {
                bail!("A feed cannot link to itself");
            }
            let mut next = Some(to);
            while let Some(to) = next {
                next = match self.override_of(to, false) {
                    Some(Choice::With(to)) => Some(to),
                    _ => None,
                };
                if next == Some(key) {
                    bail!("Alternate links contain a cycle");
                }
            }
        }
        if what == Choice::Preferred {
            // One of the feeds is preferred, not several.
            if let Some(item) = self.find(key) {
                let feeds = self.feeds(&item).0;
                let others: Vec<Key> = feeds
                    .iter()
                    .filter_map(|id| Some(self.item(*id)?.key))
                    .collect();
                self.state.overrides.retain(|o| {
                    o.what != Choice::Preferred || !(others.contains(&o.key) || o.key == *key)
                });
            }
        } else {
            let other = |o: &Override| o.key != *key || o.what == Choice::Preferred;
            self.state.overrides.retain(other);
        }
        self.state.overrides.push(Override {
            key: key.clone(),
            what,
        });
        self.touch();
        Ok(())
    }

    pub fn has_choices(&self, key: &Key) -> bool {
        self.state.overrides.iter().any(|o| o.key == *key)
    }

    pub fn reset_feed(&mut self, key: &Key) {
        self.state.overrides.retain(|o| o.key != *key);
        self.touch();
    }
}

/// Sources and what they bring.
impl Store {
    pub fn add_source(&mut self, mut source: Source) -> u32 {
        self.state.next = self.state.next.max(1);
        source.id = self.state.next;
        self.state.next += 1;
        let id = source.id;
        self.state.sources.push(source);
        self.touch();
        id
    }

    pub fn remove_source(&mut self, id: u32) {
        let state = &mut self.state;
        state.sources.retain(|s| s.id != id);
        state.marks.retain(|m| m.key.source != id);
        state.groups.retain(|m| m.key.source != id);
        state.overrides.retain(|o| o.key.source != id);
        state.sync.unmatched = None;
        for kind in 0..3 {
            let _ = std::fs::remove_file(Part::path(&self.folder, id, kind));
        }
        let _ = std::fs::remove_dir_all(self.shows(id));
        self.changed = true;
        self.load();
    }

    /// Takes what an import brought. False if the source was changed or
    /// removed meanwhile.
    pub fn apply(&mut self, new: Refresh) -> bool {
        let Some(source) = self
            .state
            .sources
            .iter_mut()
            .find(|s| s.asks_like(&new.source))
        else {
            new.discard();
            return false;
        };
        source.stats = Some(new.stats.clone());
        let mut changed = false;
        if new.stats.error.is_none() {
            source.updated = new.stats.finished;
            if source.guide.is_empty() {
                source.guide = new.guide.clone();
            }
            for (kind, categories) in new.categories.iter().enumerate() {
                if let Some(categories) = categories {
                    source.rules[kind].update(categories.clone(), true);
                }
            }
            for (kind, file) in new.files.iter().enumerate() {
                let path = Part::path(&self.folder, source.id, kind as u8);
                match file {
                    Some(file) if std::fs::rename(file, &path).is_ok() => {
                        source.marks[kind] = new.marks[kind];
                        changed = true;
                    }
                    None if !source.imports[kind] => {
                        changed |= std::fs::remove_file(&path).is_ok();
                    }
                    _ => {}
                }
            }
        }
        new.discard();
        self.state.sync.unmatched = None;
        self.touch();
        if changed {
            self.load();
        }
        true
    }

    fn shows(&self, source: u32) -> PathBuf {
        self.folder.join(format!("{source}-episodes"))
    }

    /// The episodes of a series as they were last listed.
    pub fn show(&self, source: u32, series: i64) -> Option<Show> {
        let bytes = std::fs::read(self.shows(source).join(series.to_string())).ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    pub fn save_show(&mut self, show: &Show) -> Result<()> {
        let folder = self.shows(show.source);
        std::fs::create_dir_all(&folder)?;
        replace(
            &folder.join(show.series.to_string()),
            &serde_json::to_vec(show)?,
        )?;
        // Marks have copies.
        for mark in self
            .state
            .marks
            .iter_mut()
            .filter(|m| m.key.source == show.source)
        {
            if let Some(old) = &mark.episode
                && let Some(new) = show
                    .episodes
                    .iter()
                    .find(|e| (e.series, e.id) == (old.series, old.id))
                && new != old
            {
                mark.episode = Some(new.clone());
                self.changed = true;
            }
        }
        self.state.sync.unmatched = None;
        Ok(())
    }

    /// Tells `each` the keys of everything that can be marked: rows, and the
    /// episodes known here.
    pub fn each_key(&self, mut each: impl FnMut(&Source, u8, &str, Option<&Episode>)) {
        let mut key = String::new();
        for part in &self.parts {
            let Some(source) = self.source(part.source) else {
                continue;
            };
            for (row, id) in part.ids().iter().enumerate() {
                use std::fmt::Write;
                key.clear();
                let _ = match source.kind {
                    SourceKind::Xtream => write!(key, "{}:{}", part.kind, *id as i64),
                    _ => write!(key, "{}\t{}", part.link(row), part.name(row)),
                };
                each(source, part.kind, &key, None);
            }
        }
        for source in &self.state.sources {
            for file in std::fs::read_dir(self.shows(source.id))
                .into_iter()
                .flatten()
                .flatten()
            {
                let show = std::fs::read(file.path()).ok();
                let show = show.and_then(|b| serde_json::from_slice::<Show>(&b).ok());
                for e in show.iter().flat_map(|s| &s.episodes) {
                    each(source, MOVIE, &episode_key(e), Some(e));
                }
            }
        }
    }

    /// Whether the mark's entry is in the library now.
    pub fn is_here(&self, mark: usize) -> bool {
        self.rows.get(mark).is_some_and(Option::is_some)
    }
}

pub fn episode_key(e: &Episode) -> String {
    format!("episode:{}:{}", e.series, e.id)
}

fn stream_address(source: &Source, path: &str, id: i64, file: &str) -> String {
    let server = address::server(&source.url).unwrap_or_default();
    format!(
        "{server}/{path}/{}/{}/{id}.{file}",
        source.username, source.password
    )
}

/// The number a mark's entry has in a part of `kind`; for an episode the one
/// of its series.
fn row_id(mark: &Mark, kind: u8) -> Option<u64> {
    let key = &mark.key.key;
    if let Some((url, name)) = key.split_once('\t') {
        return Some(catalog::playlist_id(url, name));
    }
    let (own, id) = match key.strip_prefix("episode:") {
        Some(rest) => (SERIES, rest.split(':').next()?),
        None => (key.split(':').next()?.parse().ok()?, key.split_once(':')?.1),
    };
    (own == kind).then(|| id.parse::<i64>().ok().map(|id| id as u64))?
}

fn flags(mark: &Mark) -> u8 {
    (HIDDEN * mark.hidden as u8) | (FAVORITE * (mark.favorite > 0) as u8)
}

/// The time now for a choice made after `last`, even if that clock was up to
/// a day ahead.
fn later(last: Option<i64>) -> i64 {
    let now = millis();
    last.filter(|t| (now..=now + DAY * 1000).contains(t))
        .map_or(now, |t| t + 1)
}

fn favor(mark: &mut Mark, on: bool, last: i64) {
    mark.favorite = match (on, mark.favorite) {
        (false, _) => 0,
        (true, 0) => last + 1,
        (true, place) => place,
    };
    mark.favorite_at = Some(later(mark.favorite_at));
}

fn unwatch(mark: &mut Mark) {
    if let Some(watched) = mark.watched.take() {
        let now = now();
        let ahead = (now..=now + DAY).contains(&watched);
        mark.unwatched = Some(if ahead { watched } else { now });
    }
}

pub fn has_words(name: &str, words: &[&[u8]]) -> bool {
    let name = name.to_ascii_lowercase();
    words
        .iter()
        .all(|w| memchr::memmem::find(name.as_bytes(), w).is_some())
}

/// Several lists as one, each of them in the order of `key`.
fn merge<'a, K: Ord>(
    lists: &'a [(&'a Part, Vec<u32>)],
    key: impl Fn(&'a Part, u32) -> K,
) -> Vec<Id> {
    let mut all = Vec::with_capacity(lists.iter().map(|l| l.1.len()).sum());
    let mut heads: Vec<_> = lists
        .iter()
        .map(|(part, rows)| (rows.first().map(|r| key(part, *r)), 0usize))
        .collect();
    while let Some(next) = (0..heads.len())
        .filter(|i| heads[*i].0.is_some())
        .min_by(|a, b| heads[*a].0.cmp(&heads[*b].0))
    {
        let (part, rows) = &lists[next];
        let head = &mut heads[next];
        all.push(Id::Row(part.base + rows[head.1]));
        head.1 += 1;
        head.0 = rows.get(head.1).map(|r| key(part, *r));
    }
    all
}

/// Writes a file so that either the old or the whole new one is there.
pub fn replace(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let new = path.with_extension("new");
    let mut options = File::options();
    options.write(true).create(true).truncate(true).mode(0o600);
    let mut file = options.open(&new).context("cannot write")?;
    file.write_all(bytes)?;
    file.sync_data()?;
    std::fs::rename(&new, path)?;
    Ok(())
}
