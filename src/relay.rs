//! What stands between a provider and Apple's player on an iPhone: finds out
//! what a live stream consists of, reads it or a film for the converter, and
//! hands the player what that made.

use std::collections::VecDeque;
use std::io::{Read, Seek, SeekFrom, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};

use crate::net::{self, Answer, Request};

// --- What a live stream consists of ---

const PACKET: usize = 188;

/// The first program of a transport stream, by FFmpeg's names of the codecs.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Program {
    pub video: &'static str,
    pub audio: &'static str,
}

impl Program {
    /// Whether Apple's player can't show it as it is sent. HEVC plays there
    /// only from another container.
    pub fn needs_work(&self) -> bool {
        let known = ["", "aac", "ac3", "eac3"].contains(&self.audio);
        !self.video.is_empty() && (self.video != "h264" || !known)
    }
}

/// Whether it is video, and the codec.
fn codec(kind: u8, mut descriptors: &[u8]) -> Option<(bool, &'static str)> {
    Some(match kind {
        0x01 => (true, "mpeg1video"),
        0x02 => (true, "mpeg2video"),
        0x10 => (true, "mpeg4"),
        0x1b => (true, "h264"),
        0x24 => (true, "hevc"),
        0x33 => (true, "vvc"),
        0x03 | 0x04 => (false, "mp2"),
        0x0f => (false, "aac"),
        0x11 => (false, "aac_latm"),
        0x81 => (false, "ac3"),
        0x87 => (false, "eac3"),
        0x82 | 0x85 | 0x86 | 0x8a => (false, "dts"),
        // Private data: DVB says in a descriptor what it is.
        0x06 => {
            let mut found = None;
            while let [tag, length, rest @ ..] = descriptors {
                let (body, rest) = rest.split_at_checked(*length as usize)?;
                descriptors = rest;
                found = match (tag, body) {
                    (0x6a, _) | (0x05, b"AC-3") => Some((false, "ac3")),
                    (0x7a, _) | (0x05, b"EAC3") => Some((false, "eac3")),
                    (0x7b, _) => Some((false, "dts")),
                    (0x05, b"HEVC") => Some((true, "hevc")),
                    _ => found,
                };
            }
            found?
        }
        _ => return None,
    })
}

/// Looks for the two tables that name the codecs.
#[derive(Default)]
struct Probe {
    /// The next packet, once it is known where they begin.
    at: Option<usize>,
    /// Where the second table is.
    map: Option<u16>,
    section: Vec<u8>,
    collecting: bool,
}

impl Probe {
    /// `data` is everything since the beginning. Nothing until both tables
    /// were seen, or if this is no transport stream.
    fn feed(&mut self, data: &[u8]) -> Option<Program> {
        if self.at.is_none() {
            let begins = |at: &usize| (0..5).all(|n| data.get(at + n * PACKET) == Some(&0x47));
            self.at = (0..PACKET).find(begins);
        }
        let mut at = self.at?;
        while let Some(packet) = data.get(at..at + PACKET) {
            at += PACKET;
            self.at = Some(at);
            if let Some(found) = self.packet(packet) {
                return Some(found);
            }
        }
        None
    }

    fn packet(&mut self, packet: &[u8]) -> Option<Program> {
        let id = (packet[1] as u16 & 0x1f) << 8 | packet[2] as u16;
        if packet[0] != 0x47 || (id != 0 && Some(id) != self.map) {
            return None;
        }
        let mut data = match packet[3] >> 4 & 3 {
            1 => &packet[4..],
            3 => packet.get(5 + packet[4] as usize..)?,
            _ => return None,
        };
        if packet[1] & 0x40 != 0 {
            data = data.get(1 + *data.first()? as usize..)?;
            self.section.clear();
            self.collecting = true;
        }
        if !self.collecting {
            return None;
        }
        self.section.extend_from_slice(data);
        let length =
            3 + ((*self.section.get(1)? as usize & 0x0f) << 8 | *self.section.get(2)? as usize);
        let table = self.section.get(..length)?;
        self.collecting = false;
        let end = length.checked_sub(4)?;
        if id == 0 && table[0] == 0 {
            let programs = table.get(8..end)?.as_chunks::<4>().0;
            let first = programs.iter().find(|p| p[..2] != [0, 0])?;
            self.map = Some((first[2] as u16 & 0x1f) << 8 | first[3] as u16);
            return None;
        }
        if id == 0 || table[0] != 2 {
            return None;
        }
        let about = (*table.get(10)? as usize & 0x0f) << 8 | *table.get(11)? as usize;
        let mut streams = table.get(12 + about..end)?;
        let mut found = Program::default();
        while streams.len() >= 5 {
            let size = (streams[3] as usize & 0x0f) << 8 | streams[4] as usize;
            if let Some((video, codec)) = codec(streams[0], streams.get(5..5 + size)?) {
                let place = if video {
                    &mut found.video
                } else {
                    &mut found.audio
                };
                if place.is_empty() {
                    *place = codec;
                }
            }
            streams = &streams[5 + size..];
        }
        Some(found)
    }
}

// --- What the converter reads ---

/// A request whose answer arrives a little ahead of its reader. The provider
/// has to wait when that falls behind.
#[derive(Default)]
struct Pipe {
    flow: Mutex<Flow>,
    news: Condvar,
    stop: AtomicBool,
    /// The place in the file it was asked from.
    from: i64,
}

#[derive(Default)]
struct Flow {
    answer: Option<Answer>,
    parts: VecDeque<Vec<u8>>,
    size: usize,
    /// Nothing more comes, for this reason.
    over: Option<Result<()>>,
}

const AHEAD: usize = 8 << 20;

impl Pipe {
    fn open(url: &str, headers: &[String; 3], live: bool, from: i64) -> Arc<Pipe> {
        let pipe = Arc::new(Pipe {
            from,
            ..Default::default()
        });
        let (own, url, headers) = (pipe.clone(), url.to_string(), headers.clone());
        std::thread::spawn(move || {
            let [referrer, agent, origin] = &headers;
            let range = format!("bytes={from}-");
            let all = [
                ("Referer", &referrer[..]),
                ("Origin", origin),
                // Also from the start: the answer tells whether one can move
                // about in a file.
                ("Range", if live { "" } else { &range }),
            ];
            let request = Request {
                agent,
                headers: all.into_iter().filter(|h| !h.1.is_empty()).collect(),
                exact: true,
                limit: u64::MAX,
                idle: 15,
                stop: Some(&own.stop),
                ..Request::new(&url)
            };
            let end = net::send(&request, &mut |answer, part| Ok(own.put(answer, part)));
            let mut flow = own.flow();
            if let Ok(answer) = &end {
                flow.answer.get_or_insert_with(|| answer.clone());
            }
            flow.over = Some(end.map(|_| ()));
            own.news.notify_all();
        });
        pipe
    }

    fn flow(&self) -> MutexGuard<'_, Flow> {
        self.flow.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn put(&self, answer: &Answer, part: &[u8]) -> bool {
        let mut flow = self.flow();
        flow.answer.get_or_insert_with(|| answer.clone());
        while flow.size > AHEAD && !self.stop.load(Relaxed) {
            flow = self.wait(flow);
        }
        if !part.is_empty() {
            flow.size += part.len();
            flow.parts.push_back(part.to_vec());
        }
        self.news.notify_all();
        answer.is_good() && !self.stop.load(Relaxed)
    }

    fn wait<'a>(&self, flow: MutexGuard<'a, Flow>) -> MutexGuard<'a, Flow> {
        let wait = Duration::from_millis(100);
        self.news
            .wait_timeout(flow, wait)
            .unwrap_or_else(|e| e.into_inner())
            .0
    }
}

impl Drop for Source {
    fn drop(&mut self) {
        self.let_go();
    }
}

/// A live stream, which is taken up again when it breaks, or a file, in which
/// one can move about.
pub struct Source {
    url: String,
    headers: [String; 3],
    live: bool,
    pipe: Option<Arc<Pipe>>,
    /// What came from it last, and how much of that is used.
    part: (Vec<u8>, usize),
    at: i64,
    pub size: Option<i64>,
    /// It can be read from any place.
    pub can_seek: bool,
    failures: u32,
    /// Set when it broke off and didn't come back.
    pub cut: Arc<AtomicBool>,
    pub stop: Arc<AtomicBool>,
    /// It has to be known by then what it is.
    pub until: Option<Instant>,
}

/// Enough for the tables even behind a long piece of video.
const PROBE_BYTES: usize = 3 << 20;

impl Source {
    pub fn new(url: &str, headers: &[String; 3], live: bool, stop: Arc<AtomicBool>) -> Source {
        Source {
            url: url.into(),
            headers: headers.clone(),
            live,
            pipe: None,
            part: Default::default(),
            at: 0,
            size: None,
            can_seek: false,
            failures: 0,
            cut: Default::default(),
            stop,
            until: None,
        }
    }

    fn let_go(&mut self) {
        self.part = Default::default();
        if let Some(pipe) = self.pipe.take() {
            pipe.stop.store(true, Relaxed);
            pipe.news.notify_all();
        }
    }

    fn is_over(&self) -> bool {
        self.stop.load(Relaxed) || self.until.is_some_and(|t| t < Instant::now())
    }

    /// Connects to a live stream and reads its codecs; nothing is known of
    /// what is no transport stream. What was read comes again with
    /// [`Source::read`].
    pub fn look(&mut self) -> Result<Program> {
        let pipe = self
            .pipe
            .insert(Pipe::open(&self.url, &self.headers, true, 0))
            .clone();
        let mut until = Instant::now() + Duration::from_secs(22);
        let (mut probe, mut head) = (Probe::default(), vec![]);
        let mut flow = pipe.flow();
        loop {
            if flow.answer.as_ref().is_some_and(|a| !a.is_good()) {
                bail!(
                    "HTTP status {}",
                    flow.answer.as_ref().map_or(0, |a| a.status)
                );
            }
            if head.is_empty() && !flow.parts.is_empty() {
                until = Instant::now() + Duration::from_secs(8);
            }
            head.extend(std::mem::take(&mut flow.parts).into_iter().flatten());
            flow.size = 0;
            pipe.news.notify_all();
            let found = probe.feed(&head);
            let alien = probe.at.is_none() && head.len() >= 8 * PACKET;
            let over = alien || flow.over.is_some() || Instant::now() > until;
            if found.is_none() && !over && head.len() < PROBE_BYTES && !self.stop.load(Relaxed) {
                flow = pipe.wait(flow);
                continue;
            }
            if head.is_empty() {
                let why = flow.over.take().and_then(Result::err);
                return Err(why.unwrap_or_else(|| anyhow!("The server took too long")));
            }
            drop(flow);
            self.part = (head, 0);
            return Ok(found.unwrap_or_default());
        }
    }

    /// Fills `to` with what comes next. Zero at the end, nothing when it can't
    /// be read.
    pub fn read(&mut self, to: &mut [u8]) -> Option<usize> {
        loop {
            if self.is_over() {
                return None;
            }
            let left = &self.part.0[self.part.1..];
            if !left.is_empty() {
                let count = left.len().min(to.len());
                to[..count].copy_from_slice(&left[..count]);
                self.part.1 += count;
                self.at += count as i64;
                self.failures = 0;
                return Some(count);
            }
            if self.size.is_some_and(|size| self.at >= size) {
                return Some(0);
            }
            let Some(pipe) = self.pipe.clone() else {
                // A film that began well is worth a minute.
                let most = if self.live || self.at == 0 { 5 } else { 60 };
                if self.failures >= most {
                    self.cut.store(true, Relaxed);
                    return None;
                }
                let until = Instant::now() + Duration::from_secs(self.failures.min(1).into());
                while Instant::now() < until && !self.is_over() {
                    std::thread::sleep(Duration::from_millis(50));
                }
                let from = if self.live { 0 } else { self.at };
                self.pipe = Some(Pipe::open(&self.url, &self.headers, self.live, from));
                continue;
            };
            let mut flow = pipe.flow();
            if let Some(answer) = flow.answer.as_ref().filter(|a| a.is_good() && !self.live) {
                let total = answer
                    .header("content-range")
                    .and_then(|r| r.rsplit('/').next()?.parse().ok());
                match answer.status {
                    206 => (self.size, self.can_seek) = (total, true),
                    // It begins at the beginning again.
                    _ if pipe.from > 0 => {
                        self.cut.store(true, Relaxed);
                        return None;
                    }
                    _ => self.size = answer.length(),
                }
            }
            if let Some(part) = flow.parts.pop_front() {
                flow.size -= part.len();
                pipe.news.notify_all();
                self.part = (part, 0);
            } else if let Some(end) = &flow.over {
                let good = end.is_ok() && flow.answer.as_ref().is_some_and(|a| a.is_good());
                drop(flow);
                if good && !self.live && self.size.is_none() {
                    return Some(0);
                }
                self.pipe = None;
                self.failures += 1;
            } else {
                drop(pipe.wait(flow));
            }
        }
    }

    pub fn seek(&mut self, to: i64) {
        // Reading on is quicker than asking anew.
        let mut waste = [0; 1 << 14];
        while (self.at + 1..self.at + (1 << 20)).contains(&to) && self.pipe.is_some() {
            let count = (to - self.at).min(waste.len() as i64) as usize;
            if self.read(&mut waste[..count]).is_none_or(|n| n == 0) {
                break;
            }
        }
        if to != self.at {
            self.let_go();
            self.at = to;
        }
    }
}

// --- What the player reads ---

/// A folder that goes with the last one who uses it.
pub struct Folder(pub PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub const PREFIX: &str = "brentv-";

/// Removes what earlier runs left behind when they were ended.
pub fn clear(temp: &Path) {
    for entry in std::fs::read_dir(temp).into_iter().flatten().flatten() {
        if entry.file_name().to_string_lossy().starts_with(PREFIX) {
            let _ = std::fs::remove_dir_all(entry.path())
                .or_else(|_| std::fs::remove_file(entry.path()));
        }
    }
}

/// What the file system calls a file, whatever its name.
pub fn number(path: &Path) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    Some(
        std::fs::symlink_metadata(path)
            .ok()
            .filter(|m| m.is_file())?
            .ino(),
    )
}

/// Lets this device alone read a folder, at an address nobody can guess.
pub struct Server {
    pub folder: Arc<Folder>,
    port: u16,
    token: String,
    /// Also ends whoever fills the folder.
    pub stop: Arc<AtomicBool>,
}

impl Server {
    pub fn new(temp: &Path, stop: Arc<AtomicBool>) -> Result<Server> {
        let mut random = [0; 16];
        getrandom::fill(&mut random).map_err(|_| anyhow!("No random numbers"))?;
        let token = random.map(|b| format!("{b:02x}")).concat();
        let folder = Arc::new(Folder(temp.join(format!("{PREFIX}{token}"))));
        std::fs::create_dir_all(&folder.0)?;
        let mut door = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let port = door.local_addr()?.port();
        let (own, name, end) = (folder.clone(), token.clone(), stop.clone());
        std::thread::spawn(move || {
            while !end.load(Relaxed) {
                match door.accept() {
                    Ok((guest, _)) => {
                        let (own, name, end) = (own.clone(), name.clone(), end.clone());
                        std::thread::spawn(move || serve(guest, &own.0, &name, &end));
                    }
                    // The system takes it from an app that sleeps.
                    Err(_) => {
                        std::thread::sleep(Duration::from_millis(200));
                        if let Ok(new) = TcpListener::bind((Ipv4Addr::LOCALHOST, port)) {
                            door = new;
                        }
                    }
                }
            }
        });
        Ok(Server {
            folder,
            port,
            token,
            stop,
        })
    }

    pub fn url(&self, name: &str) -> String {
        format!("http://127.0.0.1:{}/{}/{name}", self.port, self.token)
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
        let _ = TcpStream::connect((Ipv4Addr::LOCALHOST, self.port));
    }
}

fn serve(mut guest: TcpStream, folder: &Path, token: &str, stop: &AtomicBool) -> Result<()> {
    guest.set_read_timeout(Some(Duration::from_secs(10)))?;
    guest.set_write_timeout(Some(Duration::from_secs(60)))?;
    let (mut request, mut part) = (vec![], [0; 2048]);
    while !request.windows(4).any(|w| w == b"\r\n\r\n") {
        let count = guest.read(&mut part)?;
        if count == 0 || request.len() > 16 << 10 {
            return Ok(());
        }
        request.extend_from_slice(&part[..count]);
    }
    let request = String::from_utf8_lossy(&request);
    let mut lines = request.split("\r\n");
    let mut words = lines.next().unwrap_or("").split(' ');
    let (how, path) = (words.next().unwrap_or(""), words.next().unwrap_or(""));
    let mut tell = |status: &str, more: &str| {
        let head = format!(
            "HTTP/1.1 {status}\r\nCache-Control: no-store\r\nConnection: close\r\n{more}\r\n"
        );
        guest.write_all(head.as_bytes())
    };
    if how != "GET" && how != "HEAD" {
        return Ok(tell("405 Method Not Allowed", "Content-Length: 0\r\n")?);
    }
    let path = path
        .split('?')
        .next()
        .unwrap_or("")
        .strip_prefix('/')
        .unwrap_or("");
    let name = path
        .strip_prefix(token)
        .and_then(|p| p.strip_prefix('/'))
        .unwrap_or("");
    // One flat folder: nothing leads out of it.
    let plain = |b: u8| b.is_ascii_alphanumeric() || b"._-".contains(&b);
    let fine = !name.starts_with('.') && !name.is_empty() && name.bytes().all(plain);
    let file = std::fs::File::open(folder.join(name)).ok().filter(|_| fine);
    let Some(mut file) = file else {
        return Ok(tell("404 Not Found", "Content-Length: 0\r\n")?);
    };
    let kind = match name.rsplit('.').next() {
        Some("m3u8") => "application/vnd.apple.mpegurl",
        Some("mp4" | "m4s") => "video/mp4",
        _ => "application/octet-stream",
    };
    let range = lines.find_map(|line| {
        let (name, value) = line.split_once(':')?;
        let (from, to) = value.trim().strip_prefix("bytes=")?.split_once('-')?;
        let fits = name.eq_ignore_ascii_case("range");
        fits.then_some((from.parse::<u64>().ok()?, to.parse::<u64>().ok()))
    });
    let size = file.metadata()?.len();
    let (from, to) = match range {
        Some((from, to)) if from < size && to.is_none_or(|to| to >= from) => {
            (from, to.map_or(size, |to| (to + 1).min(size)))
        }
        Some(_) => {
            let more = format!("Content-Range: bytes */{size}\r\nContent-Length: 0\r\n");
            return Ok(tell("416 Range Not Satisfiable", &more)?);
        }
        None => (0, size),
    };
    let mut more = format!(
        "Content-Type: {kind}\r\nAccept-Ranges: bytes\r\nContent-Length: {}\r\n",
        to - from
    );
    if range.is_some() {
        more += &format!("Content-Range: bytes {from}-{}/{size}\r\n", to - 1);
    }
    tell(
        if range.is_some() {
            "206 Partial Content"
        } else {
            "200 OK"
        },
        &more,
    )?;
    if how == "HEAD" {
        return Ok(());
    }
    file.seek(SeekFrom::Start(from))?;
    let (mut left, mut part) = (to - from, vec![0; 64 << 10]);
    while left > 0 && !stop.load(Relaxed) {
        let count = file.read(&mut part)?.min(left as usize);
        if count == 0 {
            break;
        }
        guest.write_all(&part[..count])?;
        left -= count as u64;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One packet with a whole table in it.
    fn packet(id: u16, table: &[u8]) -> Vec<u8> {
        let mut out = vec![0x47, 0x40 | (id >> 8) as u8, id as u8, 0x10, 0];
        out.extend_from_slice(table);
        out.resize(PACKET, 0xff);
        out
    }

    fn stream(streams: &[(u8, &[u8])]) -> Vec<u8> {
        let mut entries = vec![];
        for (i, (kind, about)) in streams.iter().enumerate() {
            entries.extend_from_slice(&[*kind, 0xe1, i as u8, 0xf0, about.len() as u8]);
            entries.extend_from_slice(about);
        }
        let length = 13 + entries.len();
        let mut map = vec![
            2,
            0xb0 | (length >> 8) as u8,
            length as u8,
            0,
            1,
            0xc1,
            0,
            0,
            0xe1,
            0,
            0xf0,
            0,
        ];
        map.extend_from_slice(&entries);
        map.extend_from_slice(&[0; 4]);
        let list = packet(
            0,
            &[0, 0xb0, 13, 0, 1, 0xc1, 0, 0, 0, 1, 0xf0, 0, 0, 0, 0, 0],
        );
        let other = packet(0x100, &[0; 20]).repeat(6);
        // Joined in the middle of a packet.
        [
            &[0x12, 0x47, 0][..],
            &other,
            &list,
            &other,
            &packet(0x1000, &map),
            &other,
        ]
        .concat()
    }

    #[test]
    fn the_tables_name_the_codecs() {
        let codecs = |streams: &[(u8, &[u8])]| {
            let (all, mut probe) = (stream(streams), Probe::default());
            // It arrives in pieces.
            let found = (0..=all.len())
                .step_by(100)
                .chain([all.len()])
                .find_map(|n| probe.feed(&all[..n]));
            found.map(|p| (p.video, p.audio, p.needs_work()))
        };
        assert_eq!(
            codecs(&[(0x1b, &[]), (0x0f, &[])]),
            Some(("h264", "aac", false))
        );
        assert_eq!(
            codecs(&[(0x24, &[]), (0x0f, &[])]),
            Some(("hevc", "aac", true))
        );
        assert_eq!(
            codecs(&[(0x02, &[]), (0x03, &[])]),
            Some(("mpeg2video", "mp2", true))
        );
        assert_eq!(codecs(&[(0x0f, &[])]), Some(("", "aac", false)));
        let dvb: &[(u8, &[u8])] = &[
            (0x1b, &[]),
            (0x05, &[]),
            (0x06, &[0x0a, 1, 0, 0x6a, 1, 0]),
            (0x0f, &[]),
        ];
        assert_eq!(codecs(dvb), Some(("h264", "ac3", false)));
        assert_eq!(Probe::default().feed(b"#EXTM3U\n#EXT-X-VERSION:3\n"), None);
        assert_eq!(
            Probe::default().feed(&stream(&[(0x24, &[])])[..3 + PACKET * 8]),
            None
        );
    }

    fn ask(address: &str, how: &str, range: &str) -> (String, Vec<u8>) {
        let rest = address.strip_prefix("http://").unwrap();
        let (host, path) = rest.split_once('/').unwrap();
        let mut to = TcpStream::connect(host).unwrap();
        write!(to, "{how} /{path} HTTP/1.1\r\n{range}\r\n").unwrap();
        let mut all = vec![];
        to.read_to_end(&mut all).unwrap();
        let end = all.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        (
            String::from_utf8_lossy(&all[..end]).into(),
            all[end + 4..].into(),
        )
    }

    #[test]
    fn a_folder_is_served_and_nothing_else() {
        let temp = std::env::temp_dir();
        let server = Server::new(&temp, Default::default()).unwrap();
        let folder = server.folder.0.clone();
        std::fs::write(folder.join("live.m3u8"), "0123456789").unwrap();
        let (head, body) = ask(&server.url("live.m3u8"), "GET", "");
        assert!(head.starts_with("HTTP/1.1 200") && head.contains("mpegurl"));
        assert_eq!(body, b"0123456789");
        let (head, body) = ask(&server.url("live.m3u8"), "GET", "range: bytes=2-4\r\n");
        assert!(head.starts_with("HTTP/1.1 206") && head.contains("bytes 2-4/10"));
        assert_eq!(body, b"234");
        assert_eq!(
            ask(&server.url("live.m3u8"), "GET", "Range: bytes=7-\r\n").1,
            b"789"
        );
        assert!(
            ask(&server.url("live.m3u8"), "GET", "Range: bytes=10-\r\n")
                .0
                .contains(" 416 ")
        );
        assert_eq!(ask(&server.url("live.m3u8"), "HEAD", "").1, b"");
        for name in ["../live.m3u8", ".", "a/b", "missing", ""] {
            assert!(
                ask(&server.url(name), "GET", "").0.contains(" 404 "),
                "{name}"
            );
        }
        assert!(
            ask(
                &server.url("live.m3u8").replace(&server.token, "0"),
                "GET",
                ""
            )
            .0
            .contains(" 404 ")
        );
        assert!(
            ask(&server.url("live.m3u8"), "POST", "")
                .0
                .contains(" 405 ")
        );
        drop(server);
        for _ in 0..50 {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!folder.exists());
    }

    type Answer = Box<dyn Fn(&str) -> Vec<u8> + Send>;

    /// Answers requests one after the other with what `answer` makes of them,
    /// and closes the connection.
    fn provider(answers: Vec<Answer>) -> String {
        let door = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let address = format!("http://{}/film.mkv", door.local_addr().unwrap());
        std::thread::spawn(move || {
            for answer in answers {
                let (mut guest, _) = door.accept().unwrap();
                let mut request = [0; 4096];
                let count = guest.read(&mut request).unwrap();
                let _ = guest.write_all(&answer(&String::from_utf8_lossy(&request[..count])));
            }
        });
        address
    }

    fn part(film: &[u8], from: usize, to: usize) -> Vec<u8> {
        let head = format!(
            "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {from}-{}/{}\r\n\r\n",
            film.len() - from,
            film.len() - 1,
            film.len(),
        );
        [head.as_bytes(), &film[from..to]].concat()
    }

    #[test]
    fn a_film_is_read_on_after_a_break_and_from_other_places() {
        let film: Vec<u8> = (0..3_000_000u32).map(|n| (n / 7) as u8).collect();
        let (a, b, c) = (film.clone(), film.clone(), film.clone());
        let url = provider(vec![
            Box::new(move |_| {
                let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", a.len());
                [head.as_bytes(), &a[..1_000_000]].concat()
            }),
            Box::new(move |request| {
                assert!(request.contains("Range: bytes=1000000-"));
                part(&b, 1_000_000, b.len())
            }),
            Box::new(move |request| {
                assert!(request.contains("Range: bytes=10-"));
                part(&c, 10, c.len())
            }),
        ]);
        let mut source = Source::new(&url, &Default::default(), false, Default::default());
        let mut all = vec![];
        let mut part = vec![0; 100_000];
        while let Some(count) = source.read(&mut part).filter(|n| *n > 0) {
            all.extend_from_slice(&part[..count]);
        }
        assert!(all == film);
        assert_eq!(source.size, Some(3_000_000));
        source.seek(10);
        assert_eq!(source.read(&mut part[..5]), Some(5));
        // Near enough to read on.
        source.seek(1000);
        let count = source.read(&mut part).unwrap();
        assert!(count > 0 && part[..count] == film[1000..1000 + count]);
    }

    #[test]
    fn a_live_stream_is_taken_up_again() {
        let all = stream(&[(0x24, &[]), (0x0f, &[])]);
        let (a, b) = (all.clone(), all.clone());
        let head = b"HTTP/1.1 200 OK\r\n\r\n";
        let url = provider(vec![
            Box::new(move |_| [head, &a[..]].concat()),
            Box::new(move |_| [head, &b[..]].concat()),
            Box::new(|_| b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n".to_vec()),
        ]);
        let mut source = Source::new(&url, &Default::default(), true, Default::default());
        assert!(source.look().unwrap().needs_work());
        let (mut got, mut part) = (vec![], [0; 1000]);
        while got.len() < all.len() * 2 {
            let count = source.read(&mut part).unwrap();
            got.extend_from_slice(&part[..count]);
        }
        assert!(got == [&all[..], &all].concat());
        let mut other = Source::new(&url, &Default::default(), true, Default::default());
        assert_eq!(other.look().unwrap_err().to_string(), "HTTP status 404");
    }
}
