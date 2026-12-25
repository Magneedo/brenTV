//! Videos made fit for Apple's player: live streams and films while they
//! play, files for good. `ios/convert.c` does the work.

use std::ffi::{CString, c_char, c_int, c_void};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering::Relaxed};
use std::time::{Duration, Instant};

use crate::media::free_space;
use crate::net::REDIRECT_BLOCKED;
use crate::relay::{Folder, PREFIX, Program, Server, Source};
use crate::util::size;

type Read = extern "C" fn(*mut Source, *mut u8, c_int) -> c_int;
type Seek = extern "C" fn(*mut Source, i64, c_int) -> i64;

#[repr(C)]
struct Input {
    name: *const c_char,
    from: *mut c_void,
    read: Option<Read>,
    seek: Option<Seek>,
    stop: *const AtomicBool,
}

#[repr(C)]
pub struct Facts {
    /// Seconds, or 0.
    pub duration: f64,
    pub audios: i32,
    pub video: bool,
    /// Plays as it is.
    pub fits: bool,
}

#[derive(Clone, Copy)]
#[repr(C)]
enum How {
    Live,
    Film,
    File,
    /// A file whose pictures and sound are all encoded again.
    Anew,
}

unsafe extern "C" {
    fn tv_open(source: *const Input) -> *mut c_void;
    fn tv_look(movie: *const c_void) -> Facts;
    fn tv_convert(
        movie: *mut c_void,
        how: How,
        to: *const c_char,
        start: f64,
        most: i64,
        begun: *const AtomicI64,
        done: *const AtomicI64,
    ) -> bool;
    fn tv_close(movie: *mut c_void);
}

extern "C" fn read(source: *mut Source, to: *mut u8, room: c_int) -> c_int {
    const EOF: c_int = -0x20464f45;
    const BROKEN: c_int = -libc::EIO;
    let to = unsafe { std::slice::from_raw_parts_mut(to, room as usize) };
    match unsafe { &mut *source }.read(to) {
        Some(0) => EOF,
        Some(count) => count as c_int,
        None => BROKEN,
    }
}

extern "C" fn seek(source: *mut Source, to: i64, how: c_int) -> i64 {
    const SIZE: c_int = 0x10000;
    let source = unsafe { &mut *source };
    if how & SIZE != 0 {
        return source.size.unwrap_or(-1);
    }
    source.seek(to);
    to
}

/// A video whose parts are known.
struct Movie {
    it: *mut c_void,
    source: *mut Source,
    stop: Arc<AtomicBool>,
}

unsafe impl Send for Movie {}

impl Drop for Movie {
    fn drop(&mut self) {
        unsafe {
            if !self.it.is_null() {
                tv_close(self.it);
            }
            if !self.source.is_null() {
                drop(Box::from_raw(self.source));
            }
        }
    }
}

impl Movie {
    fn open(
        name: CString,
        source: *mut Source,
        can_seek: bool,
        stop: &Arc<AtomicBool>,
    ) -> Option<Movie> {
        let input = Input {
            name: name.as_ptr(),
            from: source.cast(),
            read: Some(read),
            seek: can_seek.then_some(seek),
            stop: Arc::as_ptr(stop),
        };
        let mut movie = Movie {
            it: null_mut(),
            source,
            stop: stop.clone(),
        };
        movie.it = unsafe { tv_open(&input) };
        (!movie.it.is_null()).then_some(movie)
    }

    /// `end`: how such files are called. `wait`: seconds to find out what it
    /// is.
    fn stream(mut source: Source, end: &str, live: bool, wait: u64) -> Option<Movie> {
        let name = CString::new(format!("input.{end}")).ok()?;
        let stop = source.stop.clone();
        source.until = Some(Instant::now() + Duration::from_secs(wait));
        if !live {
            source.read(&mut [])?;
        }
        let can_seek = source.can_seek;
        let movie = Movie::open(name, Box::into_raw(Box::new(source)), can_seek, &stop)?;
        unsafe { (*movie.source).until = None };
        Some(movie)
    }

    fn file(path: &Path, stop: &Arc<AtomicBool>) -> Option<Movie> {
        // Its name could look like an address.
        let name = [b"file:", path.as_os_str().as_bytes()].concat();
        Movie::open(CString::new(name).ok()?, null_mut(), true, stop)
    }

    fn look(&self) -> Facts {
        unsafe { tv_look(self.it) }
    }

    /// `begun` tells where it really begins: at the next whole picture before
    /// `start`. False unless all of it was converted.
    fn convert(
        self,
        how: How,
        to: &Path,
        start: f64,
        most: i64,
        begun: &AtomicI64,
        done: &AtomicI64,
    ) -> bool {
        let Ok(to) = CString::new(to.as_os_str().as_bytes()) else {
            return false;
        };
        unsafe {
            tv_convert(self.it, how, to.as_ptr(), start, most, begun, done)
                && !self.stop.load(Relaxed)
        }
    }
}

// --- While it plays ---

/// Something Apple's player can open; it goes away with this.
pub struct Ready {
    pub url: String,
    /// Where in the film it begins, in seconds.
    pub offset: f64,
    /// Nothing is added any more.
    pub ended: Arc<AtomicBool>,
    /// It ends before the film does, because the connection broke.
    pub cut: Arc<AtomicBool>,
    _server: Server,
}

pub enum Found {
    /// Apple's player may open the address itself. `again`: if it can't, this
    /// can be converted.
    Direct {
        again: bool,
    },
    Ready(Ready),
    /// With the reason, if there is something to say.
    Failed(Option<String>),
}

/// Starts to convert, and waits for something to play.
fn begin(movie: Movie, how: How, start: f64, wait: u64) -> Option<Ready> {
    let stop = movie.stop.clone();
    let cut = unsafe { &*movie.source }.cut.clone();
    let server = Server::new(&std::env::temp_dir(), stop.clone()).ok()?;
    let (ended, begun) = (
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicI64::new(0)),
    );
    let (folder, end, from) = (server.folder.clone(), ended.clone(), begun.clone());
    let short = cut.clone();
    std::thread::spawn(move || {
        if !movie.convert(how, &folder.0, start, 0, &from, &AtomicI64::new(0)) {
            short.store(true, Relaxed);
        }
        end.store(true, Relaxed);
    });
    let own = |name| server.folder.0.join(name);
    let until = Instant::now() + Duration::from_secs(wait);
    loop {
        let over = ended.load(Relaxed);
        let list = std::fs::read_to_string(own("live.m3u8")).unwrap_or_default();
        let pieces = list.matches("#EXTINF").count();
        // A short film may have only one.
        if pieces >= 2 || (over && pieces == 1 && list.contains("#EXT-X-ENDLIST")) {
            break;
        }
        if over || stop.load(Relaxed) || Instant::now() > until {
            return None;
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    let mut name = "live.m3u8";
    if let Ok(list) = std::fs::read_to_string(own("master.m3u8")) {
        // Whether there are subtitles is up to the person.
        let list = list.replace("DEFAULT=YES", "DEFAULT=NO,AUTOSELECT=YES");
        if std::fs::write(own("play.m3u8"), list).is_ok() {
            name = "play.m3u8";
        }
    }
    let offset = begun.load(Relaxed) as f64 / 1e6;
    Some(Ready {
        url: server.url(name),
        offset,
        ended,
        cut,
        _server: server,
    })
}

/// Finds out what a live stream needs, and starts with it. `always`: even if
/// it should play as it is.
pub fn live(url: &str, headers: &[String; 3], always: bool, stop: Arc<AtomicBool>) -> Found {
    let mut source = Source::new(url, headers, true, stop);
    let program = match source.look() {
        Ok(program) => program,
        Err(e) if e.to_string() == REDIRECT_BLOCKED => {
            return Found::Failed(Some(REDIRECT_BLOCKED.into()));
        }
        // Its playlist may still work; Apple's player tells if not.
        Err(_) => return Found::Direct { again: false },
    };
    let known = program != Program::default();
    if !known || !(always || program.needs_work()) {
        return Found::Direct { again: known };
    }
    match Movie::stream(source, "ts", true, 20).and_then(|m| begin(m, How::Live, 0.0, 20)) {
        Some(ready) => Found::Ready(ready),
        None if program.needs_work() => Found::Failed(None),
        None => Found::Direct { again: false },
    }
}

/// Converts a film from near `start` seconds on.
pub fn film(url: &str, headers: &[String; 3], start: f64, stop: Arc<AtomicBool>) -> Found {
    let source = Source::new(url, headers, false, stop);
    let end = ending(url);
    let fine = (1..=5).contains(&end.len()) && end.bytes().all(|b| b.is_ascii_alphanumeric());
    let Some(movie) = Movie::stream(source, if fine { &end } else { "mkv" }, false, 40) else {
        return Found::Failed(None);
    };
    let facts = movie.look();
    if !facts.video {
        return Found::Failed(None);
    }
    // All of it is kept here while it plays.
    let whole = unsafe { (*movie.source).size }.unwrap_or(0);
    if whole > 0 && free_space(&std::env::temp_dir()).is_ok_and(|free| free < whole + (256 << 20)) {
        return Found::Failed(Some(format!(
            "Not enough free space to play this video: it needs about {} while it plays.",
            size(whole)
        )));
    }
    // One that was seen to the end starts over.
    let seen = facts.duration > 0.0 && start >= facts.duration - 30.0;
    match begin(movie, How::Film, if seen { 0.0 } else { start }, 45) {
        Some(ready) => Found::Ready(ready),
        None => Found::Failed(None),
    }
}

/// What a file is called at the end, in small letters.
pub fn ending(name: &str) -> String {
    let name = name
        .split(['?', '#'])
        .next()
        .unwrap_or("")
        .rsplit('/')
        .next()
        .unwrap_or("");
    name.rsplit_once('.')
        .map_or(String::new(), |n| n.1.to_ascii_lowercase())
}

// --- For good ---

/// A finished MP4: the file itself, or one that fits already.
pub struct Made(pub PathBuf);

const FAILED: &str =
    "Could not prepare MP4. Your original download is kept; retry with brenTV open.";

/// Makes an MP4 of a file; `done` is told how far that is, in thousandths.
/// The error is empty when it was stopped.
pub fn mp4(from: &Path, id: u64, stop: &Arc<AtomicBool>, done: &AtomicI64) -> Result<Made, String> {
    let result = make(from, id, stop, done);
    match stop.load(Relaxed) {
        true => Err(String::new()),
        false => result.map_err(String::from),
    }
}

fn make(
    from: &Path,
    id: u64,
    stop: &Arc<AtomicBool>,
    done: &AtomicI64,
) -> Result<Made, &'static str> {
    const NO_ROOM: &str =
        "Not enough free space to prepare MP4. Your download is kept; free space and retry.";
    const SPARE: i64 = 32 << 20;
    let bytes = std::fs::metadata(from)
        .map_err(|_| "The downloaded file is missing. Download it again.")?
        .len() as i64;
    let facts = Movie::file(from, stop).ok_or(FAILED)?.look();
    if !facts.video {
        return Err("This download has no readable video track.");
    }
    if facts.fits {
        return Ok(Made(from.into()));
    }
    let to = Folder(std::env::temp_dir().join(format!("{PREFIX}convert-{id}")));
    std::fs::create_dir_all(&to.0).map_err(|_| FAILED)?;
    let most = (facts.duration * (8e6 + facts.audios as f64 * 192e3) / 8.0) as i64;
    if free_space(&to.0).map_err(|_| FAILED)? < bytes.max(most).saturating_add(64 << 20) {
        return Err(NO_ROOM);
    }
    let out = to.0.join("video.mp4");
    for how in [How::File, How::Anew] {
        let room = free_space(&to.0).map_err(|_| FAILED)? - SPARE;
        if room <= 0 {
            return Err(NO_ROOM);
        }
        let movie = Movie::file(from, stop).ok_or(FAILED)?;
        let time = Arc::new(AtomicI64::new(0));
        let good = std::thread::scope(|s| {
            let work = s.spawn(|| movie.convert(how, &out, 0.0, room, &AtomicI64::new(0), &time));
            while !work.is_finished() {
                let part = time.load(Relaxed) as f64 / 1e6 / facts.duration.max(1.0);
                done.store((part * 1000.0).min(990.0) as i64, Relaxed);
                std::thread::sleep(Duration::from_millis(100));
            }
            work.join().unwrap_or(false)
        });
        if stop.load(Relaxed) {
            return Err(FAILED);
        }
        if !good {
            if free_space(&to.0).is_ok_and(|free| free < SPARE * 2) {
                return Err(
                    "MP4 preparation ran out of free space. Your download is kept; free space and retry.",
                );
            }
            continue;
        }
        // It takes the place of the original only if it is whole.
        let made = Movie::file(&out, stop).ok_or(FAILED)?.look();
        let off = (made.duration - facts.duration).abs();
        if made.fits && (facts.duration == 0.0 || off <= (facts.duration * 0.01).clamp(0.25, 1.0)) {
            let kept = std::env::temp_dir().join(format!("{PREFIX}{id}.mp4"));
            std::fs::rename(&out, &kept).map_err(|_| FAILED)?;
            return Ok(Made(kept));
        }
    }
    Err("Could not prepare this video as MP4. Your download is kept; retry with brenTV open.")
}
