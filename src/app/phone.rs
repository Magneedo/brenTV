//! An iPhone: Apple's player shows the videos, over everything else. What it
//! doesn't know is converted, films and channels while they play, files and
//! downloads for good.

use std::sync::atomic::{AtomicBool, AtomicI64, Ordering::Relaxed};

use super::loads::{After, Load};
use super::play::{Among, Playing, is_local};
use super::*;
use crate::convert::{self, Found, Made, Ready};
use crate::hls;
use crate::ios::{self, Video};
use crate::media::{Folder, Progress};
use crate::relay;
use crate::state::{Download, Loaded};

type Picked = Box<dyn FnOnce(&mut App, PathBuf) + Send>;
type Saved = Box<dyn FnOnce(&mut App, bool) + Send>;

#[derive(Default)]
pub struct Phone {
    /// Tells an opening from earlier ones.
    run: u32,
    /// Ends what prepares the next video.
    opening: Option<Arc<AtomicBool>>,
    /// What the player reads if not the provider's own address.
    ready: Option<Ready>,
    /// It can be converted if the player doesn't show it.
    again: bool,
    /// The player is there, maybe only as a small picture.
    shown: bool,
    /// Plays once the player is gone.
    next: Option<(Item, Among)>,
    picked: Option<Picked>,
    saved: Option<(PathBuf, Saved)>,
}

const NO_CHANNEL: &str =
    "This channel could not be prepared for Apple’s player. It may be offline.";
const NO_FILM: &str = "This video could not be prepared for Apple’s player. Try Download instead.";
const NO_PLAYER: &str =
    "Apple’s player could not open this video. The format may not be supported.";
const HEADERS: &str = "Apple’s player cannot play sources that require these custom headers.";

impl App {
    // --- Playing ---

    pub fn play(&mut self, item: Item, among: Among) {
        if self.phone.opening.is_some() || self.phone.next.is_some() {
            return self.say("Switching videos. Try again in a moment.");
        }
        if self.phone.shown {
            self.phone.next = Some((item, among));
            return ios::stop();
        }
        let now = self.offline(&item).unwrap_or_else(|| self.preferred(&item));
        let source = if is_local(&now) { 0 } else { now.key.source };
        self.room(source, Box::new(App::ask_for_room), move |app| {
            if app.phone.opening.is_some() || app.phone.shown {
                return;
            }
            if !item.key.key.is_empty() {
                app.store.watched(&item);
            }
            app.player.on = Some(Playing::new(now, item, among, vec![]));
            app.prepare(false);
        });
    }

    /// Finds out how the video can be shown. `again`: the player refused what
    /// the provider sends.
    fn prepare(&mut self, again: bool) {
        let Some(on) = &self.player.on else { return };
        let (item, live) = (on.item.clone(), on.item.is_live());
        if is_local(&item) {
            return self.show(None, false);
        }
        let headers = self.store.headers(&item);
        let knows = ["", "mp4", "m4v", "mov", "m3u8"].contains(&&convert::ending(&item.url)[..]);
        if !live && knows && !again && !is_special(&headers) {
            return self.show(None, true);
        }
        let media = &self.store.state.media;
        let always = again
            || is_special(&headers)
            || media.relay_always
            || media.relayed.contains(&item.key);
        let start = self.left_at(&item).unwrap_or(0) as f64;
        let stop = Arc::new(AtomicBool::new(false));
        self.phone.opening = Some(stop.clone());
        self.phone.run += 1;
        let run = self.phone.run;
        self.after("opening", 400, move |app| {
            let title = if live {
                "Opening channel…"
            } else {
                "Preparing video…"
            };
            let dialog = Dialog::new(title).part(Part::Busy).buttons(&["Cancel"]);
            app.ask(dialog.then(|app, _| app.cancel_opening()));
        });
        std::thread::spawn(move || {
            let found = match live {
                true => convert::live(&item.url, &headers, always, stop),
                false => convert::film(&item.url, &headers, start, stop),
            };
            jobs::reply(move |app: &mut App| app.prepared(run, again, found));
        });
    }

    fn cancel_opening(&mut self) {
        if let Some(stop) = self.phone.opening.take() {
            stop.store(true, Relaxed);
        }
        self.phone.run += 1;
        self.player.on = None;
    }

    fn prepared(&mut self, run: u32, again: bool, found: Found) {
        // What nobody waits for any more ends with `found`.
        if run != self.phone.run {
            return;
        }
        self.phone.opening = None;
        self.cancel("opening");
        self.dialogs.retain(|d| !d.is_busy());
        let live = self.player.on.as_ref().is_some_and(|on| on.item.is_live());
        match found {
            Found::Direct { again } => self.show(None, again),
            Found::Ready(ready) => {
                if let Some(on) = self.player.on.as_ref().filter(|_| live && again) {
                    // The next time it goes this way at once.
                    let key = on.item.key.clone();
                    let relayed = &mut self.store.state.media.relayed;
                    relayed.retain(|k| *k != key);
                    relayed.push(key);
                    let old = relayed.len().saturating_sub(300);
                    relayed.drain(..old);
                    self.store.touch();
                }
                self.show(Some(ready), false);
            }
            Found::Failed(why) => {
                self.over();
                self.say(why.unwrap_or(if live { NO_CHANNEL } else { NO_FILM }.into()));
            }
        }
    }

    /// Has Apple's player come up. `again`: without a word if it can't show
    /// this, as there is another way.
    fn show(&mut self, ready: Option<Ready>, again: bool) {
        let Some(on) = &self.player.on else { return };
        let item = on.item.clone();
        let live = item.is_live();
        let title = self.playing_title(&item);
        let start = self
            .left_at(&item)
            .filter(|_| !live && ready.is_none())
            .unwrap_or(0);
        let headers = if is_local(&item) {
            Default::default()
        } else {
            self.store.headers(&item)
        };
        let s = &self.store.state.settings;
        let list = hls::playlist_twin(&item.url).filter(|_| s.prefer_hls && live);
        let video = Video {
            url: ready
                .as_ref()
                .map_or(list.as_deref().unwrap_or(&item.url), |r| &r.url),
            agent: if ready.is_some() { "" } else { &headers[1] },
            title: &title,
            start: start as f64,
            whole: ready.is_some() && !live,
            live,
            background: s.background_audio,
            corner: s.auto_pip,
            quiet: again,
        };
        if (ready.is_none() && is_special(&headers)) || !ios::play(&video) {
            self.over();
            return self.say(HEADERS);
        }
        if let Some(on) = &mut self.player.on {
            (on.title, on.saved) = (title, start as f64);
        }
        (self.phone.ready, self.phone.again, self.phone.shown) = (ready, again, true);
        self.watch_stream();
    }

    /// Closes the player when nothing more comes of a channel: its picture
    /// would just stand still.
    fn watch_stream(&mut self) {
        let live = self.player.on.as_ref().is_some_and(|on| on.item.is_live());
        let Some(ready) = self.phone.ready.as_ref().filter(|_| live) else {
            return;
        };
        match ready.ended.load(Relaxed) {
            true => ios::stop(),
            false => self.after("stream", 1000, App::watch_stream),
        }
    }

    /// Where the player is.
    pub fn played(&mut self, seconds: f64) {
        let at = seconds + self.phone.ready.as_ref().map_or(0.0, |r| r.offset);
        let Some(on) = self.player.on.as_mut().filter(|on| !on.item.is_live()) else {
            return;
        };
        // After its end it goes on when somebody moves back.
        (on.time, on.over) = (Some(at), false);
        if (at - on.saved).abs() >= 10.0 {
            self.keep_position();
            // The app may be ended without a word.
            self.store.save();
        }
    }

    pub fn played_all(&mut self) {
        let ready = self.phone.ready.as_ref();
        let cut = ready.is_some_and(|r| r.cut.load(Relaxed));
        if !cut && self.player.on.as_ref().is_some_and(|on| !on.item.is_live()) {
            self.play_ended();
        }
    }

    /// The player is gone.
    pub fn closed(&mut self, failed: bool) {
        self.phone.shown = false;
        if failed && std::mem::take(&mut self.phone.again) && self.phone.next.is_none() {
            return self.prepare(true);
        }
        self.over();
        if let Some((item, among)) = self.phone.next.take() {
            self.play(item, among);
        } else if failed {
            self.say(NO_PLAYER);
        }
    }

    fn over(&mut self) {
        self.keep_position();
        self.cancel("stream");
        self.phone.ready = None;
        self.player.on = None;
        self.store.save();
        self.pump();
    }

    pub fn stop_player(&mut self) {
        ios::stop();
    }

    // --- MP4 ---

    /// What to play for a file. Nothing if an MP4 is made of it first.
    pub fn playable(&mut self, path: &Path) -> Option<PathBuf> {
        const OTHERS: [&str; 13] = [
            "mkv", "avi", "webm", "mpeg", "mpg", "ts", "m2ts", "mts", "vob", "wmv", "flv", "ogv",
            "ogm",
        ];
        let own = path.to_string_lossy().into_owned();
        if !OTHERS.contains(&&convert::ending(&own)[..]) {
            return Some(path.into());
        }
        let made = path.with_extension("mp4");
        if made.exists() {
            return Some(made);
        }
        let (file, id) = (made.to_string_lossy().into_owned(), self.new_id());
        let all = &mut self.store.state.downloads;
        let same = |d: &Download| d.original.as_ref() == Some(&own) && d.state != Loaded::Completed;
        if all.iter().any(same) {
            self.say("This video is already being prepared. Open the progress indicator.");
            return None;
        }
        if all.iter().any(|d| d.file == file) || Path::new(&format!("{file}.part")).exists() {
            self.say("An MP4 or download already uses this name.");
            return None;
        }
        match all.iter_mut().find(|d| d.file == own) {
            Some(job) => {
                (job.file, job.original, job.throwaway) = (file, Some(own), false);
                (job.state, job.attempts, job.retry_at, job.note) = (Loaded::Queued, 0, 0, None);
            }
            None => {
                let size = std::fs::metadata(path).map_or(0, |m| m.len()) as i64;
                all.push(Download {
                    id,
                    key: None,
                    title: path
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into(),
                    identity: 0,
                    file,
                    state: Loaded::Queued,
                    bytes: size,
                    total: size,
                    attempts: 0,
                    retry_at: 0,
                    etag: None,
                    modified: None,
                    note: None,
                    original: Some(own),
                    throwaway: false,
                    made: None,
                });
            }
        }
        self.store.touch();
        self.say_for(
            "Preparing MP4. Keep brenTV open; progress is in the bottom corner. The MP4 replaces the original when it is ready.",
            6.0,
        );
        self.store.save();
        self.pump();
        None
    }

    /// Everything arrived: now it becomes an MP4.
    pub(super) fn download_done(&mut self, id: u64) {
        if let Some(job) = self.job(id) {
            (job.original, job.throwaway) = (Some(job.part()), true);
            (job.state, job.attempts, job.retry_at) = (Loaded::Queued, 0, 0);
        }
        self.store.touch();
    }

    /// Makes the MP4 of a download, one after the other.
    pub(super) fn convert(&mut self, id: u64) {
        if self.loads.running.iter().any(|l| l.source == 0) {
            return;
        }
        let Some(job) = self.job(id) else { return };
        // It was put in its place, but the app ended before that was noted.
        if job.made.is_some() && job.made == relay::number(Path::new(&job.file)) {
            return self.published(id, true);
        }
        let (from, total) = (
            PathBuf::from(job.original.clone().unwrap_or_default()),
            job.total.max(1),
        );
        (job.state, job.bytes) = (Loaded::Converting, 0);
        self.store.touch();
        let progress = Arc::new(Progress::default());
        progress.total.store(total, Relaxed);
        self.loads.running.push(Load {
            id,
            source: 0,
            progress: progress.clone(),
            then: None,
            speed: 0.0,
            from: (Instant::now(), 0),
        });
        stay_awake(true);
        std::thread::spawn(move || {
            let thousandths = AtomicI64::new(0);
            let made = std::thread::scope(|s| {
                let work = s.spawn(|| convert::mp4(&from, id, &progress.stop, &thousandths));
                while !work.is_finished() {
                    let part = total as f64 * thousandths.load(Relaxed) as f64 / 1000.0;
                    progress.bytes.store(part as i64, Relaxed);
                    std::thread::sleep(Duration::from_millis(100));
                }
                work.join().unwrap_or(Err(
                    "Could not prepare MP4. Your original download is kept.".into(),
                ))
            });
            jobs::reply(move |app: &mut App| app.converted(id, made));
        });
        self.after("progress", 1000, App::count_downloads);
    }

    fn converted(&mut self, id: u64, made: Result<Made, String>) {
        const PAUSED: &str =
            "MP4 preparation paused. Keep brenTV open and tap Resume; your download is kept.";
        stay_awake(false);
        let Some(at) = self.loads.running.iter().position(|l| l.id == id) else {
            return;
        };
        let then = self.loads.running.remove(at).then;
        if let Some(job) = self.job(id) {
            job.bytes = job.total;
        }
        match (then, made) {
            (Some(After::Remove), _) => self.remove_download(id, false),
            (_, Ok(Made(file))) => self.publish(id, file),
            (None, Err(why)) if !why.is_empty() => self.download_failed(id, why, false),
            (then, Err(_)) => {
                if let Some(job) = self.job(id) {
                    job.state = Loaded::Paused;
                    // Nobody asked for it: the system wants its time back.
                    job.note = then.is_none().then(|| PAUSED.into());
                }
            }
        }
        self.store.touch();
        self.store.save();
        self.pump();
    }

    /// Gives a finished MP4 its name, unless something else has it.
    fn publish(&mut self, id: u64, made: PathBuf) {
        let Some(job) = self.job(id) else { return };
        job.made = relay::number(&made);
        let (to, kept) = (job.file.clone(), job.original.as_deref() == made.to_str());
        self.store.touch();
        self.store.save();
        // Only once it is written down which one is ours.
        jobs::run(jobs::Kind::Write, move || {
            let done = std::fs::hard_link(&made, &to).is_ok();
            if !kept {
                let _ = std::fs::remove_file(&made);
            }
            jobs::reply(move |app: &mut App| app.published(id, done));
        });
    }

    fn published(&mut self, id: u64, done: bool) {
        let Some(job) = self.job(id) else { return };
        job.made = None;
        if !done {
            let text = "An MP4 already uses this name. Move it before retrying.";
            return self.download_failed(id, text.into(), false);
        }
        let size = std::fs::metadata(&job.file).map_or(job.total, |m| m.len() as i64);
        (job.bytes, job.total) = (size, size);
        self.download_complete(id);
        self.store.touch();
        self.store.save();
        self.drop_originals();
        self.pump();
    }

    /// The MP4 takes the place of what it was made from.
    fn drop_originals(&mut self) {
        let mut old = vec![];
        for job in self
            .store
            .state
            .downloads
            .iter_mut()
            .filter(|d| d.state == Loaded::Completed)
        {
            if Path::new(&job.file).exists() {
                old.extend(job.original.take_if(|old| **old != job.file));
            }
        }
        if !old.is_empty() {
            self.store.touch();
            self.store.save();
            jobs::run(jobs::Kind::Write, move || {
                old.iter().for_each(|o| drop(std::fs::remove_file(o)))
            });
        }
        if let Some(page) = self.page::<files::Files>() {
            page.stale = true;
        }
    }

    // --- The system ---

    /// Before anything else at the start.
    pub(super) fn settle_in(&mut self) {
        relay::clear(&std::env::temp_dir());
        let home = std::env::var("HOME").unwrap_or_default();
        let state = &mut self.store.state;
        let media = &mut state.media;
        for folder in [&mut media.recordings, &mut media.movies, &mut media.series] {
            folder.clear();
        }
        for folder in [Folder::Movies, Folder::Series] {
            let _ = std::fs::create_dir_all(media.folder(folder));
        }
        let files = state
            .downloads
            .iter_mut()
            .flat_map(|d| [Some(&mut d.file), d.original.as_mut()]);
        let own = state.local.iter_mut().map(|l| &mut l.0);
        let lists = state
            .sources
            .iter_mut()
            .filter(|s| s.kind == SourceKind::File)
            .map(|s| &mut s.url);
        files
            .flatten()
            .chain(own)
            .chain(lists)
            .for_each(|path| mend(path, &home));
        self.drop_originals();
    }

    pub fn pick(&mut self, _: &'static str, act: impl FnOnce(&mut App, PathBuf) + Send + 'static) {
        self.phone.picked = Some(Box::new(act));
        ios::pick();
    }

    /// The person chose this file, which is a copy that belongs to the app.
    pub fn picked(&mut self, path: PathBuf) {
        if let Some(act) = self.phone.picked.take() {
            act(self, path);
        }
    }

    pub fn save_file(
        &mut self,
        _: &str,
        name: String,
        bytes: Vec<u8>,
        done: impl FnOnce(&mut App, bool) + Send + 'static,
    ) {
        let folder = std::env::temp_dir().join(format!("{}save", relay::PREFIX));
        let path = folder.join(name);
        if std::fs::create_dir_all(&folder).is_err() || !share::write(&path, &bytes) {
            return done(self, false);
        }
        ios::save(&path.to_string_lossy());
        self.phone.saved = Some((path, Box::new(done)));
    }

    /// Whether the person found a place for the file.
    pub fn saved(&mut self, done: bool) {
        if let Some((path, act)) = self.phone.saved.take() {
            let _ = std::fs::remove_file(path);
            if done {
                act(self, true);
            }
        }
    }

    /// Puts a chosen playlist where it can be read again later.
    pub(super) fn keep_list(&mut self, path: PathBuf) -> PathBuf {
        let folder = self.store.folder.join("playlists");
        let used = |p: &Path| {
            self.store
                .state
                .sources
                .iter()
                .any(|s| Path::new(&s.url) == p)
        };
        for old in std::fs::read_dir(&folder).into_iter().flatten().flatten() {
            if !used(&old.path()) {
                let _ = std::fs::remove_file(old.path());
            }
        }
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let kept = folder.join(format!("{}-{name}", self.new_id()));
        let done = std::fs::create_dir_all(&folder).and_then(|()| std::fs::rename(&path, &kept));
        if done.is_ok() { kept } else { path }
    }

    /// The app is put aside and may never come back.
    pub fn rest(&mut self) {
        self.keep_position();
        self.active(false);
        self.sync_rest();
        self.store.touch();
        self.store.save();
    }

    /// The system gives no more time in the background.
    pub fn expired(&mut self) {
        for load in self.loads.running.iter().filter(|l| l.source == 0) {
            load.progress.stop.store(true, Relaxed);
        }
    }
}

/// Whether a provider wants what Apple's player doesn't send.
fn is_special(headers: &[String; 3]) -> bool {
    !headers[0].is_empty() || !headers[2].is_empty()
}

/// Every update moves the app to another folder, and its files with it.
fn mend(path: &mut String, home: &str) {
    let rest = path
        .split_once("/Application/")
        .and_then(|p| p.1.split_once('/'));
    if let Some((_, rest)) = rest.filter(|_| !path.starts_with(home)) {
        *path = format!("{home}/{rest}");
    }
}
