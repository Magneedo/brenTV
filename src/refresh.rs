//! Fetches what a source has and makes the files of the catalog from it.
//! This runs on its own thread; [`crate::store::Store::apply`] takes the
//! result. A kind that fails keeps the list it has.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::Instant;

use anyhow::{Result, anyhow, bail};
use memchr::{memchr2, memmem};
use serde_json::Value;

use crate::catalog::{Builder, Row, playlist_id};
use crate::kind::{LIVE, MOVIE, SERIES};
use crate::net::{self, Request};
use crate::state::{Episode, KindStats, NO_SEASON, Rule, Source, SourceKind, Stats};
use crate::store::Show;
use crate::util::{digits, explain, hash, now, with_query};
use crate::{address, alike};

/// Names of categories and how many entries are in each, where that is known.
type Counted = Vec<(String, Option<u32>)>;

/// What an import brought.
pub struct Refresh {
    /// The source as it was when it was asked.
    pub source: Source,
    pub stats: Stats,
    /// New lists, still under other names.
    pub files: [Option<PathBuf>; 3],
    pub categories: [Option<Counted>; 3],
    /// The guide a playlist names.
    pub guide: String,
}

impl Refresh {
    /// Removes the lists nobody took.
    pub fn discard(&self) {
        for file in self.files.iter().flatten() {
            let _ = std::fs::remove_file(file);
        }
    }
}

/// The marks of the lists the catalog has.
pub type Marks = [Option<u64>; 3];

pub fn refresh(source: Source, has: Marks, folder: &Path) -> Refresh {
    let started = Instant::now();
    let secrets = source.secrets().map(String::from);
    let secrets = [&secrets[0][..], &secrets[1]];
    let mut new = Refresh {
        stats: Stats::default(),
        files: Default::default(),
        categories: Default::default(),
        guide: String::new(),
        source,
    };
    let source = &new.source;
    let imported = match source.kind {
        SourceKind::Xtream => xtream(source, has),
        SourceKind::Link | SourceKind::File => playlist(source, has, &mut new.guide),
    };
    let stats = &mut new.stats;
    for kind in 0..3 {
        stats.kinds[kind].enabled = source.imports[kind];
    }
    match imported {
        Err(e) => {
            stats.error = Some(explain(&e, &secrets));
            for kind in stats.kinds.iter_mut().filter(|k| k.enabled) {
                kind.error = stats.error.clone();
            }
        }
        Ok(lists) => {
            let kinds = stats.kinds.iter_mut().zip(lists).enumerate().collect();
            let made = at_once(kinds, |(kind, (stats, list))| {
                let (mark, list) = match list? {
                    Ok(list) => list,
                    Err(e) => return Some((kind, Err(e))),
                };
                let Some(list) = list else {
                    let old = source.stats.as_ref().map(|s| s.kinds[kind].clone());
                    *stats = old.unwrap_or_default();
                    return None;
                };
                Some((
                    kind,
                    finish(list, mark, has[kind], stats, folder, source.id),
                ))
            });
            for (kind, made) in made.into_iter().flatten() {
                match made {
                    Ok((file, categories)) => {
                        new.files[kind] = Some(file);
                        new.categories[kind] = Some(categories);
                    }
                    Err(e) => stats.kinds[kind].error = Some(explain(&e, &secrets)),
                }
            }
            let mut on = stats.kinds.iter().filter(|k| k.enabled).peekable();
            if on.peek().is_some() && on.all(|k| k.error.is_some()) {
                stats.error = Some("All enabled media types failed".into());
            }
        }
    }
    stats.finished = now();
    stats.milliseconds = started.elapsed().as_millis() as u32;
    new
}

/// A list with a mark that tells its state; none if it is the one the catalog
/// has.
type New = (u64, Option<List>);

/// Tells whether the list of a kind is the one the catalog has.
fn is_same(source: &Source, kind: usize, has: Marks, mark: u64) -> bool {
    let good = source
        .stats
        .as_ref()
        .is_some_and(|s| s.kinds[kind].error.is_none());
    good && has[kind] == Some(mark)
}

/// To be counted up when this file makes something else of the same bytes.
const READER: u64 = 1;

fn mark(bodies: &[&[u8]], rules: &[Rule], imports: &[bool]) -> u64 {
    let mut all = vec![format!("{READER} {imports:?}")];
    for rule in rules {
        all.push(rule.only.to_string());
        all.extend(
            rule.categories
                .iter()
                .filter(|c| c.listed)
                .map(|c| c.name.clone()),
        );
    }
    let all = all.iter().map(|a| a.as_bytes());
    hash(&all.chain(bodies.iter().copied()).collect::<Vec<_>>())
}

/// Does all `work` at the same time.
fn at_once<T: Send, R: Send>(work: Vec<T>, how: impl Fn(T) -> R + Sync) -> Vec<R> {
    std::thread::scope(|s| {
        let how = &how;
        let all: Vec<_> = work.into_iter().map(|w| s.spawn(move || how(w))).collect();
        all.into_iter().map(|t| t.join().unwrap()).collect()
    })
}

/// Cuts a long list after the first byte of some of the places that look like
/// `between`, into one piece for each processor.
fn cut<'a>(mut all: &'a [u8], between: &[u8]) -> Vec<&'a [u8]> {
    let cores = std::thread::available_parallelism().map_or(1, usize::from);
    let size = (all.len() / cores + 1).max(256 << 10);
    let mut pieces = vec![];
    while let Some(at) = all.get(size..).and_then(|rest| memmem::find(rest, between)) {
        let (piece, rest) = all.split_at(size + at + 1);
        pieces.push(piece);
        all = rest;
    }
    pieces.push(all);
    pieces
}

/// A list on its way into the catalog.
#[derive(Default)]
struct List {
    builder: Builder,
    seen: HashSet<u64, Same>,
    categories: Vec<Found>,
    /// The categories by the hashes of their names.
    known: HashMap<u64, usize, Same>,
    /// Nothing the provider lists is wanted.
    unwanted: bool,
    /// Entries listed so far.
    place: u32,
    fetched: u32,
    excluded: u32,
    error: Option<anyhow::Error>,
}

struct Found {
    name: String,
    allowed: bool,
    count: u32,
}

impl List {
    fn category(&mut self, name: &str, rule: &Rule) -> usize {
        *self
            .known
            .entry(hash(&[name.as_bytes()]))
            .or_insert_with(|| {
                let allowed = rule.allows(Some(name).filter(|n| !n.is_empty()));
                self.categories.push(Found {
                    name: name.into(),
                    allowed,
                    count: 0,
                });
                self.categories.len() - 1
            })
    }

    /// Adds the piece that comes after this one, `place` entries down the
    /// list. False if both have an entry in common.
    fn append(&mut self, piece: List, place: u32, rule: &Rule) -> bool {
        if self.error.is_some() {
            return true;
        }
        let total = self.seen.len() + piece.seen.len();
        self.seen.extend(piece.seen);
        let mut numbers = vec![];
        for found in piece.categories {
            let number = self.category(&found.name, rule);
            self.categories[number].count += found.count;
            numbers.push((number, found.name));
        }
        self.builder.append(&piece.builder, place, &numbers);
        self.place += piece.place;
        self.fetched += piece.fetched;
        self.excluded += piece.excluded;
        self.error = piece.error;
        self.seen.len() == total
    }
}

/// Numbers and hashes are spread enough as they are.
#[derive(Default, Clone)]
struct Same(u64);
impl std::hash::Hasher for Same {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, _: &[u8]) {}
    fn write_u64(&mut self, n: u64) {
        self.0 = n.wrapping_mul(0x9e37_79b9_7f4a_7c15).rotate_left(26);
    }
}
impl std::hash::BuildHasher for Same {
    type Hasher = Same;
    fn build_hasher(&self) -> Same {
        Same(0)
    }
}

fn finish(
    list: List,
    mark: u64,
    has: Option<u64>,
    stats: &mut KindStats,
    folder: &Path,
    source: u32,
) -> Result<(PathBuf, Counted)> {
    stats.fetched = list.fetched;
    stats.excluded = list.excluded;
    // The one without a name is for entries without a category.
    let named: Vec<&Found> = list
        .categories
        .iter()
        .filter(|c| !c.name.is_empty())
        .collect();
    stats.categories = named.len() as u32;
    stats.categories_excluded = named.iter().filter(|c| !c.allowed).count() as u32;
    if let Some(e) = list.error {
        return Err(e);
    }
    if list.place == 0 && !list.unwanted && has.is_some() {
        bail!("Provider returned an empty list");
    }
    if list.place > 0 && list.builder.is_empty() && list.excluded == 0 {
        bail!("Provider returned no valid stream entries");
    }
    stats.imported = list.builder.len() as u32;
    std::fs::create_dir_all(folder)?;
    static COUNT: AtomicU32 = AtomicU32::new(0);
    let n = COUNT.fetch_add(1, Ordering::Relaxed);
    let file = folder.join(format!("{source}-{n}.new"));
    list.builder.write(&file, mark)?;
    let count = |c: &Found| c.allowed.then_some(c.count);
    Ok((
        file,
        named.iter().map(|c| (c.name.clone(), count(c))).collect(),
    ))
}

fn request<'a>(source: &'a Source, url: &'a str) -> Request<'a> {
    Request {
        agent: source.agent.trim(),
        ..Request::new(url)
    }
}

fn api(source: &Source, action: &str, more: &[(&str, &str)]) -> String {
    let own = [
        ("username", &source.username[..]),
        ("password", &source.password),
        ("action", action),
    ];
    with_query(&source.url, &[&own, more].concat())
}

const CATEGORIES: [&str; 3] = [
    "get_live_categories",
    "get_vod_categories",
    "get_series_categories",
];
const STREAMS: [&str; 3] = ["get_live_streams", "get_vod_streams", "get_series"];

/// Its number and name.
type Category = (String, String);

/// The categories of a kind, after the text they are from.
fn categories(source: &Source, kind: usize) -> Result<(Vec<u8>, Vec<Category>)> {
    let (_, body) = net::fetch(&request(source, &api(source, CATEGORIES[kind], &[])))?;
    let list: Vec<Value> = serde_json::from_slice(&body)
        .map_err(|_| anyhow!("The provider sent no list of categories"))?;
    let name = |c: &Value| Some(c["category_name"].as_str()?.trim().to_string());
    let all = list
        .iter()
        .map(|c| Some((text(&c["category_id"]), name(c)?)))
        .collect();
    let all: Option<_> = all;
    Ok((
        body,
        all.ok_or_else(|| anyhow!("The provider sent a category without a name"))?,
    ))
}

/// A text or whole number as text, "" for anything else.
fn text(value: &Value) -> String {
    match value {
        Value::String(s) => s.trim().into(),
        Value::Number(n) if !n.is_f64() => n.to_string(),
        _ => String::new(),
    }
}

/// Only the categories: this never asks for lists of streams.
pub fn fetch_categories(source: &Source) -> Result<[Option<Counted>; 3]> {
    let all = at_once(vec![0, 1, 2], |kind| {
        source.imports[kind].then(|| categories(source, kind))
    });
    let mut names = [None, None, None];
    for (to, found) in names.iter_mut().zip(all) {
        let found = found
            .transpose()
            .map_err(|e| anyhow!(explain(&e, &source.secrets())))?;
        *to = found.map(|f| f.1.into_iter().map(|(_, name)| (name, None)).collect());
    }
    Ok(names)
}

/// Requests to a provider at the same time.
const AT_ONCE: usize = 4;

fn xtream(source: &Source, has: Marks) -> Result<Vec<Option<Result<New>>>> {
    if source.username.is_empty() || source.password.is_empty() {
        bail!("Missing username or password");
    }
    if address::server(&source.url).is_none() {
        bail!("Invalid address");
    }
    let (free, freed) = (Mutex::new(AT_ONCE), Condvar::new());
    let fetch = |url: String| {
        let lock = || free.lock().unwrap_or_else(|e| e.into_inner());
        let mut left = lock();
        while *left == 0 {
            left = freed.wait(left).unwrap_or_else(|e| e.into_inner());
        }
        *left -= 1;
        drop(left);
        let body = net::fetch(&request(source, &url)).map(|answer| answer.1);
        *lock() += 1;
        freed.notify_one();
        body
    };
    Ok(at_once(vec![0, 1, 2], |kind| {
        source.imports[kind].then(|| {
            let rule = &source.rules[kind];
            let (list, categories) = categories(source, kind)?;
            // The whole list, or the ones of few chosen categories.
            let allowed = |c: &&(String, String)| !c.0.is_empty() && rule.allows(Some(&c.1));
            let chosen: Vec<_> = categories.iter().filter(allowed).collect();
            let ask = |more: &[(&str, &str)]| api(source, STREAMS[kind], more);
            let urls = match chosen.len() <= 20 && chosen.len() * 2 < categories.len() {
                true => chosen
                    .iter()
                    .map(|(id, _)| ask(&[("category_id", id)]))
                    .collect(),
                false => vec![ask(&[])],
            };
            let bodies = at_once(urls, fetch)
                .into_iter()
                .collect::<Result<Vec<_>>>()?;
            let bodies: Vec<&[u8]> = bodies.iter().map(|b| &b[..]).collect();
            let all = [&[&list[..]], &bodies[..]].concat();
            let mark = mark(&all, std::slice::from_ref(rule), &[]);
            if is_same(source, kind, has, mark) {
                return Ok((mark, None));
            }
            Ok((mark, Some(streams(kind, rule, &categories, &bodies)?)))
        })
    }))
}

fn streams(
    kind: usize,
    rule: &Rule,
    categories: &[(String, String)],
    bodies: &[&[u8]],
) -> Result<List> {
    let bodies = bodies
        .iter()
        .map(|b| entries(b))
        .collect::<Result<Vec<_>>>()?;
    let read = |pieces: &[&[u8]]| {
        let mut streams = Streams::new(kind, rule, categories);
        pieces
            .iter()
            .try_for_each(|piece| streams.read(piece))
            .map(|()| streams.list)
    };
    let pieces = bodies.iter().flat_map(|body| cut(body, b"},{\"")).collect();
    let mut pieces = at_once(pieces, |piece| read(&[piece])).into_iter();
    // In one go if they don't fit together: an entry can come twice, and a
    // name can look like the end of an entry.
    let joined = pieces.next().and_then(|first| {
        let mut all = first.ok()?;
        for piece in pieces {
            let place = all.place;
            if !all.append(piece.ok()?, place, rule) {
                return None;
            }
        }
        Some(all)
    });
    joined.map_or_else(|| read(&bodies), Ok)
}

/// What is between the brackets of a JSON list.
fn entries(body: &[u8]) -> Result<&[u8]> {
    // Some begin with a byte order mark.
    let body = body
        .strip_prefix(b"\xef\xbb\xbf")
        .unwrap_or(body)
        .trim_ascii();
    let Some(rest) = body.strip_prefix(b"[") else {
        bail!(NO_LIST);
    };
    rest.strip_suffix(b"]")
        .ok_or_else(|| anyhow!("The provider's list ended early"))
}

/// Reads the entries of a JSON list.
struct Streams {
    kind: usize,
    list: List,
    /// The categories by their numbers.
    numbers: HashMap<String, usize>,
    last: Option<(Vec<u8>, Option<usize>)>,
    scratch: String,
}

/// The wanted values of an entry, as they stand in the text.
#[derive(Default)]
struct Entry<'a> {
    stream: &'a [u8],
    series: &'a [u8],
    name: &'a [u8],
    category: &'a [u8],
    file: &'a [u8],
    archive: &'a [u8],
    days: &'a [u8],
}

const NO_LIST: &str = "The provider sent no list";

impl Streams {
    fn new(kind: usize, rule: &Rule, categories: &[(String, String)]) -> Streams {
        let mut list = List::default();
        // For entries without a category.
        list.category("", rule);
        let mut numbers = HashMap::new();
        for (number, name) in categories {
            numbers.insert(number.clone(), list.category(name, rule));
        }
        numbers.remove("");
        list.unwanted = !categories.is_empty() && list.categories[1..].iter().all(|c| !c.allowed);
        Streams {
            kind,
            list,
            numbers,
            last: None,
            scratch: String::new(),
        }
    }

    fn read(&mut self, all: &[u8]) -> Result<()> {
        let mut at = 0;
        while let Some(byte) = all.get(at) {
            match byte {
                b'{' => {
                    let mut entry = Entry::default();
                    let end = object(all, at, &mut entry)?;
                    at = end.ok_or_else(|| anyhow!("The provider's list ended early"))?;
                    if self.list.error.is_none() {
                        self.take(&entry);
                    }
                }
                b',' | b' ' | b'\t' | b'\r' | b'\n' => at += 1,
                _ => bail!(NO_LIST),
            }
        }
        Ok(())
    }

    fn take(&mut self, entry: &Entry) {
        let series = self.kind == SERIES as usize;
        let list = &mut self.list;
        let place = list.place;
        list.place += 1;
        let Some(id) = whole(if series { entry.series } else { entry.stream }) else {
            list.error = Some(anyhow!("Provider stream is missing its identity"));
            return;
        };
        if !list.seen.insert(id as u64) {
            return;
        }
        list.fetched += 1;
        let category = match &self.last {
            Some((raw, category)) if raw == entry.category => *category,
            _ => {
                let number = plain(entry.category);
                let category = self.numbers.get(number.trim()).copied();
                self.last = Some((entry.category.to_vec(), category));
                category
            }
        };
        let found = &mut list.categories[category.unwrap_or(0)];
        found.count += 1;
        if !found.allowed {
            list.excluded += 1;
            return;
        }
        let name = plain(entry.name);
        let name = name.trim();
        if name.is_empty() {
            list.error = Some(anyhow!("No name"));
            return;
        }
        let (quality, alike) = match self.kind == LIVE as usize {
            true => alike::describe_fast(name, &mut self.scratch),
            false => (0, 0),
        };
        let file = plain(entry.file);
        let days = match whole(entry.archive) {
            Some(1) => whole(entry.days).unwrap_or(0).clamp(0, 0x1fff) as u16,
            _ => 0,
        };
        list.builder.add(&Row {
            id: id as u64,
            place,
            name,
            group: category.map(|c| (c, &list.categories[c].name[..])),
            link: match file.trim() {
                _ if series => "",
                "" => "ts",
                file => file,
            },
            alike,
            quality,
            days,
            ..Default::default()
        });
    }
}

/// Reads the object at `at`; nothing if it goes on after `all`.
fn object<'a>(all: &'a [u8], mut at: usize, entry: &mut Entry<'a>) -> Result<Option<usize>> {
    let space = |at: &mut usize| {
        while all.get(*at).is_some_and(u8::is_ascii_whitespace) {
            *at += 1;
        }
        all.get(*at).copied()
    };
    at += 1;
    loop {
        match space(&mut at) {
            None => return Ok(None),
            Some(b'}') => return Ok(Some(at + 1)),
            Some(b',') => at += 1,
            Some(b'"') => {
                let Some(end) = string(all, at) else {
                    return Ok(None);
                };
                let key = &all[at + 1..end - 1];
                at = end;
                match space(&mut at) {
                    None => return Ok(None),
                    Some(b':') => at += 1,
                    Some(_) => bail!("The provider's list is damaged"),
                }
                space(&mut at);
                let Some(end) = value(all, at) else {
                    return Ok(None);
                };
                let to = match key {
                    b"stream_id" => Some(&mut entry.stream),
                    b"series_id" => Some(&mut entry.series),
                    b"name" => Some(&mut entry.name),
                    b"category_id" => Some(&mut entry.category),
                    b"container_extension" => Some(&mut entry.file),
                    b"tv_archive" => Some(&mut entry.archive),
                    b"tv_archive_duration" => Some(&mut entry.days),
                    _ => None,
                };
                if let Some(to) = to {
                    *to = &all[at..end];
                }
                at = end;
            }
            Some(_) => bail!("The provider's list is damaged"),
        }
    }
}

/// The end of the text whose quote is at `at`.
fn string(all: &[u8], at: usize) -> Option<usize> {
    let mut at = at + 1;
    loop {
        // Most are short.
        let near = all[at.min(all.len())..]
            .iter()
            .take(16)
            .position(|b| matches!(b, b'"' | b'\\'));
        at += near.or_else(|| memchr2(b'"', b'\\', all.get(at..)?))?;
        match all[at] {
            b'"' => return Some(at + 1),
            _ => at += 2,
        }
    }
}

/// The end of the value at `at`; nothing if it could go on.
fn value(all: &[u8], mut at: usize) -> Option<usize> {
    let mut depth = 0;
    loop {
        match all.get(at)? {
            b'"' => at = string(all, at)?,
            b'{' | b'[' => {
                depth += 1;
                at += 1;
            }
            b'}' | b']' if depth > 0 => {
                depth -= 1;
                at += 1;
            }
            b'}' | b']' | b',' if depth == 0 => return Some(at),
            _ => at += 1,
        }
        if depth == 0 && matches!(all[at - 1], b'"' | b'}' | b']') {
            return Some(at);
        }
    }
}

/// The text a value stands for; "" for null, lists and objects.
fn plain(raw: &[u8]) -> std::borrow::Cow<'_, str> {
    match raw {
        [b'"', text @ .., b'"'] if !text.contains(&b'\\') => String::from_utf8_lossy(text),
        [b'"', ..] => serde_json::from_slice::<String>(raw)
            .unwrap_or_default()
            .into(),
        [b'-' | b'0'..=b'9', ..] => String::from_utf8_lossy(raw),
        _ => "".into(),
    }
}

/// A whole number, also one written as text.
fn whole(raw: &[u8]) -> Option<i64> {
    let text = match raw {
        [b'"', text @ .., b'"'] => text,
        _ => raw,
    }
    .trim_ascii();
    match text {
        [b'-', rest @ ..] => digits(rest).map(|n| -n),
        _ => digits(text),
    }
}

const VIDEOS: [&str; 6] = [".mp4", ".mkv", ".avi", ".m4v", ".mov", ".webm"];

/// What a playlist's address leads to.
pub fn kind_of(url: &str) -> u8 {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    let mut movie = false;
    for step in path.split('/') {
        if step.eq_ignore_ascii_case("series") {
            return SERIES;
        }
        movie |= step.eq_ignore_ascii_case("movie");
    }
    let ends = |v: &&str| {
        let end = path
            .len()
            .checked_sub(v.len())
            .and_then(|at| path.get(at..));
        end.is_some_and(|e| e.eq_ignore_ascii_case(v))
    };
    if movie || VIDEOS.iter().any(ends) {
        MOVIE
    } else {
        LIVE
    }
}

/// Reads a playlist line by line.
struct Lines<'a> {
    source: &'a Source,
    lists: [List; 3],
    /// The line with the name, before the one with the address, or empty.
    info: String,
    headers: [String; 3],
    /// Entries so far, of all kinds.
    place: u32,
    playlist: bool,
    guide: String,
    scratch: String,
}

const NO_URL: &str = "Playlist entry has no URL";

fn begins(line: &str, tag: &str) -> bool {
    line.as_bytes()
        .get(..tag.len())
        .is_some_and(|b| b.eq_ignore_ascii_case(tag.as_bytes()))
}

fn attribute<'a>(line: &'a str, name: &str) -> &'a str {
    let Some(at) = memchr::memmem::find(line.as_bytes(), name.as_bytes()) else {
        return "";
    };
    let rest = &line[at + name.len()..];
    rest.split_once('"').map_or("", |(value, _)| value)
}

impl<'a> Lines<'a> {
    fn read(source: &'a Source, all: &[u8]) -> Result<Lines<'a>> {
        let mut lines = Lines {
            source,
            lists: Default::default(),
            info: String::new(),
            headers: Default::default(),
            place: 0,
            playlist: false,
            guide: String::new(),
            scratch: String::new(),
        };
        let mut all = all;
        while !all.is_empty() {
            let end = memchr::memchr(b'\n', all).unwrap_or(all.len());
            lines.line(&String::from_utf8_lossy(&all[..end]))?;
            all = all.get(end + 1..).unwrap_or(&[]);
        }
        if !lines.info.is_empty() {
            bail!(NO_URL);
        }
        Ok(lines)
    }

    /// Adds the piece after this one, see [`List::append`].
    fn append(&mut self, piece: Lines) -> bool {
        let mut apart = true;
        for (kind, list) in piece.lists.into_iter().enumerate() {
            apart &= self.lists[kind].append(list, self.place, &self.source.rules[kind]);
        }
        self.place += piece.place;
        self.playlist |= piece.playlist;
        if self.guide.is_empty() {
            self.guide = piece.guide;
        }
        apart
    }

    fn line(&mut self, line: &str) -> Result<()> {
        let line = line.trim_start_matches('\u{feff}').trim();
        if !line.starts_with('#') {
            if !line.is_empty() && !self.info.is_empty() {
                let mut info = std::mem::take(&mut self.info);
                self.entry(&info, line);
                info.clear();
                self.info = info;
            }
            return Ok(());
        }
        if begins(line, "#EXTINF") {
            self.playlist = true;
            if !self.info.is_empty() {
                bail!(NO_URL);
            }
            self.info.push_str(line);
            self.headers.iter_mut().for_each(String::clear);
        } else if begins(line, "#EXTVLCOPT") {
            let names = ["http-referrer=", "http-user-agent=", "http-origin="];
            for (header, name) in self.headers.iter_mut().zip(names) {
                if let Some((_, value)) = line.split_once(name).filter(|v| !v.1.trim().is_empty()) {
                    *header = value.replace('\t', " ");
                    break;
                }
            }
        } else if begins(line, "#EXTM3U") {
            self.playlist = true;
            if self.guide.is_empty() {
                // "x-tvg-url" ends in the same letters.
                let (a, b) = (attribute(line, "url-tvg=\""), attribute(line, "tvg-url=\""));
                let guide = if a.is_empty() { b } else { a };
                // Only a list of this machine may name a file of it.
                if self.source.kind == SourceKind::File || address::origin(guide).is_some() {
                    self.guide = guide.into();
                }
            }
        }
        Ok(())
    }

    fn entry(&mut self, info: &str, url: &str) {
        let place = self.place;
        self.place += 1;
        let kind = kind_of(url) as usize;
        if !self.source.imports[kind] {
            return;
        }
        let guide = attribute(info, "tvg-id=\"");
        let after = info.split_once(',').map_or("", |(_, name)| name);
        let names = [
            attribute(info, "tvg-name=\""),
            after.split('\t').next().unwrap_or(""),
            guide,
        ];
        let list = &mut self.lists[kind];
        let Some(name) = names.iter().map(|n| n.trim()).find(|n| !n.is_empty()) else {
            list.error = Some(anyhow!("An entry has neither a name nor a number"));
            return;
        };
        let id = playlist_id(url, name);
        list.place += 1;
        if !list.seen.insert(id) {
            return;
        }
        list.fetched += 1;
        let group = Some(attribute(info, "group-title=\"").trim()).filter(|g| !g.is_empty());
        let rule = &self.source.rules[kind];
        let group = group.map(|name| {
            let at = list.category(name, rule);
            list.categories[at].count += 1;
            (at, name)
        });
        let allowed =
            group.map_or_else(|| rule.allows(None), |(at, _)| list.categories[at].allowed);
        if !allowed {
            list.excluded += 1;
            return;
        }
        let (quality, alike) = match kind == LIVE as usize {
            true => alike::describe_fast(name, &mut self.scratch),
            false => (0, 0),
        };
        let headers = match self.headers.iter().all(String::is_empty) {
            true => String::new(),
            false => self.headers.join("\t"),
        };
        list.builder.add(&Row {
            id,
            place,
            name,
            group,
            link: url,
            guide: if guide.len() <= 512 { guide } else { "" },
            headers: &headers,
            alike,
            quality,
            days: 0,
        });
    }
}

fn playlist(source: &Source, has: Marks, guide: &mut String) -> Result<Vec<Option<Result<New>>>> {
    let body = match source.kind {
        SourceKind::File => {
            std::fs::read(&source.url).map_err(|e| anyhow!("Failed to open the playlist: {e}"))?
        }
        _ => net::fetch(&request(source, &source.url))?.1,
    };
    let mark = mark(&[&body], &source.rules, &source.imports);
    if (0..3).all(|k| !source.imports[k] || is_same(source, k, has, mark)) {
        return Ok(source
            .imports
            .map(|on| on.then_some(Ok((mark, None))))
            .into());
    }
    let mut pieces = at_once(cut(&body, b"\n#EXTINF"), |p| Lines::read(source, p)).into_iter();
    // In one go if an entry comes twice.
    let joined = pieces.next().and_then(|first| {
        let mut all = first.ok()?;
        pieces
            .all(|piece| piece.is_ok_and(|p| all.append(p)))
            .then_some(all)
    });
    let lines = joined.map_or_else(|| Lines::read(source, &body), Ok)?;
    if !lines.playlist {
        bail!("Not an M3U playlist");
    }
    *guide = lines.guide;
    let lists = lines.lists.into_iter().zip(source.imports);
    Ok(lists
        .map(|(list, on)| on.then_some(Ok((mark, Some(list)))))
        .collect())
}

/// Asks the provider for the episodes of a series. `old` is what is known of
/// them.
pub fn show(source: &Source, series: i64, name: &str, old: Option<Show>) -> Result<Show> {
    let id = series.to_string();
    let url = api(source, "get_series_info", &[("series_id", &id)]);
    let failed = |_| anyhow!("Series request failed");
    let body = net::fetch(&request(source, &url)).map_err(failed)?.1;
    let info: Value =
        serde_json::from_slice(&body).map_err(|_| anyhow!("Series request failed"))?;
    let mut episodes = read_episodes(&info, series)?;
    // An entry without its number could be any of the old ones, so all of
    // them stay; so do those that are only listed badly now.
    if let Some(old) = old {
        let known: HashSet<i64> = episodes.found.iter().map(|e| e.id).collect();
        let stays = |e: &Episode| {
            !known.contains(&e.id) && (episodes.vague || episodes.bad.contains(&e.id))
        };
        episodes
            .found
            .extend(old.episodes.into_iter().filter(stays));
    }
    let mut all = episodes.found;
    all.sort_by(|a, b| (a.season, a.number, &a.name).cmp(&(b.season, b.number, &b.name)));
    Ok(Show {
        source: source.id,
        series,
        name: name.into(),
        fetched: now(),
        episodes: all,
    })
}

struct Episodes {
    found: Vec<Episode>,
    /// Listed, but not so that they could be played.
    bad: HashSet<i64>,
    vague: bool,
}

fn read_episodes(info: &Value, series: i64) -> Result<Episodes> {
    // Under the numbers of the seasons, or as plain lists.
    let mut lists: Vec<(Option<i64>, &Value)> = match &info["episodes"] {
        Value::Object(seasons) => seasons
            .iter()
            .map(|(n, l)| (n.trim().parse().ok(), l))
            .collect(),
        Value::Array(seasons) => seasons.iter().map(|l| (None, l)).collect(),
        _ => bail!("Series request failed"),
    };
    lists.sort_by_key(|l| l.0);
    let number = |v: &Value| text(v).parse::<i64>().ok();
    let mut all: Vec<&Value> = lists
        .iter()
        .filter_map(|l| l.1.as_array())
        .flatten()
        .collect();
    all.sort_by_cached_key(|e| {
        (
            number(&e["season"]),
            number(&e["episode_num"]),
            text(&e["id"]),
        )
    });
    let (mut found, mut known) = (vec![], HashSet::new());
    let (mut bad, mut vague) = (HashSet::new(), false);
    for e in all {
        let Some(id) = digits(text(&e["id"]).as_bytes()).filter(|id| *id > 0) else {
            vague = true;
            continue;
        };
        let file = text(&e["container_extension"]);
        if file.is_empty() || file.len() > 10 || !file.bytes().all(|b| b.is_ascii_alphanumeric()) {
            bad.insert(id);
            continue;
        }
        if known.insert(id) {
            let number_here = number(&e["episode_num"]);
            let name = match (text(&e["title"]), number_here) {
                (title, _) if !title.is_empty() => title,
                (_, Some(n)) => format!("Episode {n}"),
                _ => "Episode".into(),
            };
            found.push(Episode {
                series,
                id,
                name,
                season: number(&e["season"]).unwrap_or(NO_SEASON),
                number: number_here,
                file,
            });
        }
    }
    if found.is_empty() {
        bail!("The provider listed no playable episodes for this series");
    }
    Ok(Episodes { found, bad, vague })
}
