//! The lists in files of plain columns, mapped into memory: the app's own
//! [`Store`]. What the person did stands in memory, and is kept either in one
//! JSON file which is written anew, or in SQLite as the app does it.

use std::path::{Path, PathBuf};

use anyhow::Result;
use brentv::catalog::{Builder, Row};
use brentv::jobs;
use brentv::refresh::Refresh;
use brentv::state::{Key, Mark, Source, State, Stats};
use brentv::store::{Id, Item, Query, Store, replace};

use crate::data::{Data, List};
use crate::{Ask, Done, Library, Tile, Work};

pub struct Mapped {
    pub store: Store,
    folder: PathBuf,
    /// The JSON file, if it is that.
    json: Option<PathBuf>,
    shown: Vec<Id>,
}

/// All of the state as text, the marks after the rest.
fn text(state: &State) -> Vec<u8> {
    serde_json::to_vec(&(state, &state.marks[..])).unwrap()
}

fn state(text: &[u8]) -> Result<State> {
    let (mut state, marks): (State, Vec<Mark>) = serde_json::from_slice(text)?;
    marks.into_iter().for_each(|m| state.marks.push(m));
    Ok(state)
}

impl Mapped {
    pub fn open(folder: &Path, json: bool) -> Result<Mapped> {
        jobs::begin();
        let path = folder.join("state.json");
        let store = match json {
            true => {
                let there = std::fs::read(&path).ok().map(|t| state(&t)).transpose()?;
                Store::new(folder, there.unwrap_or_default())
            }
            false => Store::open(folder),
        };
        assert!(store.broken.is_none(), "{:?}", store.broken);
        Ok(Mapped {
            store,
            folder: folder.into(),
            json: json.then_some(path),
            shown: vec![],
        })
    }

    fn save(&mut self) {
        let Some(path) = self.json.clone() else {
            return self.store.save();
        };
        let (text, folder) = (text(&self.store.state), self.folder.clone());
        jobs::run(jobs::Kind::Write, move || {
            let done = replace(&path, &text);
            let done = done.and_then(|()| Ok(std::fs::File::open(folder)?.sync_all()?));
            if done.is_err() {
                jobs::reply(|_: &mut ()| {});
            }
        });
    }
}

/// Makes the file of a list, as an import does.
fn build(list: &List, source: &Source, folder: &Path) -> Result<Refresh> {
    let mut builder = Builder::default();
    for (e, place) in list.rows.iter().zip(&list.places) {
        builder.add(&Row {
            id: e.ext,
            place: *place,
            name: &e.name,
            group: e.group.map(|g| (g as usize, &list.groups[g as usize][..])),
            link: &e.link,
            guide: &e.guide,
            headers: &e.headers,
            alike: e.alike,
            quality: e.quality,
            days: e.days,
        });
    }
    let file = folder.join(format!("{}-{}.new", list.source, list.kind));
    builder.write(&file, 1)?;
    let mut new = Refresh {
        source: source.clone(),
        stats: Stats {
            finished: brentv::util::now(),
            ..Default::default()
        },
        files: Default::default(),
        categories: Default::default(),
        guide: String::new(),
    };
    new.files[list.kind as usize] = Some(file);
    Ok(new)
}

impl Library for Mapped {
    fn list(&mut self, ask: &Ask) -> usize {
        let group = ask.group.as_ref().map(|name| {
            let own = self.store.groups.iter().position(|g| *g.name == **name);
            own.map_or(u32::MAX, |g| g as u32)
        });
        self.shown = self.store.list(&Query {
            view: ask.view,
            kinds: ask.kinds,
            group,
            text: ask.text.clone(),
            words: ask.words,
            sort: ask.sort,
            hidden: ask.hidden,
        });
        self.shown.len()
    }

    fn page(&mut self, from: usize, count: usize, out: &mut Vec<Tile>) {
        for id in self.shown.iter().skip(from).take(count) {
            out.push(Tile {
                name: self.store.name(*id).into(),
                kind: match id {
                    Id::Row(_) => self.store.kind(*id).unwrap_or(9),
                    // Its series is what the library has.
                    Id::Marked(_) => brentv::kind::SERIES,
                    _ => 9,
                },
                favorite: self.store.is_favorite(*id),
            });
        }
    }

    fn item(&mut self, at: usize) -> Item {
        self.store.item(self.shown[at]).unwrap()
    }

    fn feeds(&mut self, item: &Item) -> Vec<String> {
        let feeds = self.store.feeds(item).0;
        feeds
            .into_iter()
            .map(|id| self.store.name(id).into())
            .collect()
    }

    fn favorite(&mut self, item: &Item, on: bool) {
        self.store.set_favorite(item, on);
        self.save();
    }

    fn watched(&mut self, item: &Item) {
        self.store.watched(item);
        self.save();
    }

    fn set_position(&mut self, item: &Item, seconds: i64) {
        self.store.set_position(item, seconds);
        self.save();
    }

    fn position(&mut self, key: &Key) -> Option<i64> {
        self.store.position(key)
    }

    fn hide(&mut self, item: &Item, on: bool) {
        self.store.hide(item, on);
        self.save();
    }

    fn hide_group(&mut self, name: &str, on: bool) {
        let all = 0..self.store.groups.len() as u32;
        let own: Vec<u32> = all
            .filter(|g| *self.store.groups[*g as usize].name == *name)
            .collect();
        own.into_iter().for_each(|g| self.store.hide_group(g, on));
        self.save();
    }

    fn work(&self) -> Work {
        let (folder, sources) = (self.folder.clone(), self.store.state.sources.clone());
        Box::new(move |lists| {
            let folder = &folder;
            let source = &|l: &List| sources.iter().find(|s| s.id == l.source).unwrap();
            // One thread for each, as the app has.
            let all = std::thread::scope(|scope| {
                let one = |l| scope.spawn(move || build(l, source(l), folder).unwrap());
                let started: Vec<_> = lists.iter().map(one).collect();
                started.into_iter().map(|t| t.join().unwrap()).collect()
            });
            Done(all)
        })
    }

    fn apply(&mut self, done: Done) {
        // The lists of a source come at once.
        let mut all: Vec<Refresh> = vec![];
        for mut new in done.0 {
            match all.iter_mut().find(|r| r.source.id == new.source.id) {
                Some(same) => {
                    let both = same.files.iter_mut().zip(&mut new.files);
                    both.for_each(|(to, from)| *to = to.take().or(from.take()));
                }
                None => all.push(new),
            }
        }
        for new in all {
            assert!(self.store.apply(new));
        }
        self.shown.clear();
        self.save();
    }

    fn begin(&mut self, data: &Data) {
        self.store.state = state(&text(&data.state)).unwrap();
        self.store.load();
        self.store.touch();
        self.save();
        self.settle();
    }

    fn settle(&mut self) -> bool {
        jobs::finish();
        // The interface is only told of trouble.
        jobs::replies().is_empty()
    }

    fn tidy(&mut self) {
        jobs::finish();
    }

    fn marks(&mut self) -> Vec<String> {
        let marks = self.store.state.marks.iter();
        marks.map(|m| serde_json::to_string(m).unwrap()).collect()
    }

    fn faults(&mut self) -> Vec<String> {
        let mut all: Vec<String> = self.store.notice.clone().into_iter().collect();
        let damaged = self.store.damaged.iter();
        all.extend(damaged.map(|_| "a list cannot be read".into()));
        let bad = self.store.files().into_iter().filter(|f| !f.is_whole());
        all.extend(bad.map(|f| format!("list {} is damaged", f.kind)));
        self.store.back_up();
        if !self.settle() {
            all.push("the state is damaged".into());
        }
        all
    }
}
