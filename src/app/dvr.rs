//! Recordings: the schedule, ffmpeg or the player that save them, and who
//! gets the few connections a provider allows.

use std::path::PathBuf;
use std::sync::mpsc::{Sender, channel};

use super::play::{Plan, is_local};
use super::*;
use crate::guide::Programme;
use crate::media::{self, Folder};
use crate::state::{Key as Name, Recorded, Recording};
use crate::store::Item;
use crate::util::{local, millis, now};

/// What to do when recordings have all connections: they come with their
/// names, and what goes on once there may be room.
pub type Full = Box<dyn FnOnce(&mut App, Vec<(u64, String)>, Act) + Send>;

/// An ffmpeg that saves a stream.
struct Run {
    id: u64,
    source: u32,
    stop: Sender<()>,
    /// It was told to stop.
    told: bool,
    connected: bool,
}

#[derive(Default)]
pub struct Dvr {
    runs: Vec<Run>,
    /// Recordings that wait for their connection.
    starting: Vec<u64>,
    /// Who waits for the end of which recording.
    ends: Vec<(u64, Act)>,
    /// Recordings the player had to interrupt to load its stream again.
    interrupted: Vec<u64>,
}

const LATE: &str = "The stream ended early; the part that was recorded is saved.";
const EMPTY: &str = "The stream could not be recorded. Check that the channel plays.";
const NO_LIMIT_LEFT: &str =
    "Provider connection limit reached. Stop playback or another transfer before scheduling again.";

/// Looks for a free connection every 50 ms, this many times.
const TRIES: u32 = 240;

// --- Connections ---

impl App {
    /// Streams of a source that run now, with or without the player's.
    pub fn connections(&self, source: u32, player: bool) -> u32 {
        let saved = self
            .dvr
            .runs
            .iter()
            .filter(|r| r.connected && r.source == source)
            .count();
        let plays = player && self.plays_from(source);
        (saved + self.loads.connections(source)) as u32 + plays as u32
    }

    fn plays_from(&self, source: u32) -> bool {
        let on = self.player.on.as_ref().filter(|_| self.player.is_open());
        on.is_some_and(|on| !is_local(&on.item) && on.item.key.source == source)
    }

    /// Finds out how many streams at once the provider allows.
    pub fn with_limit(&mut self, source: u32, done: impl FnOnce(&mut App, u32) + Send + 'static) {
        let own = self.store.state.media.streams;
        match self.store.source(source).cloned() {
            Some(source) if own == 0 => work(move || media::provider_limit(&source), done),
            _ => done(self, own.clamp(1, 64)),
        }
    }

    /// Goes on once the player may have a connection: its own one, or one
    /// that downloads give up. Recordings are not touched without asking.
    pub fn room(&mut self, source: u32, full: Full, then: impl FnOnce(&mut App) + Send + 'static) {
        if source == 0 || self.connections(source, false) == 0 {
            return then(self);
        }
        let then = Box::new(then);
        self.with_limit(source, move |app, limit| {
            app.make_room(source, limit, TRIES, full, then)
        });
    }

    fn make_room(&mut self, source: u32, limit: u32, tries: u32, full: Full, then: Act) {
        let used = self.connections(source, false);
        if used < limit {
            return then(self);
        }
        if self.leaving(source, used + 1 - limit) > 0 && tries > 0 {
            return self.after("", 50, move |app| {
                app.make_room(source, limit, tries - 1, full, then)
            });
        }
        let runs = self
            .dvr
            .runs
            .iter()
            .filter(|r| r.connected && r.source == source);
        let all: Vec<u64> = runs.map(|r| r.id).collect();
        let name = |r: &Recording| (r.id, format!("{} · {}", r.channel, r.title));
        let recordings = self
            .store
            .state
            .recordings
            .iter()
            .filter(|r| all.contains(&r.id));
        let all: Vec<_> = recordings.map(name).collect();
        if all.is_empty() {
            return then(self);
        }
        let again = move |app: &mut App| {
            app.make_room(source, limit, TRIES, Box::new(App::ask_for_room), then);
        };
        full(self, all, Box::new(again));
    }

    /// Has downloads give up `count` connections. Returns how many are about
    /// to be free, also from recordings that end.
    fn leaving(&mut self, source: u32, count: u32) -> u32 {
        let ending = |r: &&Run| r.connected && r.told && r.source == source;
        let ending = self.dvr.runs.iter().filter(ending).count() as u32;
        ending + self.yield_downloads(source, count.saturating_sub(ending))
    }

    pub fn ask_for_room(&mut self, recordings: Vec<(u64, String)>, again: Act) {
        let names = recordings.iter().map(|r| format!("Stop {}", r.1));
        let options: Vec<String> = names.chain(["Cancel playback".into()]).collect();
        let dialog = Dialog::new("Provider connection limit")
            .text("Playback needs another connection. Choose a recording to stop, or cancel playback.")
            .options(options)
            .buttons(&[]);
        self.ask(dialog.then(move |app, answer| {
            if let Some((id, _)) = answer.option.and_then(|i| recordings.get(i)) {
                app.stop_recording(*id, |_| {});
                again(app);
            }
        }));
    }
}

// --- The schedule ---

impl App {
    fn recording(&mut self, id: u64) -> Option<&mut Recording> {
        self.store.state.recordings.iter_mut().find(|r| r.id == id)
    }

    /// The recording of a channel that runs.
    pub fn recording_of(&self, key: &Name) -> Option<&Recording> {
        let all = self.store.state.recordings.iter();
        all.filter(|_| !key.key.is_empty())
            .find(|r| r.is_active() && r.key == *key)
    }

    pub fn recordings_running(&self) -> usize {
        self.store
            .state
            .recordings
            .iter()
            .filter(|r| r.is_active())
            .count()
    }

    /// What was planned or running when the app ended.
    pub fn recover_recordings(&mut self) {
        let mut changed = false;
        for r in &mut self.store.state.recordings {
            if r.is_active() {
                r.state = Recorded::Failed;
                r.note =
                    Some("Interrupted when the app closed; any partial file is retained.".into());
                changed = true;
            } else if r.state == Recorded::Scheduled && r.start < now() {
                r.state = Recorded::Missed;
                r.note = Some("The app was closed at the scheduled start.".into());
                changed = true;
            }
        }
        if changed {
            self.store.touch();
        }
        self.watch_schedule();
    }

    fn settle_recording(&mut self, id: u64, state: Recorded, note: Option<&str>) {
        if let Some(r) = self.recording(id) {
            r.state = state;
            r.note = note.map(String::from);
        }
        self.store.touch();
        self.store.save();
        self.watch_schedule();
        self.show_red();
    }

    /// Starts and stops what is due, and looks again when the next is. The
    /// clock may jump, after sleep for one, so that is never long.
    fn watch_schedule(&mut self) {
        let at = now();
        let busy =
            |id: u64, dvr: &Dvr| dvr.starting.contains(&id) || dvr.runs.iter().any(|r| r.id == id);
        let mut all: Vec<_> = self
            .store
            .state
            .recordings
            .iter()
            .map(|r| (r.id, r.state, r.start, r.stop))
            .collect();
        // What ends makes room for what begins.
        all.sort_by_key(|r| r.1 != Recorded::Recording);
        let mut next = i64::MAX;
        for (id, state, start, stop) in all {
            match state {
                Recorded::Scheduled if !busy(id, &self.dvr) => {
                    if stop <= at {
                        let note = "The scheduled time passed while the app was unavailable.";
                        self.settle_recording(id, Recorded::Missed, Some(note));
                    } else if start <= at {
                        self.start_recording(id);
                    } else {
                        next = next.min(start);
                    }
                }
                Recorded::Recording if stop <= at => self.stop_recording(id, |_| {}),
                Recorded::Recording => next = next.min(stop),
                _ => {}
            }
        }
        if next < i64::MAX {
            self.after(
                "schedule",
                ((next - at) * 1000).clamp(100, 5000),
                App::watch_schedule,
            );
        }
    }

    fn start_recording(&mut self, id: u64) {
        let Some(r) = self.recording(id).cloned() else {
            return;
        };
        self.dvr.starting.push(id);
        match self
            .store
            .find(&r.key)
            .filter(|i| self.store.identity(i) == r.identity)
        {
            Some(_) => {
                self.with_limit(r.key.source, move |app, limit| app.claim(id, limit, TRIES));
            }
            None => self.not_started(
                id,
                "The source or channel changed. Schedule this recording again.",
            ),
        }
    }

    fn not_started(&mut self, id: u64, why: &str) {
        self.dvr.starting.retain(|own| *own != id);
        self.settle_recording(id, Recorded::Failed, Some(why));
    }

    /// Gets a connection for a recording: a free one, one of a download, or
    /// the player's, which can also save what it shows.
    fn claim(&mut self, id: u64, limit: u32, tries: u32) {
        let Some(r) = self
            .recording(id)
            .filter(|r| r.state == Recorded::Scheduled)
            .cloned()
        else {
            return self.dvr.starting.retain(|own| *own != id);
        };
        let source = r.key.source;
        let used = self.connections(source, true);
        let again = |app: &mut App, wait| {
            app.after("", wait, move |app| app.claim(id, limit, tries - 1));
        };
        if used < limit {
            return self.save_stream(r, None);
        }
        if self.leaving(source, used + 1 - limit) > 0 && tries > 0 {
            return again(self, 50);
        }
        if self.plays_from(source) && tries > 0 {
            let on = self.player.on.as_ref();
            if on.is_some_and(|on| on.item.key == r.key && on.loaded) {
                return self.save_stream(r, Some(()));
            }
            self.stop_player();
            self.say(format!(
                "Closed the player to record {} · {}. Your provider allows one stream at a time.",
                r.channel, r.title
            ));
            return again(self, 500);
        }
        self.not_started(id, NO_LIMIT_LEFT);
    }

    /// Starts to save the stream to a new file, through the player if asked.
    fn save_stream(&mut self, r: Recording, player: Option<()>) {
        let id = r.id;
        let folder = self.store.state.media.folder(Folder::Recordings);
        let name = media::recording_name(&r.channel, &r.title, r.start);
        let taken: Vec<String> = self
            .store
            .state
            .recordings
            .iter()
            .filter_map(|r| r.file.clone())
            .collect();
        let file = move || {
            std::fs::create_dir_all(&folder)?;
            anyhow::Ok(media::free_name(&folder, &name, &taken))
        };
        const FAILED: &str = "Could not start recording. Install ffmpeg (on Arch: pacman -S ffmpeg) and check the destination folder.";
        if player.is_some() {
            return work(file, move |app, file| match file {
                Ok(file) if app.record_here(Some(&file)) => app.recording_began(id, file, true),
                Ok(_) => app.not_started(id, "The player could not record this channel."),
                Err(_) => app.not_started(id, FAILED),
            });
        }
        let Some(item) = self.store.find(&r.key) else {
            return self.not_started(id, FAILED);
        };
        let headers = self.store.headers(&item);
        let (stop, told) = channel();
        self.dvr.runs.push(Run {
            id,
            source: r.key.source,
            stop,
            told: false,
            connected: true,
        });
        self.dvr.starting.retain(|own| *own != id);
        std::thread::spawn(move || {
            let started = file().and_then(|file| {
                Ok((
                    media::record(&item.url, &headers, r.stop - now(), &file)?,
                    file,
                ))
            });
            let Ok((mut ffmpeg, file)) = started else {
                return jobs::reply(move |app: &mut App| {
                    app.dvr.runs.retain(|r| r.id != id);
                    app.not_started(id, FAILED);
                    app.recording_over(id);
                });
            };
            let own = file.clone();
            jobs::reply(move |app: &mut App| app.recording_began(id, own, false));
            let told = media::wait(&mut ffmpeg, &told);
            jobs::reply(move |app: &mut App| app.recording_let_go(id));
            let note = if told { None } else { Some(LATE) };
            finish_file(id, file, note);
        });
    }

    fn recording_began(&mut self, id: u64, file: PathBuf, by_player: bool) {
        self.dvr.starting.retain(|own| *own != id);
        let told = self.dvr.runs.iter().any(|r| r.id == id && r.told);
        if let Some(r) = self.recording(id) {
            r.file = Some(file.to_string_lossy().into_owned());
            r.began = Some(now());
            r.by_player = by_player;
        }
        let state = if told {
            Recorded::Finishing
        } else {
            Recorded::Recording
        };
        self.settle_recording(id, state, None);
    }

    /// ffmpeg has ended; what it saved is made into a file.
    fn recording_let_go(&mut self, id: u64) {
        if let Some(run) = self.dvr.runs.iter_mut().find(|r| r.id == id) {
            run.connected = false;
        }
        self.settle_recording(id, Recorded::Finishing, None);
    }

    fn recording_saved(
        &mut self,
        id: u64,
        file: PathBuf,
        note: Option<&'static str>,
        result: Result<PathBuf, bool>,
    ) {
        self.dvr.runs.retain(|r| r.id != id);
        let early = self.recording(id).is_some_and(|r| now() < r.stop - 3);
        match result {
            Ok(made) => {
                if let Some(r) = self.recording(id) {
                    r.file = Some(made.to_string_lossy().into_owned());
                }
                self.settle_recording(id, Recorded::Completed, note.filter(|_| early));
                // Only once it is written down where the recording is now.
                jobs::run(jobs::Kind::Write, move || drop(std::fs::remove_file(file)));
            }
            Err(true) => {
                if let Some(r) = self.recording(id) {
                    r.file = None;
                }
                jobs::run(jobs::Kind::Write, move || drop(std::fs::remove_file(file)));
                self.settle_recording(id, Recorded::Failed, Some(EMPTY));
            }
            Err(false) => {
                let note = "Could not finish this recording. Any original TS file is retained and can be played from Media.";
                self.settle_recording(id, Recorded::Failed, Some(note));
            }
        }
        self.recording_over(id);
    }

    /// Tells who waited for the end of a recording.
    fn recording_over(&mut self, id: u64) {
        let all = std::mem::take(&mut self.dvr.ends);
        let (over, rest) = all.into_iter().partition(|e| e.0 == id);
        self.dvr.ends = rest;
        for (_, act) in over {
            act(self);
        }
    }

    /// Ends a recording or takes it from the schedule, then goes on.
    pub fn stop_recording(&mut self, id: u64, then: impl FnOnce(&mut App) + Send + 'static) {
        let Some(r) = self.recording(id).cloned() else {
            return then(self);
        };
        if let Some(run) = self.dvr.runs.iter_mut().find(|r| r.id == id) {
            run.told = true;
            let _ = run.stop.send(());
            self.dvr.ends.push((id, Box::new(then)));
            if r.state == Recorded::Recording {
                self.settle_recording(id, Recorded::Finishing, None);
            }
        } else if r.state == Recorded::Recording {
            self.dvr.ends.push((id, Box::new(then)));
            self.record_here(None);
            self.finish_player_file(&r, None);
        } else if r.state == Recorded::Finishing {
            self.dvr.ends.push((id, Box::new(then)));
        } else {
            if r.state == Recorded::Scheduled {
                self.settle_recording(id, Recorded::Canceled, None);
            }
            then(self);
        }
    }

    fn finish_player_file(&mut self, r: &Recording, note: Option<&'static str>) {
        self.settle_recording(r.id, Recorded::Finishing, None);
        let (id, file) = (r.id, PathBuf::from(r.file.clone().unwrap_or_default()));
        std::thread::spawn(move || {
            // mpv is done with the file a moment after it was told so.
            std::thread::sleep(Duration::from_millis(500));
            finish_file(id, file, note);
        });
    }

    /// The player is about to end its stream, maybe to load it again: what it
    /// recorded so far is one file.
    pub fn player_let_go(&mut self, reloading: bool) {
        let runs = |r: &&Recording| r.by_player && r.state == Recorded::Recording;
        let all: Vec<Recording> = self
            .store
            .state
            .recordings
            .iter()
            .filter(runs)
            .cloned()
            .collect();
        for r in all {
            self.record_here(None);
            let note = match reloading {
                true => "The stream reconnected; the recording continues in a new file.",
                false => "Recording ended when the player closed or changed channel.",
            };
            if reloading {
                self.dvr.interrupted.push(r.id);
            }
            self.finish_player_file(&r, Some(note));
        }
        if !reloading {
            self.dvr.interrupted.clear();
        }
    }

    /// The player shows its channel again, maybe by another feed.
    pub fn go_on_recording(&mut self) {
        for id in std::mem::take(&mut self.dvr.interrupted) {
            let (Some(r), Some(on)) = (self.recording(id).cloned(), &self.player.on) else {
                continue;
            };
            if on.feeds.iter().any(|f| f.0.key == r.key) && r.stop > now() + 10 {
                let r = Recording {
                    id: self.new_id(),
                    key: on.item.key.clone(),
                    identity: self.store.identity(&on.item),
                    start: now(),
                    state: Recorded::Scheduled,
                    by_player: false,
                    file: None,
                    note: None,
                    began: None,
                    ..r
                };
                self.store.state.recordings.push(r);
                self.store.touch();
                self.watch_schedule();
            }
        }
    }

    pub fn new_id(&self) -> u64 {
        let s = &self.store.state;
        let used = |id: u64| {
            s.recordings.iter().any(|r| r.id == id) || s.downloads.iter().any(|d| d.id == id)
        };
        (millis() as u64..).find(|id| !used(*id)).unwrap_or(0)
    }

    fn delete_recording(&mut self, id: u64) {
        self.stop_recording(id, move |app| {
            let Some(at) = app.store.state.recordings.iter().position(|r| r.id == id) else {
                return;
            };
            let file = app.store.state.recordings[at].file.clone();
            let removed = file.map_or(Ok(()), std::fs::remove_file);
            if removed.is_err_and(|e| e.kind() != std::io::ErrorKind::NotFound) {
                return app.say("Could not delete the recording.");
            }
            app.store.state.recordings.remove(at);
            app.store.touch();
        });
    }

    /// Ends what is being recorded before the program does, and waits for it.
    pub fn finish_recordings(&mut self) {
        self.cancel("schedule");
        let active: Vec<u64> = self
            .store
            .state
            .recordings
            .iter()
            .filter(|r| r.is_active())
            .map(|r| r.id)
            .collect();
        for id in active {
            self.stop_recording(id, |_| {});
        }
        while self.recordings_running() > 0 {
            std::thread::sleep(Duration::from_millis(20));
            for reply in jobs::replies() {
                reply(self);
            }
        }
    }
}

/// Makes a file of what was saved; `Err(true)` if that was nothing.
fn finish_file(id: u64, file: PathBuf, note: Option<&'static str>) {
    let made = media::finish(&file);
    let result = made.map_err(|_| std::fs::metadata(&file).map_or(0, |m| m.len()) == 0);
    jobs::reply(move |app: &mut App| app.recording_saved(id, file, note, result));
}

// --- What the person asks for ---

impl App {
    /// Shows a hint once, unless what it tells of was used already.
    pub fn tip(&mut self, feature: &'static str, then: impl FnOnce(&mut App) + Send + 'static) {
        let (page, title, text) = match feature {
            "recording" => (
                "recordings",
                "Record live TV",
                "Press R to record what you are watching, or pick a show in the guide to record it later. Keep brenTV open while it records.",
            ),
            _ => (
                "downloads",
                "Watch offline",
                "Use Download on a movie or episode, or Download season. Pause and resume from Downloads; completed videos play offline.",
            ),
        };
        let shown = format!("tip {feature}");
        let hints = &mut self.store.state.media.hints;
        if (!LINUX && feature == "recording")
            || hints.contains(&shown)
            || self.store.state.sources.is_empty()
        {
            return then(self);
        }
        let used = hints.iter().any(|h| h == page);
        hints.push(shown);
        self.store.touch();
        if used {
            return then(self);
        }
        self.ask(
            Dialog::new(title)
                .text(text)
                .buttons(&["Got it"])
                .then(|app, _| then(app)),
        );
    }

    /// Puts a page in the bar when it is needed for the first time. True if
    /// it wasn't there.
    pub fn first_use(&mut self, place: Place) -> bool {
        let name = if place == Place::Recordings {
            "recordings"
        } else {
            "downloads"
        };
        let state = &mut self.store.state;
        if state.media.hints.iter().any(|h| h == name) {
            return false;
        }
        state.media.hints.push(name.into());
        let hidden = !state.settings.pages().contains(&place);
        state
            .settings
            .bar
            .iter_mut()
            .filter(|p| p.0 == place)
            .for_each(|p| p.1 = true);
        self.store.touch();
        hidden
    }

    /// Records a channel now, or ends its recording.
    pub fn toggle_record(&mut self, item: Item) {
        if !LINUX || !item.is_live() || item.key.key.is_empty() {
            return;
        }
        if let Some(id) = self.recording_of(&item.key).map(|r| r.id) {
            return self.stop_recording(id, |_| {});
        }
        let times = [
            "30 minutes",
            "1 hour",
            "2 hours",
            "Until program ends",
            "Custom duration…",
        ];
        let dialog = Dialog::new("Record now").options(times).buttons(&[]);
        self.ask(dialog.then(move |app, answer| match answer.option {
            Some(i @ 0..=2) => app.record_until(item, now() + [1800, 3600, 7200][i]),
            Some(3) => app.record_programme_now(item),
            Some(_) => app.ask_duration(item),
            None => {}
        }));
    }

    fn record_until(&mut self, item: Item, stop: i64) {
        self.plan_recording(item, "Live TV".into(), now(), stop, |app, plan| {
            app.settle_plan(plan.recording, plan.limit, |_| {});
        });
    }

    /// Finds out when the programme ends that a channel shows.
    pub fn programme_end(
        &mut self,
        item: &Item,
        done: impl FnOnce(&mut App, Option<i64>) + Send + 'static,
    ) {
        let place = match self.store.find_row(&item.key) {
            Some(crate::store::Id::Row(row)) => self.guide_place(row),
            _ => None,
        };
        let look = move || {
            let programme = place.and_then(|p| guide::now_next(&p).ok()?.now);
            programme.map(|p| p.stop).filter(|t| *t > now())
        };
        work(look, done);
    }

    fn record_programme_now(&mut self, item: Item) {
        self.programme_end(&item.clone(), move |app, end| match end {
            Some(stop) => app.record_until(item, stop),
            None => app.say("No current program end time is available. Choose a duration."),
        });
    }

    fn ask_duration(&mut self, item: Item) {
        let minutes = |answer: &Answer| {
            let minutes = answer.texts[0].trim().parse::<i64>().ok();
            minutes.filter(|m| (1..=1440).contains(m))
        };
        let dialog = Dialog::new("Recording duration")
            .field("90", "Minutes (1–1440)", dialog::Look::Number)
            .buttons(&["Cancel", "Record"])
            .check(move |a| {
                minutes(a)
                    .map(|_| ())
                    .ok_or("A number from 1 to 1440".into())
            });
        self.ask(dialog.then(move |app, answer| {
            if let (Some(1), Some(minutes)) = (answer.button, minutes(&answer)) {
                app.record_until(item, now() + minutes * 60);
            }
        }));
    }

    /// Records a programme of the guide, with some time before and after.
    pub fn record_programme(&mut self, item: Item, p: &Programme) {
        let media = &self.store.state.media;
        let (before, after) = (media.before.clamp(0, 60), media.after.clamp(0, 120));
        let (start, stop) = (p.start - before * 60, p.stop + after * 60);
        self.plan_recording(item, p.title.clone(), start, stop, |app, plan| {
            app.settle_plan(plan.recording, plan.limit, |_| {});
        });
    }

    pub fn plan_recording(
        &mut self,
        item: Item,
        title: String,
        start: i64,
        stop: i64,
        done: impl FnOnce(&mut App, Plan) + Send + 'static,
    ) {
        let own = self.store.state.media.streams;
        let Some(source) = self.store.source(item.key.source).cloned() else {
            return;
        };
        let look = move || {
            let limit = if own > 0 {
                own.min(64)
            } else {
                media::provider_limit(&source)
            };
            (media::has_ffmpeg(), limit.max(1))
        };
        work(look, move |app, (there, limit)| {
            if !there {
                return app.miss_ffmpeg();
            }
            let recording = Recording {
                id: app.new_id(),
                identity: app.store.identity(&item),
                channel: item.name,
                key: item.key,
                title,
                start,
                stop,
                state: Recorded::Scheduled,
                by_player: false,
                file: None,
                note: None,
                began: None,
            };
            let conflicts = recording
                .conflicts(&app.store.state.recordings, limit)
                .len();
            done(
                app,
                Plan {
                    recording,
                    limit,
                    conflicts,
                },
            );
        });
    }

    fn miss_ffmpeg(&mut self) {
        if self.player.is_open() && !self.player.is_inside() {
            return self.notice("Install ffmpeg to record (on Arch: pacman -S ffmpeg)", 8.0);
        }
        let text = "Install ffmpeg, then try again. On Arch:\n\npacman -S ffmpeg";
        self.ask(Dialog::new("ffmpeg is required to record").text(text));
    }

    /// Clears the way for a recording with the person's help, and takes it
    /// into the schedule.
    pub fn settle_plan(
        &mut self,
        r: Recording,
        limit: u32,
        then: impl FnOnce(&mut App) + Send + 'static,
    ) {
        let twin = |o: &Recording| {
            o.is_reserved() && o.key == r.key && o.title == r.title && o.start == r.start
        };
        if self.store.state.recordings.iter().any(twin) {
            return self.say("This program is already scheduled.");
        }
        let conflicts = r.conflicts(&self.store.state.recordings, limit);
        if !conflicts.is_empty() {
            let ids: Vec<u64> = conflicts.iter().map(|c| c.id).collect();
            let names = conflicts
                .iter()
                .map(|c| format!("Cancel {} · {}", c.channel, c.title));
            let options: Vec<String> = names.chain(["Keep existing schedule".into()]).collect();
            let dialog = Dialog::new(format!("Provider limit: {limit} connection(s)"))
                .text("These recordings overlap. Cancel one to make room, or keep your existing schedule.")
                .options(options)
                .buttons(&[]);
            return self.ask(dialog.then(move |app, answer| {
                if let Some(id) = answer.option.and_then(|i| ids.get(i)) {
                    app.stop_recording(*id, move |app| app.settle_plan(r, limit, then));
                }
            }));
        }
        let source = r.key.source;
        let full = r.start <= now() && self.connections(source, true) >= limit;
        let shown = self
            .player
            .on
            .as_ref()
            .is_some_and(|on| on.item.key == r.key && on.loaded);
        let shown = shown && self.player.is_open();
        // Downloads are told to leave when the recording starts.
        let loads = self.loads.connections(source) as u32;
        if full && !shown && self.connections(source, true) - loads >= limit {
            if !self.plays_from(source) {
                return self.say(
                    "Provider connection limit reached. Stop another transfer and try again.",
                );
            }
            let dialog = Dialog::new("Provider connection limit")
                .text("Close the player to free a connection for this recording? The recording will continue in DVR.")
                .buttons(&["Cancel", "Close player and record"]);
            return self.ask(dialog.then(move |app, answer| {
                if answer.button == Some(1) {
                    app.stop_player();
                    app.settle_plan(r, limit, then);
                }
            }));
        }
        if r.stop <= now() || r.stop <= r.start {
            return self.say("This program has already ended.");
        }
        let now_on = r.start <= now();
        self.store.state.recordings.push(r);
        self.store.touch();
        self.store.save();
        self.watch_schedule();
        let text = if self.first_use(Place::Recordings) {
            "DVR added to the bottom bar — change in Settings > Appearance"
        } else if now_on && full && shown {
            "Recording what you are watching. It ends if you change channel or close the player."
        } else if now_on {
            "Recording. It continues if you close the player."
        } else {
            "Recording scheduled. Keep brenTV open."
        };
        match self.player.is_inside() {
            true => self.notice(text, 5.0),
            false => self.say(text),
        }
        then(self);
    }
}

// --- The page ---

pub struct Recordings;

fn day_and_hour(time: i64) -> String {
    let d = local(time);
    format!(
        "{}-{:02}-{:02} {}",
        d.year,
        d.month,
        d.day,
        guide::hour(time)
    )
}

fn name_of_state(state: Recorded) -> &'static str {
    match state {
        Recorded::Scheduled => "Scheduled",
        Recorded::Recording => "Recording",
        Recorded::Finishing => "Saving",
        Recorded::Completed => "Completed",
        Recorded::Missed => "Missed",
        Recorded::Failed => "Failed",
        Recorded::Canceled => "Canceled",
    }
}

const EMPTY_PAGE: &str = "Record live TV three ways:\n\nPress R or use Record in the player.\nChoose Record this program in the guide.\nOpen a channel menu and choose Record now.\n\nKeep brenTV open for schedules. Videos are saved in your DVR folder.";

impl Page for Recordings {
    fn place(&self) -> Option<Place> {
        Some(Place::Recordings)
    }

    fn pass(&mut self, app: &mut App, ui: &mut Ui, mut r: Rect) {
        app.head(ui, &mut r, "DVR");
        let all = app.store.state.recordings.clone();
        if all.is_empty() {
            return ui.empty(r, icons::FIBER_MANUAL_RECORD, EMPTY_PAGE);
        }
        type Which = fn(Recorded) -> bool;
        let sections: [(&str, Which); 4] = [
            ("Recording now", |s| {
                matches!(s, Recorded::Recording | Recorded::Finishing)
            }),
            ("Scheduled", |s| s == Recorded::Scheduled),
            ("Completed", |s| s == Recorded::Completed),
            ("Missed or failed", |s| {
                matches!(s, Recorded::Missed | Recorded::Failed | Recorded::Canceled)
            }),
        ];
        let id = ui.id("dvr");
        ui.scroll_free(id, r, |ui, r| {
            let mut c = Column::new(middle(r.inset(16.0, 0.0), 900.0));
            for (title, belongs) in sections {
                let some: Vec<&Recording> = all.iter().filter(|r| belongs(r.state)).collect();
                if some.is_empty() {
                    continue;
                }
                c.take(12.0);
                let place = c.take(36.0);
                ui.title(place, title);
                for r in some {
                    ui.scoped(r.id, |ui| card(app, ui, &mut c, r));
                }
            }
            c.height() + 16.0
        });
    }
}

fn card(app: &mut App, ui: &mut Ui, c: &mut Column, r: &Recording) {
    let top = c.y;
    let height = ui.id("card");
    let known = ui.known_height(height, 110.0);
    ui.border(rect(c.r.x, top, c.r.w, known), 12.0, LINE, BORDER);
    let mut inside = Column {
        r: c.r.inset(14.0, 0.0),
        y: top + 12.0,
    };
    inside.text(ui, &format!("{} · {}", r.channel, r.title), 14.0, TEXT);
    let line = format!(
        "{} – {} · {}",
        day_and_hour(r.start),
        guide::hour(r.stop),
        name_of_state(r.state)
    );
    inside.text(ui, &line, 13.0, DIM);
    if let Some(note) = &r.note {
        inside.text(ui, note, 13.0, DIM);
    }
    inside.take(6.0);
    let mut wrap = Wrap::new(inside.rest(), 36.0);
    let id = r.id;
    if r.is_reserved() {
        let label = if r.is_active() { "Stop" } else { "Cancel" };
        if wrap.button(ui, Kind::Plain, Some(icons::STOP), label) {
            app.stop_recording(id, |_| {});
            ui.again();
        }
    }
    if let Some(file) = r.file.as_ref().filter(|_| !r.is_reserved())
        && wrap.button(ui, Kind::Plain, Some(icons::PLAY_ARROW), "Play")
    {
        if Path::new(file).exists() {
            let item = Item {
                name: r.title.clone(),
                ..play::file_item(Path::new(file))
            };
            app.play(item.clone(), play::Among::Items(Arc::new(vec![item])));
        } else {
            app.say("This file has moved or been deleted.");
        }
    }
    if wrap.button(ui, Kind::Plain, Some(icons::FOLDER_OPEN), "Open folder") {
        let own = r.file.as_ref().and_then(|f| Path::new(f).parent());
        let folder = app.store.state.media.folder(Folder::Recordings);
        let folder = own.map_or(folder, |f| f.to_string_lossy().into_owned());
        app.show_folder(folder);
    }
    if wrap.button(ui, Kind::Plain, Some(icons::DELETE_OUTLINE), "Delete") {
        app.confirm_delete("recording", &r.title, move |app| app.delete_recording(id));
    }
    let bottom = wrap.bottom() + 10.0;
    ui.set_height(height, bottom - top);
    c.y = bottom + 10.0;
}

impl App {
    pub fn confirm_delete(
        &mut self,
        kind: &str,
        name: &str,
        act: impl FnOnce(&mut App) + Send + 'static,
    ) {
        let dialog = Dialog::new(format!("Delete this {kind}?"))
            .text(format!("{name} is gone for good then."))
            .buttons(&["Cancel", "Delete"]);
        self.ask(dialog.then(|app, answer| {
            if answer.button == Some(1) {
                act(app);
            }
        }));
    }
}
