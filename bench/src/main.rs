//! Compares ways to store the library: the lists mapped into memory with one
//! JSON file (`json`), all in SQLite (`sqlite`), and mapped lists with the
//! person's data in SQLite (`hybrid`). docs/STORAGE.md has what it found.

mod data;
mod lite;
mod mapped;
mod user;

use std::path::Path;
use std::time::{Duration, Instant};

use brentv::refresh::Refresh;
use brentv::state::{Key, Sort};
use brentv::store::{Item, View};
use brentv::util::hash;
use serde_json::{Value, json};

use data::{Data, List};
use lite::{Lite, Search, Tune};
use mapped::Mapped;
use user::Sync;

/// A question the interface asks.
#[derive(Clone)]
pub struct Ask {
    pub view: View,
    pub kinds: [bool; 3],
    pub group: Option<String>,
    pub text: String,
    pub words: bool,
    pub sort: Sort,
    pub hidden: bool,
}

/// What a tile shows.
#[derive(Clone, PartialEq, Debug)]
pub struct Tile {
    pub name: String,
    pub kind: u8,
    pub favorite: bool,
}

/// What another thread made of new lists.
pub struct Done(pub Vec<Refresh>);
pub type Work = Box<dyn FnOnce(&[List]) -> Done + Send>;

pub trait Library {
    /// Makes a list, and tells how long it is.
    fn list(&mut self, ask: &Ask) -> usize;
    /// Tiles of that list.
    fn page(&mut self, from: usize, count: usize, out: &mut Vec<Tile>);
    fn item(&mut self, at: usize) -> Item;
    fn feeds(&mut self, item: &Item) -> Vec<String>;
    fn favorite(&mut self, item: &Item, on: bool);
    fn watched(&mut self, item: &Item);
    fn set_position(&mut self, item: &Item, seconds: i64);
    fn position(&mut self, key: &Key) -> Option<i64>;
    fn hide(&mut self, item: &Item, on: bool);
    fn hide_group(&mut self, name: &str, on: bool);
    /// The part of an import that another thread does.
    fn work(&self) -> Work;
    fn apply(&mut self, done: Done);
    /// Puts what the person did into a new library.
    fn begin(&mut self, data: &Data);
    /// Waits until all changes are written, and tells whether they are.
    fn settle(&mut self) -> bool;
    /// Moves them to where they stay.
    fn tidy(&mut self);
    /// All that is known of what the person did.
    fn marks(&mut self) -> Vec<String>;
    /// What a look at every byte finds wrong.
    fn faults(&mut self) -> Vec<String>;
}

fn open(name: &str, folder: &Path) -> Box<dyn Library> {
    let best = Tune {
        page: 4096,
        map: 1 << 30,
        cache: 2048,
        search: Search::Memory,
        names: false,
    };
    let lite =
        |tune, sync| -> Box<dyn Library> { Box::new(Lite::open(folder, tune, sync).unwrap()) };
    match name {
        "json" => Box::new(Mapped::open(folder, true).unwrap()),
        "hybrid" => Box::new(Mapped::open(folder, false).unwrap()),
        "sqlite" => lite(best, Sync::Normal),
        "sqlite-full" => lite(best, Sync::Full),
        "sqlite-names" => lite(
            Tune {
                names: true,
                ..best
            },
            Sync::Normal,
        ),
        "sqlite-like" => lite(
            Tune {
                names: true,
                search: Search::Like,
                ..best
            },
            Sync::Normal,
        ),
        "sqlite-function" => lite(
            Tune {
                names: true,
                search: Search::Function,
                ..best
            },
            Sync::Normal,
        ),
        "sqlite-triples" => lite(
            Tune {
                names: true,
                search: Search::Triples,
                ..best
            },
            Sync::Normal,
        ),
        "sqlite-unmapped" => lite(Tune { map: 0, ..best }, Sync::Normal),
        "sqlite-8k" => lite(Tune { page: 8192, ..best }, Sync::Normal),
        "sqlite-16k" => lite(
            Tune {
                page: 16384,
                ..best
            },
            Sync::Normal,
        ),
        "sqlite-1k" => lite(Tune { page: 1024, ..best }, Sync::Normal),
        _ => panic!("no way of storing named {name}"),
    }
}

const ALL: [bool; 3] = [true; 3];
const KINDS: [[bool; 3]; 3] = [
    [true, false, false],
    [false, true, false],
    [false, false, true],
];
/// Tiles of a window that is not small.
const PAGE: usize = 36;

impl Ask {
    fn all(kinds: [bool; 3]) -> Ask {
        Ask {
            view: View::All,
            kinds,
            group: None,
            text: String::new(),
            words: false,
            sort: Sort::Provider,
            hidden: false,
        }
    }
    fn view(view: View) -> Ask {
        Ask {
            view,
            ..Ask::all(ALL)
        }
    }
    fn text(text: &str) -> Ask {
        Ask {
            text: text.into(),
            ..Ask::all(ALL)
        }
    }
}

/// What people would look for in these lists: whole words, their beginnings,
/// two words, and what is not there.
fn terms(data: &Data) -> Value {
    let mut words = vec![];
    for list in &data.lists {
        for i in 0..10 {
            let Some(e) = list.rows.get(list.rows.len() * (2 * i + 1) / 20) else {
                continue;
            };
            let mut long: Vec<&str> = e
                .name
                .split(|c: char| !c.is_alphanumeric())
                .filter(|w| w.len() > 3 && w.is_ascii())
                .collect();
            long.sort_by_key(|w| std::cmp::Reverse(w.len()));
            if let Some(word) = long.first() {
                words.push(word.to_lowercase());
            }
        }
    }
    let groups: Vec<&String> = data
        .lists
        .iter()
        .flat_map(|l| l.groups.iter().step_by(l.groups.len() / 5 + 1))
        .collect();
    json!({ "words": words, "groups": groups })
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match args[..] {
        ["make", name, folder, from, years] => {
            make(name, Path::new(folder), from, years.parse().unwrap())
        }
        ["start", name, folder, since] => start(name, Path::new(folder), since.parse().unwrap()),
        ["answers", name, folder] => answers(name, Path::new(folder)),
        ["read", name, folder] => read(name, Path::new(folder)),
        ["write", name, folder, times] => write(name, Path::new(folder), times.parse().unwrap()),
        ["refresh", name, folder, from, change] => refresh(name, Path::new(folder), from, change),
        ["crowd", name, folder, from, change] => crowd(name, Path::new(folder), from, change),
        ["hammer", name, folder, from, change] => hammer(name, Path::new(folder), from, change),
        ["examine", name, folder] => examine(name, Path::new(folder)),
        ["takeover", folder] => takeover(Path::new(folder)),
        ["check", name, folder] => {
            // With the daily copy, if there is one.
            let _ = std::fs::remove_file(Path::new(folder).join("state.backup"));
            let mut library = open(name, Path::new(folder));
            let begun = Instant::now();
            assert!(library.faults().is_empty());
            json!({ "check_ms": ms(begun) })
        }
        _ => panic!("see measure.py for how this is used"),
    };
    println!("{result}");
}

fn ms(since: Instant) -> f64 {
    since.elapsed().as_secs_f64() * 1000.0
}

/// Middle, 95th of a hundred and largest, in microseconds.
fn spread(mut all: Vec<Duration>) -> Value {
    all.sort_unstable();
    let at = |part: f64| {
        (all[((all.len() - 1) as f64 * part) as usize].as_nanos() as f64 / 100.0).round() / 10.0
    };
    json!({ "p50": at(0.5), "p95": at(0.95), "max": at(1.0) })
}

/// Bytes: what is only this process's, and its part of what it shares.
fn memory() -> Value {
    let text = std::fs::read_to_string("/proc/self/smaps_rollup").unwrap();
    let kib = |name: &str| -> i64 {
        let line = text.lines().find(|l| l.starts_with(name)).unwrap();
        line.split_whitespace().nth(1).unwrap().parse().unwrap()
    };
    json!({ "private": kib("Private_Dirty:"), "rss": kib("Rss:"), "pss": kib("Pss:") })
}

fn written() -> i64 {
    let text = std::fs::read_to_string("/proc/self/io").unwrap();
    text.lines()
        .find_map(|l| l.strip_prefix("write_bytes: "))
        .unwrap()
        .parse()
        .unwrap()
}

fn sizes(folder: &Path) -> Value {
    let mut all = serde_json::Map::new();
    for file in std::fs::read_dir(folder).unwrap().flatten() {
        let name = file.file_name().into_string().unwrap();
        if name != "terms.json" && !file.path().is_dir() {
            all.insert(name, file.metadata().unwrap().len().into());
        }
    }
    all.into()
}

/// A new library from the lists in `from`; the time is what the import needs.
fn make(name: &str, folder: &Path, from: &str, years: usize) -> Value {
    let mut data = Data::new(from);
    if years > 0 {
        data.years(years);
    }
    std::fs::create_dir_all(folder).unwrap();
    std::fs::write(folder.join("terms.json"), terms(&data).to_string()).unwrap();
    let mut library = open(name, folder);
    library.begin(&data);
    let before = written();
    let begun = Instant::now();
    let work = library.work();
    let done = work(&data.lists);
    let away = ms(begun);
    let begun = Instant::now();
    library.apply(done);
    let here = ms(begun);
    library.settle();
    let written = written() - before;
    library.tidy();
    drop(library);
    json!({ "entries": data.count(), "worker_ms": away, "interface_ms": here, "written": written, "files": sizes(folder) })
}

/// The first page of the first list in a new process. `since` is when its
/// parent began to start it, by the monotonic clock.
fn start(name: &str, folder: &Path, since: u64) -> Value {
    let faults = || {
        let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
        unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) };
        (usage.ru_minflt, usage.ru_majflt)
    };
    let before = faults();
    let begun = Instant::now();
    let mut library = open(name, folder);
    let opened = ms(begun);
    let mut tiles = vec![];
    let count = library.list(&Ask::all(KINDS[0]));
    library.page(0, PAGE, &mut tiles);
    let shown = ms(begun);
    let after = faults();
    let mut now: libc::timespec = unsafe { std::mem::zeroed() };
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut now) };
    let now = now.tv_sec as u64 * 1_000_000_000 + now.tv_nsec as u64;
    assert_eq!(tiles.len(), PAGE.min(count));
    json!({
        "open_ms": opened, "page_ms": shown, "process_ms": (now - since) as f64 / 1e6,
        "minor": after.0 - before.0, "major": after.1 - before.1, "memory": memory()
    })
}

/// Hashes of what every way of storing has to answer the same.
fn answers(name: &str, folder: &Path) -> Value {
    let mut library = open(name, folder);
    let terms: Value =
        serde_json::from_slice(&std::fs::read(folder.join("terms.json")).unwrap()).unwrap();
    let mut asks: Vec<(String, Ask)> = vec![];
    let sorts = [Sort::Provider, Sort::Up, Sort::Down];
    for (i, kinds) in [KINDS[0], KINDS[1], KINDS[2], ALL, [true, true, false]]
        .into_iter()
        .enumerate()
    {
        for sort in sorts {
            asks.push((
                format!("all {i} {sort:?}"),
                Ask {
                    sort,
                    ..Ask::all(kinds)
                },
            ));
            for view in [View::Categories, View::FavoriteCategories, View::Favorites] {
                asks.push((
                    format!("{view:?} {i} {sort:?}"),
                    Ask {
                        sort,
                        ..Ask {
                            kinds,
                            ..Ask::view(view)
                        }
                    },
                ));
            }
        }
        asks.push((
            format!("history {i}"),
            Ask {
                kinds,
                ..Ask::view(View::History)
            },
        ));
        asks.push((
            format!("hidden {i}"),
            Ask {
                hidden: true,
                ..Ask::all(kinds)
            },
        ));
        asks.push((
            format!("hidden categories {i}"),
            Ask {
                hidden: true,
                kinds,
                ..Ask::view(View::Categories)
            },
        ));
    }
    for group in terms["groups"].as_array().unwrap() {
        for sort in sorts {
            asks.push((
                format!("in {group} {sort:?}"),
                Ask {
                    group: Some(group.as_str().unwrap().into()),
                    sort,
                    ..Ask::all(ALL)
                },
            ));
        }
    }
    let mut texts: Vec<String> = [
        "", " ", "a", "e", "th", "the", "hd", "zzzz", "100%", "a_b", "é", "É", "'", "\\", ": ",
    ]
    .map(String::from)
    .to_vec();
    let words: Vec<&str> = terms["words"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| w.as_str().unwrap())
        .collect();
    for word in &words {
        texts.extend((1..=word.len()).map(|n| word[..n].to_string()));
    }
    for pair in words.windows(2) {
        texts.push(format!("{} {}", &pair[0][..2], &pair[1][..1]));
        texts.push(format!(" {}  {}", pair[1], pair[0]));
    }
    for (i, text) in texts.iter().enumerate() {
        for words in [false, true] {
            let kinds = if i % 3 == 0 { KINDS[i / 3 % 3] } else { ALL };
            let ask = Ask {
                words,
                sort: sorts[i % 3],
                kinds,
                ..Ask::text(text)
            };
            asks.push((format!("text {i} {text} {words}"), ask.clone()));
            if i % 5 == 0 {
                asks.push((
                    format!("favorite text {i} {words}"),
                    Ask {
                        view: View::Favorites,
                        ..ask.clone()
                    },
                ));
                asks.push((
                    format!("category text {i} {words}"),
                    Ask {
                        view: View::Categories,
                        ..ask
                    },
                ));
            }
        }
    }
    let mut out = serde_json::Map::new();
    let sum = |tiles: &[Tile]| {
        let all: Vec<String> = tiles
            .iter()
            .map(|t| format!("{}\t{}\t{}", t.name, t.kind, t.favorite))
            .collect();
        let all: Vec<&[u8]> = all.iter().map(|t| t.as_bytes()).collect();
        format!("{:016x}", hash(&all))
    };
    for (what, ask) in asks {
        let count = library.list(&ask);
        let mut tiles = vec![];
        // In pages, as a person scrolls, and with a jump.
        while tiles.len() < count {
            library.page(tiles.len(), 1000, &mut tiles);
        }
        let mut jump = vec![];
        library.page(count / 2, PAGE, &mut jump);
        assert_eq!(jump[..], tiles[count / 2..][..jump.len()], "{what}");
        assert_eq!(tiles.len(), count, "{what}");
        out.insert(what, json!([count, sum(&tiles)]));
    }
    // Details, and other feeds of live channels.
    let count = library.list(&Ask::all(ALL));
    let mut details = vec![];
    for i in 0..200 {
        let item = library.item(count * i / 200);
        details.push(format!(
            "{} {} {} {} {} {:?}",
            item.key.source,
            item.key.key,
            item.name,
            item.url,
            item.days,
            library.position(&item.key)
        ));
    }
    let count = library.list(&Ask::all(KINDS[0]));
    for i in 0..200 {
        let item = library.item(count * i / 200);
        details.push(library.feeds(&item).join("\t"));
    }
    let details: Vec<&[u8]> = details.iter().map(|d| d.as_bytes()).collect();
    out.insert(
        "details".into(),
        json!([details.len(), format!("{:016x}", hash(&details))]),
    );
    out.into()
}

/// How long the interface waits for each thing it asks, all in one process.
fn read(name: &str, folder: &Path) -> Value {
    let terms: Value =
        serde_json::from_slice(&std::fs::read(folder.join("terms.json")).unwrap()).unwrap();
    let words: Vec<&str> = terms["words"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| w.as_str().unwrap())
        .collect();
    let groups: Vec<&str> = terms["groups"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| w.as_str().unwrap())
        .collect();
    let mut library = open(name, folder);
    let mut out = serde_json::Map::new();
    let mut tiles: Vec<Tile> = Vec::with_capacity(PAGE);
    let first = |library: &mut Box<dyn Library>, tiles: &mut Vec<Tile>, ask: &Ask| {
        tiles.clear();
        let begun = Instant::now();
        library.list(ask);
        library.page(0, PAGE, tiles);
        begun.elapsed()
    };
    let round = |d: Duration| (d.as_nanos() as f64 / 100.0).round() / 10.0;
    // What is only slow once.
    let time = first(&mut library, &mut tiles, &Ask::all(ALL));
    out.insert("first list".into(), json!(round(time)));
    out.insert("memory at rest".into(), memory());
    let time = first(&mut library, &mut tiles, &Ask::text("e"));
    out.insert("first search".into(), json!(round(time)));
    let time = first(
        &mut library,
        &mut tiles,
        &Ask {
            sort: Sort::Up,
            ..Ask::all(ALL)
        },
    );
    out.insert("first by name".into(), json!(round(time)));
    out.insert("memory after a search".into(), memory());

    let mut lists: Vec<(&str, Vec<Ask>)> = vec![
        ("list of a kind", KINDS.map(Ask::all).to_vec()),
        ("list of all", vec![Ask::all(ALL)]),
        (
            "list by name",
            vec![
                Ask {
                    sort: Sort::Up,
                    ..Ask::all(ALL)
                },
                Ask {
                    sort: Sort::Down,
                    ..Ask::all(KINDS[1])
                },
            ],
        ),
        ("categories", vec![Ask::view(View::Categories)]),
        (
            "a category",
            groups
                .iter()
                .map(|g| Ask {
                    group: Some(g.to_string()),
                    ..Ask::all(ALL)
                })
                .collect(),
        ),
        ("favorites", vec![Ask::view(View::Favorites)]),
        ("history", vec![Ask::view(View::History)]),
        (
            "hidden",
            vec![Ask {
                hidden: true,
                ..Ask::all(ALL)
            }],
        ),
    ];
    // Letter by letter, as it is typed.
    let typed = |from: usize, to: usize| -> Vec<Ask> {
        words
            .iter()
            .flat_map(|w| (from..=w.len().min(to)).map(|n| Ask::text(&w[..n])))
            .collect()
    };
    lists.push(("search, 1 letter", typed(1, 1)));
    lists.push(("search, 2 letters", typed(2, 2)));
    lists.push(("search, 3 or more", typed(3, 99)));
    let two = |w: &[&str]| Ask {
        words: true,
        ..Ask::text(&format!("{} {}", &w[0][..3], &w[1][..2]))
    };
    lists.push(("search, two words", words.windows(2).map(two).collect()));
    lists.push((
        "search, by name",
        words
            .iter()
            .map(|w| Ask {
                sort: Sort::Up,
                ..Ask::text(&w[..3])
            })
            .collect(),
    ));
    lists.push(("search, nothing found", vec![Ask::text("zzzzz")]));
    for (what, asks) in lists {
        let rounds = 300usize.div_ceil(asks.len()).max(5);
        let mut times = vec![];
        for _ in 0..rounds {
            times.extend(asks.iter().map(|ask| first(&mut library, &mut tiles, ask)));
        }
        out.insert(what.into(), spread(times));
    }
    let count = library.list(&Ask::all(ALL));
    let mut times = vec![];
    for page in 0..(count / PAGE).min(600) {
        tiles.clear();
        let begun = Instant::now();
        library.page(page * PAGE, PAGE, &mut tiles);
        times.push(begun.elapsed());
    }
    out.insert("scroll, a page".into(), spread(times));
    let mut times = vec![];
    for i in 0..600usize {
        tiles.clear();
        let begun = Instant::now();
        library.page(i * 7919 * PAGE % count, PAGE, &mut tiles);
        times.push(begun.elapsed());
    }
    out.insert("scroll, a jump".into(), spread(times));
    let (mut times, mut others) = (vec![], vec![]);
    let count = library.list(&Ask::all(KINDS[0]));
    for i in 0..300 {
        library.page(count * i / 300, PAGE, &mut tiles);
        let begun = Instant::now();
        let item = library.item(count * i / 300);
        times.push(begun.elapsed());
        let begun = Instant::now();
        library.feeds(&item);
        others.push(begun.elapsed());
    }
    out.insert("open an entry".into(), spread(times));
    out.insert("other feeds".into(), spread(others));
    out.insert("memory at the end".into(), memory());
    out.into()
}

/// What the person does: how long the interface waits, and until it is
/// written.
fn write(name: &str, folder: &Path, times: usize) -> Value {
    let mut library = open(name, folder);
    let mut out = serde_json::Map::new();
    let count = library.list(&Ask::all(KINDS[1]));
    let items: Vec<Item> = (0..times).map(|i| library.item(i * 6151 % count)).collect();
    type Act = fn(&mut dyn Library, &Item, usize);
    let acts: [(&str, Act); 5] = [
        ("position", |l, item, i| l.set_position(item, i as i64)),
        ("same position", |l, item, i| l.set_position(item, i as i64)),
        ("favorite", |l, item, i| l.favorite(item, i % 2 == 0)),
        ("watched", |l, item, _| l.watched(item)),
        ("hide", |l, item, i| l.hide(item, i % 2 == 0)),
    ];
    for (what, act) in acts {
        library.tidy();
        let before = written();
        let (mut waits, mut done) = (vec![], vec![]);
        for (i, item) in items.iter().enumerate() {
            // One film that runs, or another entry each time.
            let item = if what == "same position" {
                &items[0]
            } else {
                item
            };
            let begun = Instant::now();
            act(&mut *library, item, i);
            waits.push(begun.elapsed());
            library.settle();
            done.push(begun.elapsed());
        }
        library.tidy();
        let bytes = (written() - before) / times as i64;
        out.insert(
            what.into(),
            json!({ "interface": spread(waits), "written": spread(done), "bytes": bytes }),
        );
    }
    let count = library.list(&Ask::view(View::Categories));
    let mut tiles = vec![];
    library.page(0, count, &mut tiles);
    let before = written();
    let mut waits = vec![];
    let changed = tiles.len().min(20);
    for tile in &tiles[..changed] {
        for on in [true, false] {
            let begun = Instant::now();
            library.hide_group(&tile.name, on);
            waits.push(begun.elapsed());
        }
    }
    library.settle();
    library.tidy();
    out.insert(
        "hide a category".into(),
        json!({ "interface": spread(waits), "bytes": (written() - before) / 2 / changed as i64 }),
    );
    drop(library);
    out.insert("files".into(), sizes(folder));
    out.into()
}

/// New lists: those of another folder, or the same with `change` of a
/// thousand entries changed.
fn newer(from: &str, change: &str) -> Vec<List> {
    match change.parse() {
        Ok(part) => Data::new(from).next(part),
        Err(_) => Data::new(change).lists,
    }
}

fn refresh(name: &str, folder: &Path, from: &str, change: &str) -> Value {
    let lists = newer(from, change);
    let mut library = open(name, folder);
    let mut tiles = vec![];
    library.list(&Ask::all(ALL));
    library.page(0, PAGE, &mut tiles);
    let before = written();
    let begun = Instant::now();
    let work = library.work();
    let done = work(&lists);
    let away = ms(begun);
    let begun = Instant::now();
    library.apply(done);
    library.list(&Ask::all(ALL));
    library.page(0, PAGE, &mut tiles);
    let here = ms(begun);
    library.settle();
    let written = written() - before;
    library.tidy();
    drop(library);
    json!({ "worker_ms": away, "interface_ms": here, "written": written, "files": sizes(folder) })
}

/// A person who types and a film that runs, alone and while lists are
/// imported one after the other.
fn crowd(name: &str, folder: &Path, from: &str, change: &str) -> Value {
    let lists = [newer(from, change), Data::new(from).lists];
    let terms: Value =
        serde_json::from_slice(&std::fs::read(folder.join("terms.json")).unwrap()).unwrap();
    let words: Vec<&str> = terms["words"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| w.as_str().unwrap())
        .collect();
    let mut library = open(name, folder);
    let count = library.list(&Ask::all(KINDS[1]));
    let items: Vec<Item> = (0..500).map(|i| library.item(i * 6151 % count)).collect();
    let mut tiles = vec![];
    let mut out = serde_json::Map::new();
    const IMPORTS: usize = 20;
    for busy in [false, true] {
        let (mut reads, mut writes, mut settled) = (vec![], vec![], vec![]);
        let (mut away, mut here) = (vec![], vec![]);
        let begun = Instant::now();
        std::thread::scope(|scope| {
            let (send, get) = std::sync::mpsc::channel();
            let start = |library: &dyn Library, i: usize| {
                let (work, send, lists) = (library.work(), send.clone(), &lists[i % 2]);
                scope.spawn(move || {
                    let begun = Instant::now();
                    let done = work(lists);
                    let _ = send.send((done, begun.elapsed()));
                });
            };
            if busy {
                start(&*library, 0);
            }
            for i in 0.. {
                tiles.clear();
                let word = words[i % words.len()];
                let begun = Instant::now();
                library.list(&Ask::text(&word[..1 + i % word.len()]));
                library.page(0, PAGE, &mut tiles);
                reads.push(begun.elapsed());
                let begun = Instant::now();
                library.set_position(&items[i % items.len()], i as i64);
                writes.push(begun.elapsed());
                library.settle();
                settled.push(begun.elapsed());
                std::thread::sleep(Duration::from_millis(1));
                if let Ok((done, time)) = get.try_recv() {
                    away.push(time);
                    let begun = Instant::now();
                    library.apply(done);
                    library.list(&Ask::all(ALL));
                    library.page(0, PAGE, &mut tiles);
                    here.push(begun.elapsed());
                    if away.len() < IMPORTS {
                        start(&*library, away.len());
                    }
                }
                if if busy {
                    away.len() == IMPORTS
                } else {
                    i == 300
                } {
                    break;
                }
            }
        });
        let mut all = json!({
            "rounds": reads.len(), "seconds": begun.elapsed().as_secs_f64(),
            "search": spread(reads), "position": spread(writes), "position written": spread(settled),
        });
        if busy {
            all["import"] = spread(away);
            all["new lists shown"] = spread(here);
        }
        out.insert(if busy { "during imports" } else { "alone" }.into(), all);
    }
    out.into()
}

/// Films whose position [`hammer`] writes.
const FILMS: usize = 40;

/// Writes positions one after the other, tells of each once it is written,
/// and imports lists meanwhile, until somebody ends it.
fn hammer(name: &str, folder: &Path, from: &str, change: &str) -> Value {
    use std::io::Write;
    let lists = [newer(from, change), Data::new(from).lists];
    let mut library = open(name, folder);
    library.list(&Ask::all(KINDS[1]));
    let films: Vec<Item> = (0..FILMS).map(|i| library.item(i)).collect();
    let mut out = std::io::stdout();
    let (send, get) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        let mut imports = 0;
        for i in 1..usize::MAX {
            if imports == 0
                || get.try_recv().is_ok_and(|done| {
                    library.apply(done);
                    true
                })
            {
                let (work, send, lists) = (library.work(), send.clone(), &lists[imports % 2]);
                imports += 1;
                scope.spawn(move || drop(send.send(work(lists))));
            }
            library.set_position(&films[i % FILMS], i as i64);
            if library.settle() {
                let _ = out.write_all(format!("{i}\n").as_bytes());
                let _ = out.flush();
            }
            if i % 50 == 0 {
                library.tidy();
            }
        }
    });
    Value::Null
}

/// Has the app take over the database of brenTV 1.0, as its first start does.
fn takeover(folder: &Path) -> Value {
    brentv::jobs::begin();
    let begun = Instant::now();
    let mut store = brentv::store::Store::open(folder);
    if let Some(why) = &store.broken {
        return json!({ "broken": why });
    }
    store.save();
    brentv::jobs::finish();
    eprintln!("{:.1} ms", ms(begun));
    let mut marks: Vec<String> = store
        .state
        .marks
        .iter()
        .map(|m| json!(m).to_string())
        .collect();
    marks.sort();
    // Lists and episodes, as they are on the disk.
    let mut files = vec![];
    let mut look = vec![folder.to_path_buf()];
    while let Some(folder) = look.pop() {
        for file in std::fs::read_dir(folder).unwrap().flatten() {
            let (path, name) = (file.path(), file.file_name());
            match name.to_string_lossy() {
                _ if path.is_dir() => look.push(path),
                n if n.starts_with("state.") || n.starts_with("db_rust.sqlite-") => {}
                n => files.push(format!(
                    "{n} {:016x}",
                    hash(&[&std::fs::read(&path).unwrap()])
                )),
            }
        }
    }
    files.sort();
    let state = json!(store.state).to_string();
    let marks = format!(
        "{} {:016x}",
        marks.len(),
        hash(&[marks.join("\n").as_bytes()])
    );
    json!({ "state": format!("{:016x}", hash(&[state.as_bytes()])), "marks": marks, "files": files })
}

/// All there is, in a few numbers, and what is wrong with it.
fn examine(name: &str, folder: &Path) -> Value {
    let mut library = open(name, folder);
    let mut lists = vec![];
    for kinds in KINDS {
        let count = library.list(&Ask::all(kinds));
        let mut tiles = vec![];
        library.page(0, count, &mut tiles);
        let mut all: Vec<String> = tiles.into_iter().map(|t| t.name).collect();
        for i in (0..count).step_by(count / 50 + 1) {
            let item = library.item(i);
            all.push(format!("{} {} {}", item.key.key, item.url, item.days));
        }
        let all: Vec<&[u8]> = all.iter().map(|t| t.as_bytes()).collect();
        lists.push(format!("{count} {:016x}", hash(&all)));
    }
    library.list(&Ask::text("the"));
    let favorites = library.list(&Ask::view(View::Favorites));
    let count = library.list(&Ask::all(KINDS[1]));
    // The same ones whatever became of the list.
    let known = std::fs::read(folder.join("films.json"));
    let films: Vec<Key> = match known {
        Ok(known) => serde_json::from_slice(&known).unwrap(),
        Err(_) => {
            let films = (0..FILMS.min(count)).map(|i| library.item(i).key).collect();
            std::fs::write(folder.join("films.json"), json!(films).to_string()).unwrap();
            films
        }
    };
    let positions: Vec<_> = films.iter().map(|f| library.position(f)).collect();
    // Those of the films apart, which `hammer` changes.
    let mut marks = library.marks();
    marks.retain(|m| !films.iter().any(|f| m.contains(&json!(f.key).to_string())));
    marks.sort();
    let marks = format!(
        "{} {:016x}",
        marks.len(),
        hash(&[marks.join("\n").as_bytes()])
    );
    json!({
        "lists": lists, "favorites": favorites, "positions": positions, "marks": marks,
        "faults": library.faults()
    })
}
