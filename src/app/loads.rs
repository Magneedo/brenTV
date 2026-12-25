//! Downloads: which one runs, and what the person sees of them.

use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;

use super::play::{Among, file_item};
use super::*;
use crate::kind::SERIES;
use crate::media::{self, End, Progress, Transfer};
use crate::state::{Download, Episode, Loaded};
use crate::store::{Item, Show, season_name};
use crate::util::{now, size};

/// What to do with a download once it has stopped.
#[derive(Clone, Copy, PartialEq)]
pub enum After {
    Pause,
    /// Somebody else needs its connection.
    Queue,
    Remove,
}

pub struct Load {
    pub id: u64,
    /// None (0) for an MP4 that is made on this phone.
    pub source: u32,
    pub progress: Arc<Progress>,
    pub then: Option<After>,
    /// Bytes a second, and what they are counted from.
    pub speed: f64,
    pub from: (Instant, i64),
}

#[derive(Default)]
pub struct Loads {
    pub running: Vec<Load>,
    /// Seconds until the numbers are written down again.
    unsaved: u32,
    /// The list is open.
    pub shown: bool,
    /// The program ends: nothing starts any more.
    over: bool,
}

impl Loads {
    pub fn connections(&self, source: u32) -> usize {
        self.running.iter().filter(|l| l.source == source).count()
    }
}

const TAKEN: &str = "A file already uses this name. Rename or move it before downloading.";
const HLS: &str =
    "Downloads need a direct video file. HLS playlists cannot be saved as a single resumable file.";
const INTERRUPTED: &str = "Download interrupted. Check the connection and folder, then retry.";

impl App {
    pub(super) fn job(&mut self, id: u64) -> Option<&mut Download> {
        self.store.state.downloads.iter_mut().find(|d| d.id == id)
    }

    /// The downloaded copy of a video, if it is still there.
    pub fn offline(&self, item: &Item) -> Option<Item> {
        let own = |d: &&Download| !item.key.key.is_empty() && d.key.as_ref() == Some(&item.key);
        let mut files = self
            .store
            .state
            .downloads
            .iter()
            .filter(own)
            .filter_map(|d| d.ready());
        let file = files.find(|f| Path::new(f).exists())?;
        Some(Item {
            url: file.into(),
            ..item.clone()
        })
    }

    /// What was running when the app ended goes on.
    pub fn recover_downloads(&mut self) {
        let mut changed = false;
        for d in &mut self.store.state.downloads {
            if matches!(d.state, Loaded::Loading | Loaded::Converting) {
                d.state = Loaded::Queued;
                changed = true;
            }
            // Finished, but the app ended before it was written down.
            let whole = || std::fs::metadata(&d.file).is_ok_and(|m| m.len() as i64 == d.total);
            if d.state != Loaded::Completed
                && d.original.is_none()
                && d.total > 0
                && whole()
                && !Path::new(&d.part()).exists()
            {
                (d.state, d.bytes, d.note) = (Loaded::Completed, d.total, None);
                changed = true;
            }
        }
        if changed {
            self.store.touch();
        }
        self.pump();
    }

    /// Takes a video into the queue; says why if it can't.
    fn add_download(&mut self, item: &Item) -> Result<(), &'static str> {
        if item
            .url
            .split(['?', '#'])
            .next()
            .unwrap_or("")
            .to_lowercase()
            .ends_with(".m3u8")
        {
            return Err(HLS);
        }
        if !item.url.starts_with("http://") && !item.url.starts_with("https://") {
            return Err("Only HTTP videos can be downloaded.");
        }
        let nothing = Episode::default();
        let show = match &item.episode {
            Some(e) => {
                let row = self.store.find_row(&item.key);
                Some((row.map_or("", |row| self.store.name(row)), e))
            }
            None => (item.kind == SERIES).then_some((&item.name[..], &nothing)),
        };
        let file = media::download_path(&self.store.state.media, &item.name, &item.url, show);
        let all = &self.store.state.downloads;
        if all.iter().any(|d| d.key.as_ref() == Some(&item.key)) {
            return Err("This video is already in Downloads.");
        }
        let job = Download {
            id: self.new_id(),
            key: Some(item.key.clone()),
            title: item.name.clone(),
            identity: self.store.identity(item),
            file,
            state: Loaded::Queued,
            bytes: 0,
            total: 0,
            attempts: 0,
            retry_at: 0,
            etag: None,
            modified: None,
            note: None,
            original: None,
            throwaway: false,
            made: None,
        };
        let there = |path: &str| Path::new(path).exists();
        if there(&job.file) || there(&job.part()) || all.iter().any(|d| d.file == job.file) {
            return Err(TAKEN);
        }
        self.store.state.downloads.push(job);
        self.store.touch();
        Ok(())
    }

    pub fn download(&mut self, item: &Item) {
        if let Err(why) = self.add_download(item) {
            return self.say(why);
        }
        let added = self.first_use(Place::Downloads);
        self.say(match added {
            true => "Downloads added to the bottom bar — change in Settings > Appearance",
            false => "Added to Downloads.",
        });
        self.store.save();
        self.pump();
    }

    pub fn download_season(&mut self, show: Arc<Show>, season: i64) {
        let episodes = show.episodes.iter().filter(|e| e.season == season);
        let all: Vec<Item> = episodes
            .filter_map(|e| self.store.episode_item(show.source, e))
            .collect();
        let dialog = Dialog::new(format!("Download {}?", season_name(season)))
            .text(format!("Queue {} episodes for offline viewing?", all.len()))
            .buttons(&["Cancel", "Download season"]);
        self.ask(dialog.then(move |app, answer| {
            if answer.button != Some(1) {
                return;
            }
            let (mut count, mut failed) = (0, 0);
            for item in &all {
                let known = |d: &Download| d.key.as_ref() == Some(&item.key);
                if app.store.state.downloads.iter().any(known) {
                    continue;
                }
                match app.add_download(item) {
                    Ok(()) => count += 1,
                    Err(_) => failed += 1,
                }
            }
            let mut text = String::new();
            if count > 0 && app.first_use(Place::Downloads) {
                text += "Downloads added to the bottom bar — change in Settings > Appearance. ";
            }
            text += &format!("{count} episodes queued");
            if failed > 0 {
                text += &format!("; {failed} could not be added");
            }
            app.say(text + ".");
            app.store.save();
            app.pump();
        }));
    }

    /// Starts what may run now.
    pub fn pump(&mut self) {
        let queued = |d: &&Download| d.state == Loaded::Queued;
        let all: Vec<Download> = self
            .store
            .state
            .downloads
            .iter()
            .filter(queued)
            .cloned()
            .collect();
        if all.is_empty() || self.loads.over {
            return self.cancel("downloads");
        }
        for job in all {
            if self.loads.running.len() >= self.store.state.media.at_once.clamp(1, 4) {
                break;
            }
            let running = self.loads.running.iter().any(|l| l.id == job.id);
            if running || job.retry_at > now() {
                continue;
            }
            #[cfg(target_os = "ios")]
            if job.original.is_some() {
                self.convert(job.id);
                continue;
            }
            let Some(key) = &job.key else { continue };
            let used = self.connections(key.source, true);
            if used > 0 {
                let own = self.store.state.media.streams;
                let Some(source) = self.store.source(key.source).cloned() else {
                    continue;
                };
                match if own > 0 {
                    Some(own)
                } else {
                    media::known_limit(&source)
                } {
                    Some(limit) if used < limit => {}
                    Some(_) => continue,
                    None => {
                        work(move || media::provider_limit(&source), |app, _| app.pump());
                        break;
                    }
                }
            }
            self.start_download(job);
        }
        self.after("downloads", 2000, App::pump);
    }

    fn start_download(&mut self, job: Download) {
        let item = job.key.as_ref().and_then(|k| self.store.find(k));
        let Some(item) = item.filter(|i| self.store.identity(i) == job.identity) else {
            let text = "The source or video changed. Cancel this job and download it again.";
            return self.download_failed(job.id, text.into(), false);
        };
        let other = |d: &&Download| d.id != job.id && d.state == Loaded::Loading;
        let rest = self
            .store
            .state
            .downloads
            .iter()
            .filter(other)
            .map(|d| (d.total - d.bytes).max(0));
        let transfer = Transfer {
            url: item.url.clone(),
            part: job.part().into(),
            headers: self.store.headers(&item),
            total: job.total,
            etag: job.etag.clone(),
            modified: job.modified.clone(),
            reserved: rest.sum(),
        };
        let progress = Arc::new(Progress::default());
        progress.bytes.store(job.bytes, Relaxed);
        let own = progress.clone();
        let id = job.id;
        self.loads.running.push(Load {
            id,
            source: item.key.source,
            progress,
            then: None,
            speed: 0.0,
            from: (Instant::now(), 0),
        });
        if let Some(job) = self.job(id) {
            job.state = Loaded::Loading;
        }
        self.store.touch();
        std::thread::spawn(move || {
            let end = transfer.run(&own);
            jobs::reply(move |app: &mut App| app.download_ended(id, end));
        });
        self.after("progress", 1000, App::count_downloads);
    }

    /// Reads how far the transfers are.
    pub(super) fn count_downloads(&mut self) {
        for i in 0..self.loads.running.len() {
            let load = &mut self.loads.running[i];
            let bytes = load.progress.bytes.load(Relaxed);
            let time = load.from.0.elapsed().as_secs_f64();
            // The first look only tells how much was there already.
            if load.from.1 > 0 {
                load.speed = (bytes - load.from.1).max(0) as f64 / time.max(0.1);
            }
            load.from = (Instant::now(), bytes);
            let (id, progress) = (load.id, load.progress.clone());
            self.note_progress(id, &progress);
        }
        self.loads.unsaved += 1;
        if self.loads.unsaved >= 5 {
            self.loads.unsaved = 0;
            self.store.touch();
        }
        if !self.loads.running.is_empty() {
            self.after("progress", 1000, App::count_downloads);
        }
    }

    fn note_progress(&mut self, id: u64, progress: &Progress) {
        let Some(job) = self.job(id) else { return };
        let total = progress.total.load(Relaxed);
        job.bytes = progress.bytes.load(Relaxed);
        if total > 0 {
            job.total = total;
            job.note = None;
        }
        if job.state == Loaded::Loading {
            let seen = progress
                .seen
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            (job.etag, job.modified) = seen;
        }
    }

    fn download_ended(&mut self, id: u64, end: End) {
        let Some(at) = self.loads.running.iter().position(|l| l.id == id) else {
            return;
        };
        let load = self.loads.running.remove(at);
        self.note_progress(id, &load.progress);
        match (load.then, end) {
            (Some(After::Remove), _) => self.remove_download(id, false),
            (_, End::Done) => self.download_done(id),
            (Some(After::Queue), _) => self.queue_download(id, now() + 2),
            (Some(After::Pause), _) => {
                if let Some(job) = self.job(id) {
                    job.state = Loaded::Paused;
                }
            }
            (None, End::Stopped) => self.queue_download(id, 0),
            (None, End::Failed(text)) => self.download_failed(id, text, false),
            (None, End::Broken(_)) => self.download_failed(id, INTERRUPTED.into(), true),
        }
        self.store.touch();
        self.store.save();
        self.pump();
    }

    fn queue_download(&mut self, id: u64, retry_at: i64) {
        if let Some(job) = self.job(id) {
            (job.state, job.retry_at) = (Loaded::Queued, retry_at);
        }
    }

    /// `again`: it may work later without the person.
    pub(super) fn download_failed(&mut self, id: u64, text: String, again: bool) {
        if let Some(job) = self.job(id) {
            job.attempts += 1;
            job.note = Some(text);
            job.state = if again && job.attempts < 4 {
                Loaded::Queued
            } else {
                Loaded::Failed
            };
            job.retry_at = now() + (1 << job.attempts.clamp(1, 5));
        }
        self.store.touch();
    }

    #[cfg(not(target_os = "ios"))]
    fn download_done(&mut self, id: u64) {
        let Some(job) = self.job(id) else { return };
        if Path::new(&job.file).exists() {
            let text = "The destination already exists. Move it before retrying.";
            return self.download_failed(id, text.into(), false);
        }
        match std::fs::rename(job.part(), &job.file) {
            Ok(()) => self.download_complete(id),
            Err(_) => self.download_failed(id, INTERRUPTED.into(), true),
        }
    }

    pub(super) fn download_complete(&mut self, id: u64) {
        if let Some(job) = self.job(id) {
            (job.state, job.bytes, job.attempts, job.note) =
                (Loaded::Completed, job.total, 0, None);
        }
        if let Some(page) = self.page::<files::Files>() {
            page.stale = true;
        }
    }

    /// Stops up to `count` downloads of a source for now. Returns how many
    /// connections that gives back in a moment.
    pub fn yield_downloads(&mut self, source: u32, count: u32) -> u32 {
        let own = self.loads.running.iter_mut().filter(|l| l.source == source);
        let mut own: Vec<&mut Load> = own.collect();
        // Those that stop already come first.
        own.sort_by_key(|l| l.then.is_none());
        let mut given = 0;
        for load in own.into_iter().take(count as usize) {
            load.then.get_or_insert(After::Queue);
            load.progress.stop.store(true, Relaxed);
            given += 1;
        }
        given
    }

    fn stop_download(&mut self, id: u64, then: After) -> bool {
        let Some(load) = self.loads.running.iter_mut().find(|l| l.id == id) else {
            return false;
        };
        load.then = Some(then);
        load.progress.stop.store(true, Relaxed);
        true
    }

    fn pause_download(&mut self, id: u64) {
        if !self.stop_download(id, After::Pause)
            && let Some(job) = self.job(id)
        {
            job.state = Loaded::Paused;
        }
        self.store.touch();
    }

    fn resume_download(&mut self, id: u64) {
        if let Some(job) = self.job(id) {
            (job.state, job.attempts, job.retry_at, job.note) = (Loaded::Queued, 0, 0, None);
        }
        self.store.touch();
        self.pump();
    }

    fn cancel_download(&mut self, id: u64) {
        if !self.stop_download(id, After::Remove) {
            self.remove_download(id, false);
        }
    }

    /// Takes a download from the list, with its file if it is not whole, or
    /// if the person wants that.
    pub(super) fn remove_download(&mut self, id: u64, whole: bool) {
        let Some(at) = self.store.state.downloads.iter().position(|d| d.id == id) else {
            return;
        };
        let job = &mut self.store.state.downloads[at];
        // Only the conversion is given up, not the file it began with.
        if !whole && !job.throwaway && job.original.is_some() && job.key.is_some() {
            job.file = job.original.take().unwrap_or_default();
            (job.state, job.note) = (Loaded::Completed, None);
            return self.store.touch();
        }
        let remove = |path: &str| match std::fs::remove_file(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
        let mut done = remove(&job.part());
        if let Some(original) = job.original.as_ref().filter(|_| job.throwaway) {
            done = done.and(remove(original));
        }
        if whole {
            done = done.and(remove(&job.file));
        }
        if done.is_err() {
            let text =
                "Could not update this download. Check folder access and available disk space.";
            return self.say(text);
        }
        self.store.state.downloads.remove(at);
        self.store.touch();
        if let Some(page) = self.page::<files::Files>() {
            page.stale = true;
        }
    }

    fn move_download(&mut self, id: u64, by: isize) {
        let all = &mut self.store.state.downloads;
        let queued: Vec<usize> = (0..all.len())
            .filter(|i| all[*i].state == Loaded::Queued)
            .collect();
        let Some(here) = queued.iter().position(|i| all[*i].id == id) else {
            return;
        };
        if let Some(to) = here.checked_add_signed(by).and_then(|to| queued.get(to)) {
            all.swap(queued[here], *to);
            self.store.touch();
        }
    }

    /// Stops all transfers before the program ends; they go on next time.
    pub fn finish_downloads(&mut self) {
        self.loads.over = true;
        for load in &mut self.loads.running {
            load.progress.stop.store(true, Relaxed);
        }
        let until = Instant::now() + Duration::from_secs(5);
        while !self.loads.running.is_empty() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
            for reply in jobs::replies() {
                reply(self);
            }
        }
    }
}

// --- What the person sees ---

/// Downloads that still need something.
fn open_jobs(app: &App) -> Vec<Download> {
    let open = |d: &&Download| d.state != Loaded::Completed;
    app.store
        .state
        .downloads
        .iter()
        .filter(open)
        .cloned()
        .collect()
}

impl App {
    /// The button about running downloads above the bar.
    pub fn loads_button(&mut self, ui: &mut Ui, r: Rect) {
        let mut open = self
            .store
            .state
            .downloads
            .iter()
            .filter(|d| d.state != Loaded::Completed);
        let Some(first) = open.next() else { return };
        let all = || std::iter::once(first).chain(open.clone());
        let count = all().count();
        let failed = all().any(|d| d.state == Loaded::Failed);
        let converting = all().any(|d| d.state == Loaded::Converting);
        let (bytes, total): (i64, i64) = all().fold((0, 0), |s, d| (s.0 + d.bytes, s.1 + d.total));
        let known = !converting && all().all(|d| d.total > 0);
        let part = known.then(|| (bytes as f32 / total as f32).clamp(0.0, 1.0));
        let text = match () {
            _ if failed => "Download needs attention".into(),
            _ if converting => "Preparing MP4".into(),
            _ => {
                let plural = if count == 1 { "" } else { "s" };
                let part = part.map_or(String::new(), |p| format!(" · {}%", (p * 100.0) as u32));
                format!("{count} download{plural}{part}")
            }
        };
        let width = ui.fonts.width(Style::new(14.0), &text).ceil() + 60.0;
        let place = rect(r.right() - width - 16.0, r.bottom() - 58.0, width, 44.0);
        let tap = ui.tap(ui.id("loads"), place);
        ui.fill(place, 12.0, BACK);
        if tap.over || tap.down {
            ui.fill(place, 12.0, 0x1aeeeeee);
        }
        ui.border(place, 12.0, if tap.focused { ACCENT } else { LINE }, BORDER);
        let mut inside = place.inset(14.0, 0.0);
        let icon = inside.cut_left(32.0);
        let shape = if failed {
            icons::ERROR_OUTLINE
        } else {
            icons::DOWNLOAD
        };
        ui.icon(
            rect(icon.x, icon.y, 22.0, icon.h),
            shape,
            22.0,
            if failed { URGENT } else { TEXT },
        );
        ui.label(inside, &text, Style::new(14.0), TEXT);
        if let Some(part) = part.filter(|_| !failed) {
            ui.progress(
                rect(place.x + 12.0, place.bottom() - 9.0, place.w - 24.0, 3.0),
                part,
            );
        }
        if tap.clicked {
            self.loads.shown = true;
            ui.unfocus();
            ui.again();
        }
    }

    /// The list of downloads that are not done.
    pub fn loads_sheet(&mut self, ui: &mut Ui) {
        if !self.loads.shown {
            return;
        }
        let height = ui.height * 0.75;
        let closed = ui.tall_sheet(ui.id("loads list"), 720.0, height, |ui, mut r| {
            let mut head = r.cut_top(56.0).inset(16.0, 0.0);
            if ui.icon_button(head.cut_right(40.0), icons::CLOSE, "Close") {
                self.loads.shown = false;
            }
            ui.title(rect(head.x, head.y + 14.0, head.w, 28.0), "Downloads");
            let all = open_jobs(self);
            if all.is_empty() {
                let text = "All downloads finished. Your files are in Media.";
                return ui.empty(r, icons::DOWNLOAD_DONE, text);
            }
            type Which = fn(Loaded) -> bool;
            let sections: [(&str, Which); 3] = [
                ("In progress", |s| {
                    matches!(s, Loaded::Loading | Loaded::Converting | Loaded::Paused)
                }),
                ("Queued", |s| s == Loaded::Queued),
                ("Failed", |s| s == Loaded::Failed),
            ];
            let id = ui.id("list");
            ui.scroll_free(id, r, |ui, r| {
                let mut c = Column::new(r.inset(16.0, 0.0));
                for (title, belongs) in sections {
                    let some: Vec<&Download> = all.iter().filter(|d| belongs(d.state)).collect();
                    if !some.is_empty() {
                        let place = c.take(36.0);
                        ui.title(place, title);
                    }
                    for job in some {
                        ui.scoped(job.id, |ui| self.load_card(ui, &mut c, job));
                    }
                }
                c.height() + 16.0
            });
        });
        if closed {
            self.loads.shown = false;
            ui.again();
        }
    }

    fn load_card(&mut self, ui: &mut Ui, c: &mut Column, job: &Download) {
        let (top, id) = (c.y, job.id);
        let height = ui.id("card");
        let known = ui.known_height(height, 110.0);
        ui.border(rect(c.r.x, top, c.r.w, known), 12.0, LINE, BORDER);
        let mut inside = Column {
            r: c.r.inset(14.0, 0.0),
            y: top + 12.0,
        };
        inside.text(ui, &job.title, 14.0, TEXT);
        if matches!(job.state, Loaded::Loading | Loaded::Paused) {
            inside.take(6.0);
            let bar = inside.take(6.0);
            let part = if job.total > 0 {
                job.bytes as f32 / job.total as f32
            } else {
                0.0
            };
            ui.progress(bar, part.clamp(0.0, 1.0));
            let speed = self
                .loads
                .running
                .iter()
                .find(|l| l.id == id)
                .map_or(0.0, |l| l.speed);
            let total = if job.total > 0 {
                size(job.total)
            } else {
                "checking size".into()
            };
            let mut line = format!("{} / {total} · {}/s", size(job.bytes), size(speed as i64));
            if speed > 0.0 && job.total > job.bytes {
                let left = ((job.total - job.bytes) as f64 / speed) as i64;
                line += &format!(" · {}m {}s left", left / 60, left % 60);
            }
            inside.text(ui, &line, 13.0, DIM);
        }
        if job.state == Loaded::Converting {
            inside.take(6.0);
            let bar = inside.take(6.0);
            let part = if job.total > 0 {
                job.bytes as f32 / job.total as f32
            } else {
                0.0
            };
            ui.progress(bar, part.clamp(0.0, 1.0));
            inside.text(
                ui,
                &format!("Preparing MP4 · {}%", (part * 100.0) as u32),
                13.0,
                DIM,
            );
            let text = "Keep brenTV open. The original is removed once the MP4 is ready.";
            inside.text(ui, text, 13.0, DIM);
        }
        if let Some(note) = &job.note {
            inside.text(ui, note, 13.0, DIM);
        }
        if job.state == Loaded::Queued {
            let text = "Waiting for a download slot or a provider connection";
            inside.text(ui, text, 13.0, DIM);
        }
        inside.take(6.0);
        let mut wrap = Wrap::new(inside.rest(), 36.0);
        let mut act: Option<Act> = None;
        match job.state {
            Loaded::Loading | Loaded::Converting => {
                if wrap.button(ui, Kind::Plain, Some(icons::PAUSE), "Pause") {
                    act = Some(Box::new(move |app| app.pause_download(id)));
                }
            }
            Loaded::Paused | Loaded::Failed => {
                let label = if job.state == Loaded::Failed {
                    "Retry"
                } else {
                    "Resume"
                };
                if wrap.button(ui, Kind::Plain, Some(icons::PLAY_ARROW), label) {
                    act = Some(Box::new(move |app| app.resume_download(id)));
                }
            }
            Loaded::Queued => {
                if ui.icon_button(wrap.place(36.0), icons::ARROW_UPWARD, "Move up in queue") {
                    act = Some(Box::new(move |app| app.move_download(id, -1)));
                }
                if ui.icon_button(
                    wrap.place(36.0),
                    icons::ARROW_DOWNWARD,
                    "Move down in queue",
                ) {
                    act = Some(Box::new(move |app| app.move_download(id, 1)));
                }
            }
            Loaded::Completed => {}
        }
        if wrap.button(ui, Kind::Plain, Some(icons::DELETE_OUTLINE), "Cancel") {
            let title = job.title.clone();
            // A whole file waits for its conversion.
            let whole = job.throwaway && job.original.is_some();
            act = Some(Box::new(move |app| match whole {
                true => app.confirm_delete("download", &title, move |app| app.cancel_download(id)),
                false => app.cancel_download(id),
            }));
        }
        let bottom = wrap.bottom() + 10.0;
        ui.set_height(height, bottom - top);
        c.y = bottom + 10.0;
        if let Some(act) = act {
            act(self);
            ui.again();
        }
    }

    /// Plays a file, with the others of its folder around it.
    pub fn play_file(&mut self, path: &Path, all: Arc<Vec<Item>>) {
        self.play(file_item(path), Among::Items(all));
    }
}
