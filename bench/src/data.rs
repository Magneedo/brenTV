//! What is stored: lists as a provider has them, made-up ones, and what a
//! person did with them.

use std::path::Path;

use brentv::alike;
use brentv::catalog::{Part, playlist_id};
use brentv::refresh::refresh;
use brentv::state::{Key, Mark, Source, SourceKind, State};
use brentv::store::Store;

#[derive(Clone, PartialEq)]
pub struct Entry {
    pub ext: u64,
    pub name: String,
    pub group: Option<u32>,
    pub link: String,
    pub guide: String,
    pub headers: String,
    pub alike: u32,
    pub quality: u8,
    pub days: u16,
}

/// The entries of one kind from one source, in order.
#[derive(Clone)]
pub struct List {
    pub source: u32,
    pub kind: u8,
    pub groups: Vec<String>,
    pub rows: Vec<Entry>,
    /// Places in the provider's list; they may leave some out.
    pub places: Vec<u32>,
}

pub struct Data {
    pub state: State,
    pub lists: Vec<List>,
}

impl List {
    fn read(part: &Part) -> List {
        let row = |r: usize| Entry {
            ext: part.ids()[r],
            name: part.name(r).into(),
            group: Some(part.group(r)).filter(|g| *g != u32::MAX),
            link: part.link(r).into(),
            guide: part.guide(r).into(),
            headers: part.headers(r).into(),
            alike: part.alike().get(r).copied().unwrap_or(0),
            quality: part.quality(r),
            days: part.days(r),
        };
        List {
            source: part.source,
            kind: part.kind,
            groups: part.group_names().map(String::from).collect(),
            rows: (0..part.count).map(row).collect(),
            places: (0..part.count).map(|r| part.place(r)).collect(),
        }
    }

    pub fn group(&self, e: &Entry) -> Option<&str> {
        e.group.map(|g| &self.groups[g as usize][..])
    }
}

impl Data {
    /// From a folder the app wrote, a playlist, or made up: `made:160000`.
    pub fn new(from: &str) -> Data {
        if let Some(count) = from.strip_prefix("made:") {
            return Data::made(count.parse().unwrap());
        }
        let path = Path::new(from);
        if path.extension().is_some_and(|e| e == "m3u") {
            let folder = std::env::temp_dir().join(format!("storage-{}", std::process::id()));
            std::fs::create_dir_all(&folder).unwrap();
            let mut store = Store::open(&folder);
            let url = path.canonicalize().unwrap().display().to_string();
            let source = Source {
                name: "Playlist".into(),
                url,
                ..Source::new(SourceKind::File)
            };
            let id = store.add_source(source);
            let new = refresh(store.source(id).unwrap().clone(), [None; 3], &folder);
            assert!(new.stats.error.is_none(), "{:?}", new.stats.error);
            store.apply(new);
            let data = Data::read(store, &folder);
            std::fs::remove_dir_all(&folder).unwrap();
            return data;
        }
        let store = Store::open(path);
        assert!(store.broken.is_none(), "{:?}", store.broken);
        Data::read(store, path)
    }

    fn read(store: Store, folder: &Path) -> Data {
        let mut lists = vec![];
        for source in &store.state.sources {
            for kind in 0..3 {
                if let Ok(part) = Part::open(&Part::path(folder, source.id, kind), source.id, kind)
                {
                    lists.push(List::read(&part));
                }
            }
        }
        Data {
            state: store.state,
            lists,
        }
    }

    /// Five live channels to three movies to one series, in names of three to
    /// six words, as large providers have them.
    fn made(count: usize) -> Data {
        const WORDS: [&str; 48] = [
            "news", "sport", "cinema", "world", "music", "kids", "local", "planet", "history",
            "action", "drama", "comedy", "night", "river", "golden", "north", "island", "summer",
            "city", "last", "house", "secret", "king", "road", "blue", "dark", "star", "love",
            "winter", "lost", "game", "fire", "first", "second", "life", "story", "man", "woman",
            "of", "the", "and", "return", "day", "moon", "stone", "bridge", "garden", "train",
        ];
        const PLACES: [&str; 12] = [
            "US", "UK", "DE", "FR", "ES", "IT", "PT", "NL", "PL", "TR", "BR", "CA",
        ];
        let mut seed = 42u64;
        let mut random = move |below: usize| {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (seed >> 33) as usize % below
        };
        let mut state = State::default();
        let source = Source {
            id: 1,
            name: "Made up".into(),
            url: "http://made.example".into(),
            ..Source::new(SourceKind::Xtream)
        };
        (state.sources, state.next) = (vec![source], 2);
        let mut lists = vec![];
        for (kind, part, groups) in [(0u8, 5, 180), (1, 3, 120), (2, 1, 60)] {
            let total = count * part / 9;
            let names = (0..groups)
                .map(|g| format!("{} | {} {g}", PLACES[g % 12], WORDS[g % 11].to_uppercase()));
            let mut list = List {
                source: 1,
                kind,
                groups: names.collect(),
                rows: vec![],
                places: vec![],
            };
            for i in 0..total {
                let words: Vec<String> = (0..3 + random(4))
                    .map(|_| capital(WORDS[random(48)]))
                    .collect();
                let quality = random(5);
                let name = match kind {
                    0 => format!(
                        "{}: {} {}",
                        PLACES[random(12)],
                        words[..2].join(" "),
                        ["SD", "HD", "FHD", "4K", ""][quality]
                    ),
                    _ => format!("{} ({})", words.join(" "), 1950 + random(75)),
                };
                list.rows.push(Entry {
                    ext: (i * 7 + kind as usize) as u64 + 1000,
                    alike: if kind == 0 {
                        alike::describe(&name).1.map_or(0, |c| alike::mark(&c))
                    } else {
                        0
                    },
                    quality: if kind == 0 {
                        alike::describe(&name).0
                    } else {
                        0
                    },
                    name: name.trim().into(),
                    group: Some((i * groups / total) as u32),
                    link: ["ts", "mkv", ""][kind as usize].into(),
                    guide: if kind == 0 && i % 3 == 0 {
                        format!("channel{i}.example")
                    } else {
                        String::new()
                    },
                    headers: String::new(),
                    days: if kind == 0 && i % 4 == 0 { 7 } else { 0 },
                });
                list.places.push(i as u32);
            }
            lists.push(list);
        }
        Data { state, lists }
    }

    pub fn count(&self) -> usize {
        self.lists.iter().map(|l| l.rows.len()).sum()
    }

    pub fn key(&self, list: &List, row: usize) -> Key {
        let e = &list.rows[row];
        let source = self
            .state
            .sources
            .iter()
            .find(|s| s.id == list.source)
            .unwrap();
        Key {
            source: list.source,
            key: match source.kind {
                SourceKind::Xtream => format!("{}:{}", list.kind, e.ext as i64),
                _ => format!("{}\t{}", e.link, e.name),
            },
        }
    }

    /// Someone who has used it for years: many favorites, a full history, and
    /// thousands of movies that were begun.
    pub fn years(&mut self, positions: usize) {
        let mut marks: Vec<Mark> = vec![];
        let all: usize = self.count();
        let mut mark = |at: usize, change: &dyn Fn(&mut Mark)| {
            let (mut row, mut list) = (at * 7919 % all, 0);
            while row >= self.lists[list].rows.len() {
                row -= self.lists[list].rows.len();
                list += 1;
            }
            let key = self.key(&self.lists[list], row);
            match marks.iter_mut().find(|m| m.key == key) {
                Some(m) => change(m),
                None => {
                    let mut m = Mark {
                        key,
                        ..Default::default()
                    };
                    change(&mut m);
                    marks.push(m);
                }
            }
        };
        for i in 0..positions / 5 {
            mark(i, &|m| {
                (m.favorite, m.favorite_at) = (i as i64 + 1, Some(1_780_000_000_000 + i as i64))
            });
        }
        for i in 0..36 {
            mark(i * 3, &|m| m.watched = Some(1_790_000_000 + i as i64));
        }
        for i in 0..positions / 20 {
            mark(positions + i, &|m| m.hidden = true);
        }
        for i in 0..positions {
            mark(i * 2 + 1, &|m| {
                (m.position, m.position_at) =
                    (Some(600 + i as i64), Some(1_780_000_000_000 + i as i64))
            });
        }
        self.state.marks = Default::default();
        marks.into_iter().for_each(|m| self.state.marks.push(m));
    }

    /// What a provider changes from one day to the next: some entries go,
    /// some come, some are called otherwise. `part` of a thousand each.
    pub fn next(&self, part: usize) -> Vec<List> {
        let mut lists = self.lists.clone();
        for list in &mut lists {
            let every = 1000 / part.max(1);
            let (mut rows, mut places) = (vec![], vec![]);
            for (i, e) in list.rows.iter().enumerate() {
                if part > 0 && i % every == 7 {
                    continue;
                }
                let mut e = e.clone();
                if part > 0 && i % every == 11 {
                    e.name += " (new)";
                }
                if i % every.max(1) == 3 && (part > 0 || i == 3) {
                    let mut other = e.clone();
                    other.name = format!("Added {i}");
                    other.ext = e.ext + 5_000_000_000;
                    if !other.link.is_empty() && other.link.len() > 10 {
                        other.link += "?added";
                        other.ext = playlist_id(&other.link, &other.name);
                    }
                    rows.push(other);
                }
                rows.push(e);
            }
            places.extend(0..rows.len() as u32);
            (list.rows, list.places) = (rows, places);
        }
        lists
    }
}

fn capital(word: &str) -> String {
    word[..1].to_uppercase() + &word[1..]
}
