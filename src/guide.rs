//! What is on: from the provider's own guide, or from an XMLTV document for
//! playlists. Asked for when it is shown, and kept in memory only.

use std::collections::HashMap;
use std::io::Read;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, anyhow, bail};
use memchr::memchr;
use serde_json::Value;

use crate::address;
use crate::net::{self, Request};
use crate::state::Source;
use crate::util::{clock_of, digits, encode, from_base64, millis, now, seconds, with_query};

const DAY: i64 = 86_400;

#[derive(Clone, PartialEq, Debug)]
pub struct Programme {
    pub title: String,
    pub start: i64,
    pub stop: i64,
    /// The provider still has it.
    pub archived: bool,
}

/// Where the guide of a channel is.
#[derive(Clone)]
pub enum Place {
    /// The provider, and the channel's number there.
    Provider(Box<Source>, i64),
    /// An XMLTV document, and the channel's name in it.
    Document(Box<Source>, String),
}

#[derive(Clone, Default)]
pub struct NowNext {
    /// Whether there is a guide at all.
    pub supported: bool,
    pub now: Option<Programme>,
    pub next: Option<Programme>,
}

fn around(all: &[Programme], at: i64) -> NowNext {
    let running = all.iter().filter(|p| p.start <= at && at < p.stop);
    NowNext {
        supported: true,
        now: running.max_by_key(|p| p.start).cloned(),
        next: all.iter().find(|p| p.start > at).cloned(),
    }
}

pub fn now_next(place: &Place) -> Result<NowNext> {
    let all = match place {
        Place::Provider(source, id) => listings(&ask(source, *id, false)?, 64)?,
        Place::Document(source, id) => document(source)?.get(id).cloned().unwrap_or_default(),
    };
    Ok(around(&all, now()))
}

/// All programmes the guide tells of, days back and ahead.
pub fn schedule(place: &Place) -> Result<Vec<Programme>> {
    match place {
        Place::Provider(source, id) => listings(&ask(source, *id, true)?, 8192),
        Place::Document(source, id) => Ok(document(source)?.get(id).cloned().unwrap_or_default()),
    }
}

fn ask(source: &Source, id: i64, all: bool) -> Result<Value> {
    let action = if all {
        "get_simple_data_table"
    } else {
        "get_short_epg"
    };
    let id = id.to_string();
    let url = with_query(
        &source.url,
        &[
            ("username", &source.username),
            ("password", &source.password),
            ("action", action),
            ("stream_id", &id),
            ("limit", "4"),
        ],
    );
    let request = Request {
        agent: source.agent.trim(),
        connect: 2,
        total: if all { 8 } else { 5 },
        limit: if all { 4 << 20 } else { 256 << 10 },
        redirects: 3,
        ..Request::new(&url)
    };
    let (_, body) = net::fetch(&request).context("The guide could not be loaded")?;
    serde_json::from_slice(&body).map_err(|_| anyhow!("The provider's guide cannot be read"))
}

fn time(value: &Value) -> Option<i64> {
    match value {
        Value::Number(n) => n.as_i64().filter(|n| *n >= 0),
        Value::String(s) => digits(s.as_bytes()),
        _ => None,
    }
    .filter(|n| *n < 253_402_300_800)
}

fn listings(answer: &Value, limit: usize) -> Result<Vec<Programme>> {
    if answer.get("error").is_some() || answer["user_info"]["auth"] == 0 {
        bail!("The provider sent no guide");
    }
    let rows = answer["epg_listings"]
        .as_array()
        .filter(|rows| rows.len() <= limit);
    let mut all = vec![];
    for row in rows.ok_or_else(|| anyhow!("The provider's guide cannot be read"))? {
        let times = (time(&row["start_timestamp"]), time(&row["stop_timestamp"]));
        let title = row["title"].as_str().map(title).filter(|t| !t.is_empty());
        let ((Some(start), Some(stop)), Some(title)) = (times, title) else {
            bail!("The provider's guide cannot be read");
        };
        if stop <= start {
            bail!("The provider's guide cannot be read");
        }
        let archived = archived(row, start).is_some();
        all.push(Programme {
            title,
            start,
            stop,
            archived,
        });
    }
    tidy(&mut all);
    Ok(all)
}

fn tidy(all: &mut Vec<Programme>) {
    all.sort_by(|a, b| (a.start, a.stop, &a.title).cmp(&(b.start, b.stop, &b.title)));
    all.dedup();
}

/// Titles come in base64, or as they are.
fn title(raw: &str) -> String {
    let text = from_base64(raw).filter(|_| raw.len().is_multiple_of(4));
    let text = text.and_then(|bytes| String::from_utf8(bytes).ok());
    let odd = |t: &String| t.chars().any(|c| c.is_control() && !c.is_whitespace());
    match text.filter(|t| !odd(t)).map(|t| normal(&t)) {
        Some(text) if !text.is_empty() => text,
        _ => normal(raw),
    }
}

/// One line of at most 256 characters.
fn normal(text: &str) -> String {
    let words = text.split(|c: char| c.is_whitespace() || c.is_control());
    let all = words
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    all.chars().take(256).collect::<String>().trim_end().into()
}

/// When a programme began by the clock of the provider, if it still has it.
/// Seconds as in 1970 in Greenwich.
fn archived(row: &Value, start: i64) -> Option<i64> {
    let kept = match &row["has_archive"] {
        Value::Null => row.get("has_archive").is_none(),
        Value::Bool(yes) => *yes,
        Value::Number(n) => n.as_u64() == Some(1),
        Value::String(s) => s == "1",
        _ => false,
    };
    let text = row["start"].as_str().filter(|_| kept)?;
    let parts: Vec<i64> = text
        .split(['-', ' ', ':'])
        .map(|p| digits(p.as_bytes()))
        .collect::<Option<_>>()?;
    let [year, month, day, h, m, s] = parts[..] else {
        return None;
    };
    seconds(year, month, day, h, m, s).filter(|t| (t - start).abs() <= 18 * 3600)
}

/// Whether a programme of a channel with an archive of `days` can be played.
pub fn can_catch_up(p: &Programme, days: u16, now: i64) -> bool {
    p.archived
        && days > 0
        && p.stop <= now
        && p.start >= now - i64::from(days) * DAY
        && p.stop - p.start <= DAY
}

/// The address of a programme in the provider's archive.
pub fn catch_up(source: &Source, id: i64, p: &Programme) -> Result<String> {
    let answer = ask(source, id, true)?;
    let rows = answer["epg_listings"]
        .as_array()
        .map_or(&[][..], |rows| rows);
    let same = |row: &&Value| {
        time(&row["start_timestamp"]) == Some(p.start)
            && time(&row["stop_timestamp"]) == Some(p.stop)
    };
    let begun = rows
        .iter()
        .find(same)
        .and_then(|row| archived(row, p.start));
    let begun = begun.ok_or_else(|| anyhow!("The provider doesn't have the program any more"))?;
    Ok(archive_address(source, id, p, begun))
}

fn archive_address(source: &Source, id: i64, p: &Programme, begun: i64) -> String {
    let base = source.url.split(['?', '#']).next().unwrap_or("");
    let mut url = base
        .rsplit_once('/')
        .map_or(base, |(folder, _)| folder)
        .to_string();
    // Dates are in minutes; the seconds they leave out come on top.
    let minutes = (p.stop - p.start + begun.rem_euclid(60) + 59) / 60;
    let d = clock_of(begun);
    let date = format!(
        "{}-{:02}-{:02}:{:02}-{:02}",
        d.year, d.month, d.day, d.hour, d.minute
    );
    url.push_str("/timeshift/");
    encode(&mut url, &source.username);
    url.push('/');
    encode(&mut url, &source.password);
    url.push_str(&format!("/{minutes}/{date}/{id}.ts"));
    url
}

type Document = Arc<HashMap<String, Vec<Programme>>>;

struct Kept {
    source: u32,
    /// Address, agent and the last import.
    asked: (String, String, i64),
    at: i64,
    /// Nothing for one that failed, so that all its channels wait together.
    document: Option<Document>,
    retry: i64,
}

const KEPT: usize = 4;
const LIMIT: u64 = 64 << 20;
const LATER: &str = "The guide is not available for now";

/// The document of a source. One is loaded at a time, others wait for it.
fn document(source: &Source) -> Result<Document> {
    static KEEP: Mutex<Vec<Kept>> = Mutex::new(vec![]);
    let mut keep = KEEP.lock().unwrap_or_else(|e| e.into_inner());
    let asked = (source.guide.clone(), source.agent.clone(), source.updated);
    let at = now();
    let mut retry = 60;
    if let Some(i) = keep
        .iter()
        .position(|k| k.source == source.id && k.asked == asked)
    {
        let kept = keep.remove(i);
        let age = at - kept.at;
        match &kept.document {
            Some(document) if (0..900).contains(&age) => {
                let document = document.clone();
                keep.push(kept);
                return Ok(document);
            }
            None if (0..kept.retry).contains(&age) => {
                keep.push(kept);
                bail!(LATER);
            }
            None => retry = (2 * kept.retry).min(900),
            _ => {}
        }
    }
    let new = load(source)
        .and_then(|bytes| read(&bytes, at))
        .map(Arc::new);
    keep.retain(|k| k.source != source.id);
    if keep.len() >= KEPT {
        // One that failed goes before one that is of use.
        let first = keep.iter().position(|k| k.document.is_none()).unwrap_or(0);
        keep.remove(first);
    }
    let document = new.as_ref().ok().cloned();
    keep.push(Kept {
        source: source.id,
        asked,
        at: now(),
        document,
        retry,
    });
    new
}

fn load(source: &Source) -> Result<Vec<u8>> {
    let place = source.guide.trim();
    let body = if address::is_far(place) {
        let request = Request {
            agent: source.agent.trim(),
            connect: 5,
            total: 60,
            limit: LIMIT,
            redirects: 3,
            ..Request::new(place)
        };
        net::fetch(&request)?.1
    } else {
        let path = match place.strip_prefix("file://") {
            Some(path) => decode(path),
            None => place.into(),
        };
        let about = std::fs::metadata(&path)?;
        if !about.is_file() || about.len() > LIMIT {
            bail!("The guide is too large or no file");
        }
        let mut body = vec![];
        std::fs::File::open(path)?
            .take(LIMIT)
            .read_to_end(&mut body)?;
        body
    };
    match body.starts_with(&[0x1f, 0x8b]) {
        true => crate::gzip::unpack(&body, LIMIT as usize),
        false => Ok(body),
    }
}

fn decode(path: &str) -> String {
    let bytes = path.as_bytes();
    let (mut out, mut i) = (vec![], 0);
    while i < bytes.len() {
        let code = path.get(i + 1..i + 3).filter(|_| bytes[i] == b'%');
        match code.and_then(|c| u8::from_str_radix(c, 16).ok()) {
            Some(byte) => {
                out.push(byte);
                i += 3;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Reads "20261113120000 +0100" and the like.
fn stamp(text: &str) -> Option<i64> {
    let (date, zone) = text.trim().split_at_checked(14)?;
    let n = |from: usize, to: usize| digits(date.get(from..to)?.as_bytes());
    let at = seconds(
        n(0, 4)?,
        n(4, 6)?,
        n(6, 8)?,
        n(8, 10)?,
        n(10, 12)?,
        n(12, 14)?,
    )?;
    let zone: String = zone.chars().filter(|c| !matches!(c, ' ' | ':')).collect();
    let ahead = match zone.as_bytes() {
        [] | b"Z" => 0,
        [sign @ (b'+' | b'-'), rest @ ..] if rest.len() == 4 => {
            let (h, m) = (digits(&rest[..2])?, digits(&rest[2..])?);
            let ahead = h * 3600 + m * 60;
            if *sign == b'+' { ahead } else { -ahead }
        }
        _ => return None,
    };
    Some(at - ahead).filter(|t| *t >= 0)
}

/// Text with "&amp;" and the like put right.
fn unescape(raw: &[u8]) -> String {
    let text = String::from_utf8_lossy(raw);
    if !text.contains('&') {
        return text.into_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = &text[..];
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let name = rest[1..].split_once(';').map_or("", |(name, _)| name);
        let number = |n: &str| match n.strip_prefix(['x', 'X']) {
            Some(hex) => u32::from_str_radix(hex, 16).ok(),
            None => n.parse().ok(),
        };
        let c = match name {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ => name
                .strip_prefix('#')
                .and_then(number)
                .and_then(char::from_u32),
        };
        out.push(c.unwrap_or('&'));
        rest = &rest[if c.is_some() { name.len() + 2 } else { 1 }..];
    }
    out + rest
}

/// The value of an attribute in the inside of a tag.
fn attribute<'a>(mut tag: &'a [u8], name: &str) -> Option<&'a [u8]> {
    loop {
        let equals = memchr(b'=', tag)?;
        let own = tag[..equals].trim_ascii();
        let rest = tag[equals + 1..].trim_ascii_start();
        let quote = *rest.first().filter(|q| matches!(q, b'"' | b'\''))?;
        let end = memchr(quote, &rest[1..])?;
        if own == name.as_bytes() {
            return Some(&rest[1..=end]);
        }
        tag = &rest[end + 2..];
    }
}

/// The programmes of a week back and ahead, by the channels' names.
fn read(all: &[u8], now: i64) -> Result<HashMap<String, Vec<Programme>>> {
    let damaged = || anyhow!("The guide's document is damaged");
    let mut found: HashMap<String, Vec<Programme>> = HashMap::new();
    let mut open: Option<(String, i64, i64)> = None;
    // The first title counts. It is read while its tag is open.
    let mut title: Option<String> = None;
    let (mut in_title, mut depth, mut begun) = (false, 0, false);
    let mut rest = all;
    while let Some(at) = memchr(b'<', rest) {
        if let Some(text) = title.as_mut().filter(|t| in_title && t.len() < 4096) {
            text.push_str(&unescape(&rest[..at]));
        }
        rest = &rest[at + 1..];
        let until =
            |rest: &[u8], end: &[u8]| memchr::memmem::find(rest, end).map(|i| i + end.len());
        if rest.starts_with(b"!--") {
            rest = &rest[until(rest, b"-->").ok_or_else(damaged)?..];
            continue;
        }
        if let Some(data) = rest.strip_prefix(b"![CDATA[") {
            let end = until(data, b"]]>").ok_or_else(damaged)?;
            if let Some(text) = title.as_mut().filter(|t| in_title && t.len() < 4096) {
                text.push_str(&String::from_utf8_lossy(&data[..end - 3]));
            }
            rest = &data[end..];
            continue;
        }
        // The end of the tag, but not one in a quoted value.
        let mut end = 0;
        loop {
            let near = rest[end..]
                .iter()
                .position(|b| matches!(b, b'>' | b'"' | b'\''));
            end += near.ok_or_else(damaged)?;
            if rest[end] == b'>' {
                break;
            }
            end += 2 + memchr(rest[end], &rest[end + 1..]).ok_or_else(damaged)?;
        }
        let tag = &rest[..end];
        rest = &rest[end + 1..];
        match tag.first() {
            Some(b'!' | b'?') => {
                if tag.contains(&b'[') && tag[0] == b'!' {
                    bail!("The guide's document defines things of its own");
                }
                continue;
            }
            Some(b'/') => {
                depth -= 1;
                match tag[1..].trim_ascii_end() {
                    b"title" => in_title = false,
                    b"programme" => {
                        if let (Some((id, start, stop)), Some(title)) = (open.take(), title.take())
                        {
                            let title = normal(&title);
                            if !title.is_empty() {
                                let p = Programme {
                                    title,
                                    start,
                                    stop,
                                    archived: false,
                                };
                                found.entry(id).or_default().push(p);
                            }
                        }
                    }
                    _ => {}
                }
                if depth < 0 {
                    return Err(damaged());
                }
                continue;
            }
            _ => {}
        }
        let empty = tag.ends_with(b"/");
        let split = tag
            .iter()
            .position(|b| b.is_ascii_whitespace() || *b == b'/');
        let (name, inside) = tag.split_at(split.unwrap_or(tag.len()));
        if depth == 0 {
            if name != b"tv" || std::mem::replace(&mut begun, true) {
                bail!("The guide is not an XMLTV document");
            }
        } else if name == b"programme" {
            title = None;
            let value = |name| attribute(inside, name).map(unescape);
            let times = (value("start"), value("stop"));
            let (start, stop) = (
                times.0.and_then(|t| stamp(&t)),
                times.1.and_then(|t| stamp(&t)),
            );
            open = match (value("channel"), start, stop) {
                (Some(id), Some(start), Some(stop))
                    if (1..=512).contains(&id.len())
                        && (1..=DAY).contains(&(stop - start))
                        && stop > now - 7 * DAY
                        && start < now + 7 * DAY =>
                {
                    Some((id, start, stop))
                }
                _ => None,
            };
        } else if name == b"title" && title.is_none() && open.is_some() {
            title = Some(String::new());
            in_title = !empty;
        }
        depth += i32::from(!empty);
    }
    if !begun || depth != 0 {
        return Err(damaged());
    }
    found.values_mut().for_each(tidy);
    Ok(found)
}

/// Names a channel while the app runs: its source and its number in the
/// catalog.
pub type Who = (u32, u64);

#[derive(Default)]
struct Entry {
    data: Option<NowNext>,
    /// Seconds since 1970, as are the times below.
    fetched: i64,
    retry: i64,
}

/// What runs on the channels in view. Asks for one channel after the other,
/// the one that waits longest first, and again when a programme ends.
#[derive(Default)]
pub struct Titles {
    entries: HashMap<Who, Entry>,
    /// Sources that failed, and until when to leave them alone.
    failed: HashMap<u32, i64>,
    busy: bool,
    /// In milliseconds.
    next: i64,
    /// Answers to older questions are thrown away.
    pub epoch: u32,
}

/// Seconds an answer is shown at most.
const FRESH: i64 = 600;

/// When to ask again.
fn next_time(data: &NowNext, at: i64) -> i64 {
    if !data.supported {
        return at + FRESH;
    }
    let ends = [
        data.now.as_ref().map(|p| p.stop),
        data.next.as_ref().map(|p| p.start),
    ];
    match ends.into_iter().flatten().filter(|t| *t > at).min() {
        Some(t) => t.clamp(at + 60, at + 540),
        None => at + 300,
    }
}

impl Titles {
    /// Forgets everything, after a refresh or another setting.
    pub fn clear(&mut self) {
        let epoch = self.epoch + 1;
        *self = Titles {
            epoch,
            busy: self.busy,
            next: self.next,
            ..Default::default()
        };
    }

    /// The channel in view to ask for now, and else in how many milliseconds
    /// to look again.
    pub fn next(&mut self, view: &[Who]) -> (Option<Who>, Option<i64>) {
        let (at, mut wait) = (millis(), i64::MAX);
        let mut first: Option<((i64, i64), Who)> = None;
        for who in view.iter().take(128) {
            let entry = self.entries.get(who);
            if let Some((entry, data)) = entry.and_then(|e| Some((e, e.data.as_ref()?))) {
                let times = [&data.now, &data.next]
                    .into_iter()
                    .flatten()
                    .flat_map(|p| [p.start, p.stop]);
                let changes = times
                    .chain([entry.fetched + FRESH])
                    .map(|t| t * 1000)
                    .filter(|t| *t > at);
                wait = changes.fold(wait, i64::min);
            }
            // After a pause of the source the one that failed comes last, or
            // it would hold back the others again.
            let own = entry.map_or(0, |e| e.retry);
            let retry = own.max(self.failed.get(&who.0).copied().unwrap_or(0));
            if first.is_none_or(|f| (retry, own) < f.0) {
                first = Some(((retry, own), *who));
            }
        }
        if let Some(((retry, _), who)) = first.filter(|_| !self.busy) {
            let when = (retry * 1000).max(self.next);
            if when <= at {
                self.busy = true;
                return (Some(who), None);
            }
            wait = wait.min(when);
        }
        (None, (wait < i64::MAX).then_some(wait - at))
    }

    /// Leaves a moment until the next question: providers mind.
    pub fn slow_down(&mut self) {
        self.next = millis() + 500;
    }

    pub fn answer(&mut self, epoch: u32, who: Who, answer: Result<NowNext>, view: &[Who]) {
        self.busy = false;
        if epoch != self.epoch {
            return;
        }
        if self.entries.len() >= 256 {
            self.entries.retain(|own, _| view.contains(own));
        }
        let at = now();
        let entry = self.entries.entry(who).or_default();
        match answer {
            Ok(data) => {
                entry.retry = next_time(&data, at);
                (entry.fetched, entry.data) = (at, Some(data));
            }
            Err(_) => {
                entry.retry = at + 30;
                self.failed.insert(who.0, at + 30);
            }
        }
    }

    fn known(&self, who: Who) -> (Option<&Programme>, Option<&Programme>) {
        let at = now();
        let entry = self.entries.get(&who).filter(|e| at < e.fetched + FRESH);
        let Some(data) = entry.and_then(|e| e.data.as_ref()) else {
            return (None, None);
        };
        let all = || [&data.now, &data.next].into_iter().flatten();
        let current = all().rfind(|p| p.start <= at && at < p.stop);
        (
            current,
            all().filter(|p| p.start > at).min_by_key(|p| p.start),
        )
    }

    /// The line under a channel's name, and all that is known, to be read
    /// aloud.
    pub fn label(&self, who: Who) -> Option<(String, String)> {
        let (current, next) = self.known(who);
        let line = |word: &str, p: &Programme| format!("{word} {} · {}", hour(p.start), p.title);
        let all: Vec<String> = [
            current.map(|p| line("Now", p)),
            next.map(|p| line("Next", p)),
        ]
        .into_iter()
        .flatten()
        .collect();
        let short = current
            .map(|p| p.title.clone())
            .or_else(|| next.map(|p| line("Next", p)));
        Some((short?, all.join("\n")))
    }

    /// The programme that runs.
    pub fn now(&self, who: Who) -> Option<&Programme> {
        self.known(who).0
    }
}

/// "18:05"
pub fn hour(time: i64) -> String {
    let d = crate::util::local(time);
    format!("{:02}:{:02}", d.hour, d.minute)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::SourceKind;
    use serde_json::json;

    fn row(title: &str, start: Value, stop: Value) -> Value {
        json!({"title": title, "start_timestamp": start, "stop_timestamp": stop, "start": "odd"})
    }

    #[test]
    fn listings_are_put_in_order() {
        let entry = row("UHJvZ3JhbW1lIDE=", json!(100), json!(200));
        let all = json!({"epg_listings": [row("Later", json!(300), json!(400)), entry, entry,
            row("Next", json!("200"), json!("300"))]});
        let all = listings(&all, 64).unwrap();
        assert_eq!(
            all.iter().map(|p| &p.title[..]).collect::<Vec<_>>(),
            ["Programme 1", "Next", "Later"]
        );
        let names = |at| {
            let n = around(&all, at);
            (n.now.map(|p| p.title), n.next.map(|p| p.title))
        };
        assert_eq!(
            names(150),
            (Some("Programme 1".into()), Some("Next".into()))
        );
        assert_eq!(names(200), (Some("Next".into()), Some("Later".into())));
        assert_eq!(names(99), (None, Some("Programme 1".into())));
        assert_eq!(names(400), (None, None));
        for (raw, own) in [
            (" Plain\n\t title\0 ", "Plain title"),
            ("////", "////"),
            ("AA==", "AA=="),
            ("News", "News"),
        ] {
            assert_eq!(title(raw), own);
        }
        assert_eq!(title(&"é".repeat(300)).chars().count(), 256);
        let one = |v| json!({"epg_listings": [v]});
        for bad in [
            json!({}),
            json!({"epg_listings": null}),
            one(json!({})),
            json!({"epg_listings": [], "error": "x"}),
            json!({"epg_listings": [], "user_info": {"auth": 0}}),
            one(row("x", json!(2), json!(1))),
            one(row("x", json!(1), json!(1))),
            one(row("x", json!(-1), json!(1))),
            one(row("x", json!("+1"), json!(5))),
            one(row("x", json!(1), json!(253402300800000i64))),
            json!({"epg_listings": vec![row("x", json!(1), json!(2)); 65]}),
        ] {
            assert!(listings(&bad, 64).is_err(), "{bad}");
        }
        assert!(
            listings(&json!({"epg_listings": []}), 64)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn the_archive_goes_by_the_providers_clock() {
        let source = Source {
            url: "https://example.invalid/prefix/player_api.php?x=1".into(),
            username: "u/name".into(),
            password: "p?#word".into(),
            ..Source::new(SourceKind::Xtream)
        };
        // 2026-11-13 11:00:59, an hour behind there.
        let start = 1794567659;
        let mut entry = row("x", json!(start), json!(start + 61));
        entry["start"] = json!("2026-11-13 10:00:59");
        entry["has_archive"] = json!(1);
        let begun = archived(&entry, start).unwrap();
        let p = Programme {
            title: "x".into(),
            start,
            stop: start + 61,
            archived: true,
        };
        assert_eq!(
            archive_address(&source, 42, &p, begun),
            "https://example.invalid/prefix/timeshift/u%2Fname/p%3F%23word/2/2026-11-13:10-00/42.ts"
        );
        for (kept, yes) in [
            (json!(0), false),
            (json!("1"), true),
            (json!(true), true),
            (json!(null), false),
        ] {
            entry["has_archive"] = kept;
            assert_eq!(archived(&entry, start).is_some(), yes);
        }
        entry["has_archive"] = json!(1);
        entry["start"] = json!("2026-11-11 10:00:59");
        assert_eq!(archived(&entry, start), None);
        assert!(can_catch_up(&p, 1, p.stop) && !can_catch_up(&p, 1, p.stop - 1));
        assert!(!can_catch_up(&p, 0, p.stop) && !can_catch_up(&p, 1, p.stop + DAY));
    }

    #[test]
    fn documents_are_read() {
        let now = seconds(2026, 11, 13, 12, 0, 0).unwrap();
        let text = r#"<?xml version="1.0"?><!DOCTYPE tv SYSTEM "xmltv.dtd">
            <tv><!-- <programme> --><channel id="a"><display-name>A</display-name></channel>
            <programme channel="a&amp;b" start="20261113120000 +0100" stop="20261113130000 +0100">
              <title lang="en">Fish &amp; <![CDATA[<Chips>]]> &#233;</title><title>Other</title></programme>
            <programme channel='a&amp;b' start="20261113100000" stop='20261113110000'><title>First</title></programme>
            <programme channel="a" start="20261113100000 -01:30" stop="20261113123000 -0130"><title/></programme>
            <programme channel="b" start="20261113100000 -01:30" stop="20261113123000 -0130"><title>B</title></programme>
            <programme channel="b" start="20261013100000" stop="20261013123000"><title>Old</title></programme>
            <programme channel="b" start="20261313100000" stop="20261013123000"><title>Bad</title></programme>
            </tv>"#;
        let all = read(text.as_bytes(), now).unwrap();
        let titles: Vec<_> = all["a&b"]
            .iter()
            .map(|p| (p.start - now, &p.title[..]))
            .collect();
        assert_eq!(titles, [(-7200, "First"), (-3600, "Fish & <Chips> é")]);
        assert_eq!(
            (all.len(), all["b"].len(), all["b"][0].start - now),
            (2, 1, -1800)
        );
        for bad in [
            "",
            "<html></html>",
            "<tv>",
            "<tv></tv><tv></tv>",
            "<tv><programme start=\"></tv>",
            "<!DOCTYPE tv [<!ENTITY a \"b\">]><tv></tv>",
        ] {
            assert!(read(bad.as_bytes(), now).is_err(), "{bad}");
        }
        assert!(read(b"<tv/>", now).unwrap().is_empty());
        assert_eq!(decode("/a%20b/%zz"), "/a b/%zz");
    }

    #[test]
    fn a_channel_that_fails_holds_back_no_others() {
        let view: Vec<Who> = (0..12).map(|id| (1, id)).collect();
        let bad = [0, 1, 5];
        let (mut titles, mut asked) = (Titles::default(), vec![]);
        // Until all were asked, half a minute after each failure.
        for _ in 0..view.len() {
            let who = titles.next(&view).0.expect("one is asked at once");
            asked.push(who.1);
            let failed = bad.contains(&who.1);
            let answer = match failed {
                true => Err(anyhow!("no")),
                false => Ok(NowNext::default()),
            };
            titles.answer(0, who, answer, &view);
            if failed {
                let (none, wait) = titles.next(&view);
                assert!(none.is_none() && wait.is_some_and(|w| (28_000..=30_000).contains(&w)));
                titles.entries.values_mut().for_each(|e| e.retry -= 30);
                titles.failed.values_mut().for_each(|t| *t -= 30);
            }
        }
        assert_eq!(asked, (0..12).collect::<Vec<_>>());
        // Those that failed are asked again, the first of them first.
        assert_eq!(titles.next(&view).0, Some((1, 0)));
    }

    #[test]
    fn titles_ask_again_in_time() {
        let mut titles = Titles::default();
        let view = [(1, 1), (1, 2), (2, 1)];
        assert_eq!(titles.next(&view).0, Some((1, 1)));
        assert_eq!(titles.next(&view), (None, None));
        let p = |start, stop| {
            Some(Programme {
                title: "On".into(),
                start: now() + start,
                stop: now() + stop,
                archived: false,
            })
        };
        let data = NowNext {
            supported: true,
            now: p(-10, 100),
            next: p(100, 200),
        };
        titles.answer(0, (1, 1), Ok(data), &view);
        assert_eq!(titles.label((1, 1)).unwrap().0, "On");
        // Not at once if the provider was asked, and then the next one.
        titles.slow_down();
        let (who, wait) = titles.next(&view);
        assert!(who.is_none() && wait.is_some_and(|w| w <= 500));
        titles.next = 0;
        assert_eq!(titles.next(&view).0, Some((1, 2)));
        titles.answer(0, (1, 2), Err(anyhow!("no")), &view);
        titles.next = 0;
        // The rest of the source waits, others don't.
        assert_eq!(titles.next(&view).0, Some((2, 1)));
        titles.clear();
        titles.answer(0, (2, 1), Ok(NowNext::default()), &view);
        assert!(titles.entries.is_empty());
        for (data, wait) in [
            (NowNext::default(), 600),
            (
                NowNext {
                    supported: true,
                    ..Default::default()
                },
                300,
            ),
            (
                NowNext {
                    supported: true,
                    now: p(-1, 5),
                    next: None,
                },
                60,
            ),
            (
                NowNext {
                    supported: true,
                    now: p(-1, 200),
                    next: None,
                },
                200,
            ),
            (
                NowNext {
                    supported: true,
                    now: p(-1, 5000),
                    next: None,
                },
                540,
            ),
        ] {
            assert_eq!(next_time(&data, now()) - now(), wait);
        }
    }
}
