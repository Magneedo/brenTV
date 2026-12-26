//! Downloads and recordings, apart from the queue that starts them: names,
//! transfers that go on where they stopped, and ffmpeg.

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::Value;

use crate::net::{self, Answer, REDIRECT_BLOCKED, Request, Trouble};
use crate::state::{Episode, Media, NO_SEASON, Recorded, Recording, Source, SourceKind};
use crate::util::{hash, local, with_query};

/// Always left free on the disk.
const SPARE: i64 = 64 << 20;

/// A name without what file systems refuse, of at most 100 bytes.
pub fn safe_name(name: &str) -> String {
    let odd = |c: char| c.is_control() && !c.is_whitespace() || "/\\:*?\"<>|".contains(c);
    let name: String = name.chars().map(|c| if odd(c) { '_' } else { c }).collect();
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    let name = name.trim_matches(['.', ' ']);
    let end = name
        .char_indices()
        .map(|(i, c)| i + c.len_utf8())
        .take_while(|e| *e <= 100)
        .last();
    match &name[..end.unwrap_or(0)] {
        "" => "Untitled".into(),
        name => name.into(),
    }
}

pub fn recording_name(channel: &str, title: &str, start: i64) -> String {
    let d = local(start);
    let (channel, title) = (safe_name(channel), safe_name(title));
    let (year, month, day, hour, minute) = (d.year, d.month, d.day, d.hour, d.minute);
    format!("{channel} - {title} - {year}-{month:02}-{day:02} {hour:02}{minute:02}")
}

const FILES: [&str; 9] = [
    "mkv", "mp4", "m4v", "avi", "mov", "webm", "ts", "mpeg", "mpg",
];

/// Where a download goes. `show` is the name of an episode's series.
pub fn download_path(
    media: &Media,
    title: &str,
    url: &str,
    show: Option<(&str, &Episode)>,
) -> String {
    let path = url.split(['?', '#']).next().unwrap_or("");
    let end = path.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    let end = match FILES.contains(&&end[..]) && !cfg!(target_os = "ios") {
        true => &end,
        false => "mp4",
    };
    let Some((show, episode)) = show.filter(|s| !s.0.is_empty()) else {
        return format!(
            "{}/{}.{end}",
            media.folder(Folder::Movies),
            safe_name(title)
        );
    };
    let season = if episode.season == NO_SEASON {
        0
    } else {
        episode.season.max(0)
    };
    let number = episode.number.unwrap_or(0).max(0);
    let own = safe_name(show);
    let folder = media.folder(Folder::Series);
    let start = format!("{folder}/{own}/Season {season:02}/{own} - S{season:02}E{number:02}");
    match without_number(title.trim(), show) {
        "" => format!("{start}.{end}"),
        title => format!("{start} - {}.{end}", safe_name(title)),
    }
}

/// Providers often call an episode "Show - S01E02 - Title" already.
fn without_number<'a>(title: &'a str, show: &str) -> &'a str {
    let rest = match title.get(..show.len()) {
        Some(start) if start.to_lowercase() == show.to_lowercase() => &title[show.len()..],
        _ => title,
    };
    let split = |c: char| c.is_whitespace() || "-–—:|.".contains(c);
    let number = |text: &'a str, letter: char, most: usize| {
        let text = text
            .trim_start()
            .strip_prefix([letter, letter.to_ascii_lowercase()])?;
        let digits = text
            .bytes()
            .take(most)
            .take_while(u8::is_ascii_digit)
            .count();
        (digits > 0).then(|| &text[digits..])
    };
    let after = number(rest.trim_start_matches(split), 'S', 3).and_then(|r| number(r, 'E', 4));
    after.unwrap_or(rest).trim_start_matches(split).trim_end()
}

#[derive(Clone, Copy, PartialEq)]
pub enum Folder {
    Recordings,
    Movies,
    Series,
}

impl Media {
    pub fn folder(&self, folder: Folder) -> String {
        let (own, usual) = match folder {
            Folder::Recordings => (&self.recordings, "DVR"),
            Folder::Movies => (&self.movies, "Movies"),
            Folder::Series => (&self.series, "Series"),
        };
        match own.trim() {
            "" => format!("{}/{usual}", videos()),
            own => own.trim_end_matches('/').into(),
        }
    }
}

/// Where the person's videos are.
pub fn videos() -> String {
    let home = std::env::var("HOME").unwrap_or_default();
    format!(
        "{home}/{}",
        if cfg!(target_os = "ios") {
            "Documents"
        } else {
            "Videos"
        }
    )
}

pub fn free_space(folder: &Path) -> Result<i64> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(folder.as_os_str().as_bytes())?;
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(path.as_ptr(), &mut stat) } != 0 {
        bail!("Could not check free disk space. Check the destination folder");
    }
    Ok((stat.f_bavail as i128 * stat.f_frsize as i128).min(i64::MAX as i128) as i64)
}

/// How a transfer goes, for the one who waits for it.
#[derive(Default)]
pub struct Progress {
    pub bytes: AtomicI64,
    pub total: AtomicI64,
    /// Where it went on from; 0 if the file came from its beginning.
    pub from: AtomicI64,
    pub stop: Arc<AtomicBool>,
    /// What tells this state of the file from others: ETag and date.
    pub seen: Mutex<(Option<String>, Option<String>)>,
}

impl Progress {
    fn set(&self, bytes: i64, total: i64, seen: (Option<String>, Option<String>)) {
        self.bytes.store(bytes, Relaxed);
        self.total.store(total, Relaxed);
        *self.seen.lock().unwrap_or_else(|e| e.into_inner()) = seen;
    }
}

pub struct Transfer {
    pub url: String,
    pub part: PathBuf,
    /// Referrer, user agent and origin.
    pub headers: [String; 3],
    /// Of an earlier try.
    pub total: i64,
    pub etag: Option<String>,
    pub modified: Option<String>,
    /// Bytes other downloads still need.
    pub reserved: i64,
}

#[derive(Debug, PartialEq)]
pub enum End {
    Done,
    Stopped,
    /// Trying again doesn't help.
    Failed(String),
    /// It may work later, but that is not likely: the server refuses the login
    /// or doesn't have the file, or the disk makes trouble.
    Broken(String),
    /// The connection or the server failed, which passes.
    Lost(String),
}

/// `bytes START-END/TOTAL`
fn content_range(value: &str) -> Option<(i64, i64, i64)> {
    let (range, total) = value.strip_prefix("bytes ")?.split_once('/')?;
    let (start, end) = range.split_once('-')?;
    Some((start.parse().ok()?, end.parse().ok()?, total.parse().ok()?))
}

/// What the headers of an answer mean.
enum Begin {
    /// The file from `offset` on, of `total` bytes.
    Take { offset: i64, total: i64 },
    /// All of it is here already.
    Whole,
    /// It is another file now.
    Changed,
}

impl Transfer {
    fn seen(&self) -> (Option<String>, Option<String>) {
        (self.etag.clone(), self.modified.clone())
    }

    /// `Err` with a text for the person, or without one for a try later.
    fn begin(&self, answer: &Answer, offset: i64) -> Result<Begin, Option<&'static str>> {
        let text = |name| answer.header(name).unwrap_or_default();
        let (etag, modified) = seen(answer);
        // By its tag, or else by its date.
        let same = match &self.etag {
            Some(_) => self.etag == etag,
            None => self.modified == modified,
        };
        let range = text("content-range");
        if answer.status == 416 {
            let size = range.strip_prefix("bytes */").and_then(|s| s.parse().ok());
            let known = self.etag.is_some() || modified.is_some();
            let whole = offset > 0 && size == Some(offset) && self.total == offset;
            return Ok(if whole && known && same {
                Begin::Whole
            } else {
                Begin::Changed
            });
        }
        if answer.status != 200 && answer.status != 206 {
            return Err(None);
        }
        if !matches!(text("content-encoding"), "" | "identity") {
            return Err(Some(
                "The server compressed this file; a safe resumable download is unavailable.",
            ));
        }
        let kind = text("content-type").to_lowercase();
        if ["mpegurl", "text/html", "application/json"]
            .iter()
            .any(|t| kind.contains(t))
        {
            return Err(Some(
                "This URL is a playlist or webpage. Downloads require a direct video file.",
            ));
        }
        let length = answer.length();
        let (offset, total) = match answer.status {
            206 => {
                let Some((start, end, total)) = content_range(range).filter(|r| r.0 == offset)
                else {
                    return Err(Some("The server returned an invalid resume range."));
                };
                if end < start || end >= total || length.is_some_and(|l| l != end - start + 1) {
                    return Err(Some("The server returned an invalid file size."));
                }
                if offset > 0 && (!same || self.total > 0 && self.total != total) {
                    return Ok(Begin::Changed);
                }
                (offset, total)
            }
            _ => (0, length.unwrap_or(0)),
        };
        if total <= 0 {
            return Err(Some(
                "The server did not provide a file size. A complete download cannot be verified.",
            ));
        }
        Ok(Begin::Take { offset, total })
    }

    /// Fetches what is missing of the file. Whatever happens, what arrived is
    /// kept for the next time.
    pub fn run(mut self, progress: &Progress) -> End {
        progress.set(0, self.total, self.seen());
        for _ in 0..2 {
            match self.once(progress) {
                Ok(Some(End::Lost(_))) if progress.stop.load(Relaxed) => return End::Stopped,
                Ok(Some(end)) => return end,
                Ok(None) => {
                    // From the start: it is another file, or unknown.
                    (self.total, self.etag, self.modified) = (0, None, None);
                    if let Err(e) = File::create(&self.part) {
                        return End::Broken(e.to_string());
                    }
                }
                Err(_) if progress.stop.load(Relaxed) => return End::Stopped,
                Err(e) if e.to_string() == REDIRECT_BLOCKED => return End::Failed(e.to_string()),
                Err(e) if e.is::<Trouble>() => return End::Lost(e.to_string()),
                Err(e) => return End::Broken(e.to_string()),
            }
        }
        End::Failed("The server changed the file while resuming. Retry to start again.".into())
    }

    /// Nothing if it has to begin anew.
    fn once(&self, progress: &Progress) -> Result<Option<End>> {
        let folder = self.part.parent().context("Invalid folder")?;
        std::fs::create_dir_all(folder)?;
        let have = std::fs::metadata(&self.part).map_or(0, |m| m.len() as i64);
        // Without a tag, a date or a size nobody knows if it is the same file.
        let unknown = self.etag.is_none() && self.modified.is_none() && self.total <= 0;
        if have > 0 && unknown {
            return Ok(None);
        }
        let range = format!("bytes={have}-");
        let [referrer, agent, origin] = &self.headers;
        let mut headers = vec![];
        if have > 0 {
            headers.push(("Range", &range[..]));
            headers.extend(
                self.etag
                    .as_ref()
                    .or(self.modified.as_ref())
                    .map(|v| ("If-Range", &v[..])),
            );
        }
        headers.extend(
            [("Referer", &referrer[..]), ("Origin", origin)]
                .into_iter()
                .filter(|h| !h.1.is_empty()),
        );
        let request = Request {
            agent,
            headers,
            limit: u64::MAX,
            connect: 15,
            exact: true,
            stop: Some(&progress.stop),
            ..Request::new(&self.url)
        };
        let mut file: Option<BufWriter<File>> = None;
        let (mut begin, mut written, mut size, mut status) = (None, 0, 0, 0);
        let sent = net::send(&request, &mut |answer, bytes| {
            if begin.is_none() {
                status = answer.status;
                begin = Some(self.begin(answer, have));
                let Some(Ok(Begin::Take { offset, total })) = begin else {
                    return Ok(false);
                };
                progress.set(offset, total, seen(answer));
                progress.from.store(offset, Relaxed);
                if free_space(folder)? < total - offset + self.reserved + SPARE {
                    begin = Some(Err(Some(
                        "Not enough free disk space for this video. Free space or choose another folder in Settings > Downloads.",
                    )));
                    return Ok(false);
                }
                let mut options = File::options();
                options
                    .create(true)
                    .append(offset > 0)
                    .write(true)
                    .truncate(offset == 0);
                file = Some(BufWriter::with_capacity(1 << 20, options.open(&self.part)?));
                (written, size) = (offset, total);
            }
            if written + bytes.len() as i64 > size {
                let text = "The server sent more data than the declared file size.";
                begin = Some(Err(Some(text)));
                return Ok(false);
            }
            if let Some(file) = &mut file {
                file.write_all(bytes)?;
            }
            written += bytes.len() as i64;
            progress.bytes.store(written, Relaxed);
            Ok(true)
        });
        // What it says it has must be on the disk.
        if let Some(mut file) = file {
            file.flush()?;
            file.get_ref().sync_data()?;
            written = file.get_ref().metadata()?.len() as i64;
            progress.bytes.store(written, Relaxed);
        }
        match begin {
            Some(Err(Some(text))) => return Ok(Some(End::Failed(text.into()))),
            Some(Err(None)) if matches!(status, 401 | 404 | 410) => bail!("HTTP status {status}"),
            Some(Err(None)) => return Ok(Some(End::Lost(format!("HTTP status {status}")))),
            Some(Ok(Begin::Changed)) => return Ok(None),
            Some(Ok(Begin::Whole)) => {
                progress.set(have, have, self.seen());
                return Ok(Some(End::Done));
            }
            _ => {}
        }
        sent?;
        Ok(Some(match written == size && size > 0 {
            true => End::Done,
            false if progress.stop.load(Relaxed) => End::Stopped,
            false => End::Lost("Incomplete file".into()),
        }))
    }
}

fn seen(answer: &Answer) -> (Option<String>, Option<String>) {
    let text = |name| answer.header(name).map(String::from);
    (
        text("etag").filter(|e| !e.starts_with("W/")),
        text("last-modified"),
    )
}

/// What providers said about their limits, and when.
static LIMITS: Mutex<Option<HashMap<u64, (Instant, u32)>>> = Mutex::new(None);

fn limit_key(source: &Source) -> u64 {
    let parts = [
        &source.url,
        &source.username,
        &source.password,
        &source.agent,
    ];
    hash(&parts.map(|p| p.as_bytes()))
}

/// The limit of [`provider_limit`] as far as it needs no question.
pub fn known_limit(source: &Source) -> Option<u32> {
    if source.kind != SourceKind::Xtream {
        return Some(1);
    }
    let known = LIMITS.lock().unwrap_or_else(|e| e.into_inner());
    let (at, limit) = known.as_ref()?.get(&limit_key(source))?;
    (at.elapsed() < Duration::from_secs(300)).then_some(*limit)
}

/// Streams at once a provider says it allows, remembered for a while.
pub fn provider_limit(source: &Source) -> u32 {
    if let Some(limit) = known_limit(source) {
        return limit;
    }
    let url = with_query(
        &source.url,
        &[
            ("username", &source.username),
            ("password", &source.password),
        ],
    );
    let request = Request {
        agent: source.agent.trim(),
        total: 5,
        limit: 256 << 10,
        redirects: 3,
        ..Request::new(&url)
    };
    let answer = net::fetch(&request)
        .ok()
        .and_then(|a| serde_json::from_slice(&a.1).ok());
    let limit = answer.map_or(1, |answer| connections(&answer));
    let mut known = LIMITS.lock().unwrap_or_else(|e| e.into_inner());
    known
        .get_or_insert_default()
        .insert(limit_key(source), (Instant::now(), limit));
    limit
}

fn connections(answer: &Value) -> u32 {
    let own = &answer["user_info"]["max_connections"];
    let number = own.as_u64().or_else(|| own.as_str()?.parse().ok());
    match number {
        None => 1,
        Some(0) => 64,
        Some(n) => n.min(64) as u32,
    }
}

impl Recording {
    /// It runs, or its file is being finished.
    pub fn is_active(&self) -> bool {
        matches!(self.state, Recorded::Recording | Recorded::Finishing)
    }

    pub fn is_reserved(&self) -> bool {
        self.is_active() || self.state == Recorded::Scheduled
    }

    /// Those of `others` in the way if the provider allows `most` streams at
    /// a time.
    pub fn conflicts<'a>(&self, others: &'a [Recording], most: u32) -> Vec<&'a Recording> {
        let overlap: Vec<&Recording> = others
            .iter()
            .filter(|j| {
                j.id != self.id
                    && j.key.source == self.key.source
                    && j.is_reserved()
                    // Its file is made from what the player already saved.
                    && !(j.by_player && j.state == Recorded::Finishing)
                    && j.start < self.stop
                    && self.start < j.stop
            })
            .collect();
        // One that ends makes room for one that begins at that moment.
        let mut points = vec![];
        for j in &overlap {
            points.push((j.start.max(self.start), 1));
            points.push((j.stop.min(self.stop), -1));
        }
        points.sort_unstable();
        let mut count = 1;
        let full = points.into_iter().any(|p| {
            count += p.1;
            count > most as i32
        });
        if full || most == 0 { overlap } else { vec![] }
    }
}

pub fn has_ffmpeg() -> bool {
    let mut ffmpeg = Command::new("ffmpeg");
    quiet(&mut ffmpeg)
        .arg("-version")
        .status()
        .is_ok_and(|s| s.success())
}

/// Its messages can hold passwords, so nobody hears them.
fn quiet(command: &mut Command) -> &mut Command {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
}

/// Starts ffmpeg to save a stream as it is, for `length` seconds.
pub fn record(url: &str, headers: &[String; 3], length: i64, file: &Path) -> Result<Child> {
    let mut ffmpeg = Command::new("ffmpeg");
    let [referrer, agent, origin] = headers;
    quiet(&mut ffmpeg)
        .stdin(Stdio::piped())
        .args(["-hide_banner", "-loglevel", "error", "-n"]);
    // Providers close live connections and send what they have buffered again.
    for option in [
        "reconnect",
        "reconnect_at_eof",
        "reconnect_streamed",
        "reconnect_on_network_error",
    ] {
        ffmpeg.arg(format!("-{option}")).arg("1");
    }
    ffmpeg.args(["-reconnect_delay_max", "10"]);
    if !agent.is_empty() {
        ffmpeg.args(["-user_agent", agent]);
    }
    let mut lines = String::new();
    for (name, value) in [("Referer", referrer), ("Origin", origin)] {
        if !value.is_empty() {
            lines.push_str(&format!("{name}: {value}\r\n"));
        }
    }
    if !lines.is_empty() {
        ffmpeg.args(["-headers", &lines]);
    }
    // What ffmpeg allows a stream from the net to lead to.
    let allowed = "http,https,tls,rtp,tcp,udp,crypto,httpproxy,data";
    ffmpeg.args(["-protocol_whitelist", allowed]);
    // The length counts the stream's own time, and up to a minute comes at
    // once at the start, so it only ends what was forgotten.
    let length = (length.clamp(1, 14 * 86_400) + 3600).to_string();
    ffmpeg.args(["-i", url, "-t", &length]);
    ffmpeg
        .args(["-map", "0:v?", "-map", "0:a?", "-c", "copy", "-f", "mpegts"])
        .arg(file);
    ffmpeg.spawn().map_err(|_| anyhow!("no ffmpeg"))
}

/// Waits for the end of a recording, or ends it when told to. True if it was
/// told to.
pub fn wait(child: &mut Child, stop: &Receiver<()>) -> bool {
    let pause = Duration::from_millis(250);
    while let Err(RecvTimeoutError::Timeout) = stop.recv_timeout(pause) {
        if !matches!(child.try_wait(), Ok(None)) {
            return false;
        }
    }
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(b"q\n");
    }
    let ends_in = |child: &mut Child, seconds: u64| {
        let from = Instant::now();
        while from.elapsed() < Duration::from_secs(seconds) {
            if !matches!(child.try_wait(), Ok(None)) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        false
    };
    if !ends_in(child, 8) {
        // One that isn't waited for yet still has its number.
        unsafe { libc::kill(child.id() as i32, libc::SIGINT) };
        if !ends_in(child, 3) {
            let _ = child.kill();
        }
    }
    let _ = child.wait();
    true
}

/// Puts the recorded stream into a file that can be searched, and removes the
/// stream when that is done.
pub fn finish(input: &Path) -> Result<PathBuf> {
    if std::fs::metadata(input)?.len() == 0 {
        bail!("The recording is empty");
    }
    let output = input.with_extension("mkv");
    // Never one that is somebody else's.
    File::options().write(true).create_new(true).open(&output)?;
    let made = (|| {
        let mut ffmpeg = Command::new("ffmpeg");
        quiet(&mut ffmpeg)
            .args(["-hide_banner", "-loglevel", "error", "-y", "-i"])
            .arg(input);
        let mut child = ffmpeg
            .args(["-map", "0", "-c", "copy"])
            .arg(&output)
            .spawn()?;
        let from = Instant::now();
        while child.try_wait()?.is_none() {
            if from.elapsed() > Duration::from_secs(300) {
                let _ = child.kill();
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        if !child.wait()?.success() || std::fs::metadata(&output)?.len() == 0 {
            bail!("ffmpeg failed");
        }
        Ok(())
    })();
    if let Err(e) = made {
        let _ = std::fs::remove_file(&output);
        return Err(e);
    }
    Ok(output)
}

/// A name nobody uses yet for a recording.
pub fn free_name(folder: &str, name: &str, taken: &[String]) -> PathBuf {
    let paths = (1..).map(|n| match n {
        1 => PathBuf::from(format!("{folder}/{name}.ts")),
        n => PathBuf::from(format!("{folder}/{name} ({n}).ts")),
    });
    let used = |p: &PathBuf| {
        taken.iter().any(|t| Path::new(t) == p) || p.exists() || p.with_extension("mkv").exists()
    };
    paths.into_iter().find(|p| !used(p)).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::Key;
    use std::io::Read;
    use std::net::TcpListener;
    use std::sync::Arc;

    #[test]
    fn names_are_safe() {
        assert_eq!(safe_name(" ..A/B:  C\t\"D\"?. "), "A_B_ C _D__");
        assert_eq!(safe_name("..."), "Untitled");
        assert_eq!(safe_name(&"é".repeat(80)).len(), 100);
        let media = Media {
            movies: "/m/".into(),
            series: "/s".into(),
            ..Default::default()
        };
        let path = |title: &str, url: &str| download_path(&media, title, url, None);
        assert_eq!(
            path("A Film", "http://a/b.MKV?token=1.mp4"),
            "/m/A Film.mkv"
        );
        assert_eq!(path("A Film", "http://a/play"), "/m/A Film.mp4");
        let e = Episode {
            season: 1,
            number: Some(2),
            ..Default::default()
        };
        let path =
            |title: &str| download_path(&media, title, "http://a/1.mkv", Some(("My: Show", &e)));
        let start = "/s/My_ Show/Season 01/My_ Show - S01E02";
        assert_eq!(
            path("My: Show - S01E02 - The End"),
            format!("{start} - The End.mkv")
        );
        assert_eq!(path("my: show S01 E02"), format!("{start}.mkv"));
        assert_eq!(path("Pilot"), format!("{start} - Pilot.mkv"));
        assert_eq!(
            path("S.W.A.T. returns"),
            format!("{start} - S.W.A.T. returns.mkv")
        );
    }

    fn recording(id: u64, start: i64, stop: i64) -> Recording {
        Recording {
            id,
            key: Key {
                source: 1,
                key: "0:1".into(),
            },
            channel: String::new(),
            title: String::new(),
            identity: 0,
            start,
            stop,
            state: Recorded::Scheduled,
            by_player: false,
            file: None,
            note: None,
            began: None,
        }
    }

    #[test]
    fn recordings_share_the_connections() {
        let others = [
            recording(1, 0, 10),
            recording(2, 10, 20),
            recording(3, 15, 30),
        ];
        let conflicts = |start, stop, most| {
            recording(9, start, stop)
                .conflicts(&others, most)
                .iter()
                .map(|j| j.id)
                .collect::<Vec<_>>()
        };
        assert_eq!(conflicts(5, 12, 1), [1, 2]);
        assert!(conflicts(5, 12, 2).is_empty());
        assert_eq!(conflicts(5, 16, 2), [1, 2, 3]);
        assert!(conflicts(30, 40, 1).is_empty());
    }

    #[test]
    fn limits_come_as_numbers_or_text() {
        for (text, n) in [
            ("2", 2),
            ("\"3\"", 3),
            ("0", 64),
            ("999", 64),
            ("null", 1),
            ("\"x\"", 1),
        ] {
            let answer = format!(r#"{{"user_info":{{"max_connections":{text}}}}}"#);
            assert_eq!(connections(&serde_json::from_str(&answer).unwrap()), n);
        }
    }

    /// Answers each request with the next of `answers`: status and headers,
    /// and the body from where it was asked on.
    fn server(answers: Vec<(&'static str, &'static [u8])>) -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/a.mkv", listener.local_addr().unwrap());
        let asked = Arc::new(Mutex::new(vec![]));
        let own = asked.clone();
        std::thread::spawn(move || {
            for (head, body) in answers {
                let (mut socket, _) = listener.accept().unwrap();
                let mut request = [0; 4096];
                let n = socket.read(&mut request).unwrap();
                own.lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&request[..n]).to_lowercase());
                let _ = socket
                    .write_all(format!("HTTP/1.1 {head}\r\nConnection: close\r\n\r\n").as_bytes());
                let _ = socket.write_all(body);
            }
        });
        (url, asked)
    }

    struct Try {
        part: PathBuf,
        total: i64,
        etag: Option<String>,
    }

    impl Try {
        fn new(name: &str, have: &[u8]) -> Try {
            let name = format!("brentv-media-{}-{name}/a.part", std::process::id());
            let part = std::env::temp_dir().join(name);
            std::fs::create_dir_all(part.parent().unwrap()).unwrap();
            std::fs::write(&part, have).unwrap();
            Try {
                part,
                total: 0,
                etag: None,
            }
        }

        fn run(&mut self, url: &str) -> End {
            let progress = Progress::default();
            let transfer = Transfer {
                url: url.into(),
                part: self.part.clone(),
                headers: ["http://r/".into(), "Agent".into(), String::new()],
                total: self.total,
                etag: self.etag.clone(),
                modified: None,
                reserved: 0,
            };
            let end = transfer.run(&progress);
            self.total = progress.total.load(Relaxed);
            self.etag = progress.seen.lock().unwrap().0.clone();
            end
        }

        fn has(&self) -> Vec<u8> {
            std::fs::read(&self.part).unwrap()
        }
    }

    impl Drop for Try {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(self.part.parent().unwrap());
        }
    }

    #[test]
    fn downloads_go_on_where_they_stopped() {
        let (url, asked) = server(vec![
            ("200 OK\r\nContent-Length: 10\r\nETag: \"a\"", b"01234"),
            (
                "206 X\r\nContent-Length: 5\r\nContent-Range: bytes 5-9/10\r\nETag: \"a\"",
                b"56789",
            ),
            ("416 X\r\nContent-Range: bytes */10\r\nETag: \"a\"", b""),
            (
                "206 X\r\nContent-Range: bytes 10-11/12\r\nETag: \"b\"",
                b"xx",
            ),
            ("200 OK\r\nContent-Length: 3\r\nETag: \"b\"", b"new"),
        ]);
        let mut t = Try::new("resume", b"");
        assert!(matches!(t.run(&url), End::Lost(_)));
        assert_eq!((&t.has()[..], t.total), (&b"01234"[..], 10));
        assert_eq!(t.run(&url), End::Done);
        assert_eq!(t.has(), b"0123456789");
        assert_eq!(t.run(&url), End::Done);
        assert_eq!(t.has(), b"0123456789");
        // Another file under the same address starts from the beginning.
        assert_eq!(t.run(&url), End::Done);
        assert_eq!(
            (t.has(), t.total, t.etag.as_deref()),
            (b"new".to_vec(), 3, Some("\"b\""))
        );
        let asked = asked.lock().unwrap();
        assert!(!asked[0].contains("range:") && asked[0].contains("user-agent: agent"));
        assert!(asked[1].contains("range: bytes=5-") && asked[1].contains("if-range: \"a\""));
        assert!(asked[1].contains("referer: http://r/") && !asked[1].contains("origin:"));
        assert!(!asked[4].contains("range:"));
    }

    #[test]
    fn downloads_refuse_what_is_no_file() {
        for (head, body, text) in [
            (
                "200 OK\r\nContent-Type: text/html\r\nContent-Length: 1",
                &b"x"[..],
                "webpage",
            ),
            (
                "200 OK\r\nContent-Encoding: gzip\r\nContent-Length: 1",
                b"x",
                "compressed",
            ),
            ("200 OK", b"x", "file size"),
            ("206 X\r\nContent-Range: bytes 3-4/5", b"xx", "resume range"),
            (
                "200 OK\r\nContent-Length: 999999999999999",
                b"x",
                "disk space",
            ),
        ] {
            let (url, _) = server(vec![(head, body)]);
            let mut t = Try::new("refuse", b"");
            let End::Failed(e) = t.run(&url) else {
                panic!("{head}")
            };
            assert!(e.contains(text), "{e}");
        }
        type Why = fn(String) -> End;
        for (status, end) in [
            (401, End::Broken as Why),
            (404, End::Broken),
            (410, End::Broken),
            (403, End::Lost),
            (429, End::Lost),
            (500, End::Lost),
            (503, End::Lost),
        ] {
            let head: &str = format!("{status} X\r\nContent-Length: 0").leak();
            let (url, _) = server(vec![(head, b"")]);
            let text = format!("HTTP status {status}");
            assert_eq!(Try::new("refuse", b"").run(&url), end(text));
        }
        // Nobody answers, and a disk that doesn't take the file.
        let closed = TcpListener::bind("127.0.0.1:0").unwrap().local_addr();
        let url = format!("http://{}/a.mkv", closed.unwrap());
        assert!(matches!(Try::new("refuse", b"").run(&url), End::Lost(_)));
        let (url, _) = server(vec![("200 OK\r\nContent-Length: 3", b"new")]);
        let mut t = Try::new("disk", b"");
        std::fs::remove_file(&t.part).unwrap();
        std::fs::create_dir(&t.part).unwrap();
        assert!(matches!(t.run(&url), End::Broken(_)));
        // A part nobody knows anything about.
        let (url, _) = server(vec![("200 OK\r\nContent-Length: 3", b"new")]);
        let mut t = Try::new("refuse", b"old and longer");
        assert_eq!((t.run(&url), t.has()), (End::Done, b"new".to_vec()));
    }
}
