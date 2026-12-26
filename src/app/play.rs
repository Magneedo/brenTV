//! What plays: mpv in a window of its own, or inside ours. Both are told the
//! same things in the same way; only [`super::screen`] knows what the one
//! inside looks like. An iPhone has a player of its own: `phone.rs`.
#![cfg_attr(target_os = "ios", allow(dead_code))]

use std::collections::HashMap;
use std::path::Path;
use std::process::Child;
use std::sync::Arc;

use serde_json::{Value, json};

use super::*;
use crate::kind::MOVIE;
use crate::mpv::{self, Heard, Link};
use crate::state::{Key as Name, Settings, Sort};
use crate::store::{Id as Entry, Item, Query, View};
use crate::util::{millis, now};
use crate::{hls, media};

/// The list something was chosen from, for the next and the one before.
#[derive(Clone)]
pub enum Among {
    Rows {
        query: Query,
        group: Option<Name>,
        all: Arc<Vec<Entry>>,
        generation: u32,
    },
    Items(Arc<Vec<Item>>),
}

/// The same entry of the library, or the same file.
pub fn same(a: &Item, b: &Item) -> bool {
    a.key == b.key && (!a.key.key.is_empty() || a.url == b.url)
}

pub const NO_ADDRESS: &str = "The list has no address for this that can be played.";

/// Whether it plays without a connection.
pub fn is_local(item: &Item) -> bool {
    !item.url.contains("://")
}

/// A file of the person's own.
pub fn file_item(path: &Path) -> Item {
    let name = path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    Item {
        name,
        kind: MOVIE,
        url: path.to_string_lossy().into_owned(),
        ..Default::default()
    }
}

impl Among {
    pub fn rows(store: &Store, query: Query, all: Arc<Vec<Entry>>) -> Among {
        let group = query.group.filter(|g| (*g as usize) < store.groups.len());
        let group = group.map(|g| store.group_key(g));
        Among::Rows {
            query,
            group,
            all,
            generation: store.generation,
        }
    }

    fn listed(store: &Store, view: View) -> Among {
        let query = Query {
            view,
            kinds: [true, false, false],
            group: None,
            text: String::new(),
            words: false,
            sort: Sort::Provider,
            hidden: false,
        };
        let all = Arc::new(store.list(&query));
        Among::rows(store, query, all)
    }

    /// Rows have other numbers after a refresh.
    pub fn renew(&mut self, store: &Store) {
        if let Among::Rows {
            query,
            group,
            all,
            generation,
        } = self
            && *generation != store.generation
        {
            query.group = group
                .as_ref()
                .map(|g| store.find_group(g).unwrap_or(u32::MAX));
            *all = Arc::new(store.list(query));
            *generation = store.generation;
        }
    }

    pub fn len(&self) -> usize {
        match self {
            Among::Rows { all, .. } => all.len(),
            Among::Items(all) => all.len(),
        }
    }

    pub fn name<'a>(&'a self, store: &'a Store, i: usize) -> &'a str {
        match self {
            Among::Rows { all, .. } => store.name(all[i]),
            Among::Items(all) => &all[i].name,
        }
    }

    /// Nothing for what cannot be played.
    pub fn item(&self, store: &Store, i: usize) -> Option<Item> {
        match self {
            Among::Rows { all, .. } => store.item(*all.get(i)?).filter(|i| !i.url.is_empty()),
            Among::Items(all) => all.get(i).cloned(),
        }
    }

    pub fn find(&self, store: &Store, item: &Item) -> Option<usize> {
        match self {
            Among::Rows { all, .. } => {
                let row = store.find_row(&item.key).filter(|_| item.episode.is_none());
                all.iter().position(|e| match e {
                    Entry::Marked(_) => store.item(*e).is_some_and(|i| i.key == item.key),
                    e => Some(*e) == row,
                })
            }
            Among::Items(all) => all.iter().position(|i| same(i, item)),
        }
    }

    fn step(&self, store: &Store, from: &Item, by: isize) -> Option<Item> {
        let (count, here) = (self.len() as isize, self.find(store, from)? as isize);
        let next = (1..count).map(|n| (here + n * by).rem_euclid(count) as usize);
        next.filter_map(|i| self.item(store, i)).next()
    }
}

struct Mpv {
    link: Link,
    /// mpv as a program of its own.
    own: Option<Child>,
    /// What the one inside is started with, until the window does it.
    inside: Option<(Vec<(String, String)>, OwnedFd)>,
    /// When this has to be different, mpv is started again.
    started: Vec<String>,
}

pub struct Playing {
    /// The feed that plays.
    pub item: Item,
    /// What was chosen in the list.
    pub listed: Item,
    pub among: Among,
    /// The other channels that show the same, after the channel itself.
    pub feeds: Vec<(Item, String)>,
    pub feed: usize,
    failed: Vec<usize>,
    /// Changes with every load.
    pub request: u64,
    entry: Option<i64>,
    pub loaded: bool,
    /// Nothing is tried any more, or a video is at its end.
    pub over: bool,
    retries: u32,
    /// Seconds it played since it was loaded.
    forward: f64,
    pub time: Option<f64>,
    length: Option<f64>,
    pub saved: f64,
    pub title: String,
}

impl Playing {
    pub fn new(item: Item, listed: Item, among: Among, feeds: Vec<(Item, String)>) -> Playing {
        Playing {
            item,
            listed,
            among,
            feeds,
            feed: 0,
            failed: vec![],
            request: 0,
            entry: None,
            loaded: false,
            over: false,
            retries: 0,
            forward: 0.0,
            time: None,
            length: None,
            saved: 0.0,
            title: String::new(),
        }
    }
}

/// A channel that waits until the person made room for it.
struct Waiting {
    listed: Item,
    among: Among,
    recording: u64,
    until: i64,
}

#[derive(Default)]
pub struct Player {
    mpv: Option<Mpv>,
    /// Tells the news of this mpv from those of earlier ones.
    pub run: u32,
    pub on: Option<Playing>,
    /// What played last, and what before that, also after mpv was closed.
    last: Option<(Item, Among)>,
    pub before: Option<(Item, Among)>,
    pub digits: String,
    waiting: Option<Waiting>,
    /// A recording that would close the player, until the person says it
    /// again.
    sure: Option<(Name, i64)>,
    /// mpv reads more of a stream, for the recorder.
    probed: bool,
    /// The player inside: what it says of itself, and what we say.
    pub seen: HashMap<String, Value>,
    /// The sound and the subtitles that are chosen: "auto", "no" or a number.
    pub tracks: Vec<String>,
    pub facts: Vec<String>,
    pub notice: String,
    pub shows: bool,
    pub full: bool,
    /// The page of the player inside is open.
    pub screen: bool,
    /// The controls are on screen.
    pub bars: bool,
}

impl Player {
    pub fn is_inside(&self) -> bool {
        self.mpv.as_ref().is_some_and(|m| m.own.is_none())
    }

    /// Paused, or at the end.
    pub fn is_paused(&self) -> bool {
        self.flag("pause") || self.on.as_ref().is_some_and(|on| on.over)
    }

    pub fn is_open(&self) -> bool {
        match LINUX {
            true => self.mpv.is_some(),
            false => self.on.is_some(),
        }
    }

    pub fn number(&self, name: &str) -> Option<f64> {
        self.seen.get(name)?.as_f64()
    }

    pub fn flag(&self, name: &str) -> bool {
        self.seen.get(name).and_then(Value::as_bool) == Some(true)
    }

    pub fn send(&mut self, command: Value) -> u64 {
        self.mpv.as_mut().map_or(0, |m| m.link.send(command))
    }

    pub fn set(&mut self, property: &str, value: impl Into<Value>) {
        self.send(json!(["set_property", property, value.into()]));
    }

    pub fn ask(&mut self, name: &str, properties: &[&str]) {
        if let Some(mpv) = &mut self.mpv {
            mpv.link.ask(name, properties);
        }
    }
}

const RETRIES: u32 = 3;
const INFO: [&str; 7] = [
    "video-params/w",
    "video-params/h",
    "estimated-vf-fps",
    "container-fps",
    "video-bitrate",
    "video-format",
    "hwdec-current",
];
/// What the player inside tells whenever it changes.
const WATCHED: [&str; 9] = [
    "pause",
    "duration",
    "paused-for-cache",
    "volume",
    "track-list",
    "dwidth",
    "dheight",
    "cache-secs",
    "demuxer-max-bytes",
];

impl App {
    /// Plays what the person chose in a list.
    #[cfg(not(target_os = "ios"))]
    pub fn play(&mut self, item: Item, among: Among) {
        let inside = self.store.state.settings.embedded;
        if item.is_live() {
            self.tip("recording", move |app| {
                app.choose(item, among, inside, false)
            });
        } else {
            self.choose(item, among, inside, false);
        }
    }

    /// `keys`: chosen with the player's keys, so its window has the person's
    /// attention.
    fn choose(&mut self, listed: Item, mut among: Among, inside: bool, keys: bool) {
        self.player.waiting = None;
        among.renew(&self.store);
        if keys
            && let Some(on) = &mut self.player.on
            && same(&on.listed, &listed)
            && !on.over
        {
            on.among = among;
            return self.notice(listed.name, 3.0);
        }
        let now = self
            .offline(&listed)
            .unwrap_or_else(|| self.preferred(&listed));
        if now.url.is_empty() {
            return self.notice(NO_ADDRESS, 5.0);
        }
        let source = if is_local(&now) { 0 } else { now.key.source };
        let full: Full = match keys && !inside {
            true => {
                let (listed, among) = (listed.clone(), among.clone());
                Box::new(move |app, recordings, _| {
                    let until = self::now() + 8;
                    let recording = recordings[0].0;
                    app.player.waiting = Some(Waiting {
                        listed,
                        among,
                        recording,
                        until,
                    });
                    app.notice(
                        "Provider connection limit. Press R within 8 seconds to stop a recording and switch; otherwise playback stays here.",
                        8.0,
                    );
                })
            }
            false => Box::new(App::ask_for_room),
        };
        self.room(source, full, move |app| {
            app.begin(now, listed, among, inside, keys)
        });
    }

    pub(super) fn preferred(&self, item: &Item) -> Item {
        let preferred = self.store.feeds(item).1;
        preferred
            .and_then(|id| self.store.item(id))
            .unwrap_or_else(|| item.clone())
    }

    fn begin(&mut self, item: Item, listed: Item, among: Among, inside: bool, keys: bool) {
        self.keep_position();
        let on = self.player.on.as_ref();
        self.player_let_go(on.is_some_and(|on| same(&on.listed, &listed)));
        let s = self.store.state.settings.clone();
        let live = item.is_live();
        let started = mpv::arguments(&s, live).map(|mut all| {
            all.extend([s.mpv.clone(), s.number_keys.to_string(), inside.to_string()]);
            all
        });
        let Ok(started) = started else {
            return self.mpv_failed(listed, among);
        };
        let fits = |m: &Mpv| m.started == started && (inside || s.reuse_window);
        if !self.player.mpv.as_ref().is_some_and(fits) {
            self.close_mpv();
            if self.start_mpv(&s, live, inside, started).is_err() {
                self.close_mpv();
                return self.mpv_failed(listed, among);
            }
        }
        let last = self.player.on.take().map(|on| (on.listed, on.among));
        let last = last.or(self.player.last.take());
        if let Some(last) = last.filter(|l| !same(&l.0, &listed)) {
            self.player.before = Some(last);
        }
        if !listed.key.key.is_empty() {
            self.store.watched(&listed);
        }
        let mut feeds = vec![(item.clone(), "Auto".to_string())];
        for item in self
            .store
            .feeds(&item)
            .0
            .iter()
            .filter_map(|id| Some((*id, self.store.item(*id)?)))
        {
            let quality = ["", "SD · ", "HD · ", "FHD · ", "UHD · "]
                [self.store.quality(item.0).min(4) as usize];
            feeds.push((item.1.clone(), format!("{quality}{}", item.1.name)));
        }
        let name = listed.name.clone();
        self.player.on = Some(Playing::new(item, listed, among, feeds));
        self.player.digits.clear();
        self.player.sure = None;
        if inside && !self.player.screen {
            self.player.screen = true;
            self.open(screen::Screen::default());
        }
        self.load(false);
        if keys {
            self.notice(name, 3.0);
        }
    }

    fn start_mpv(
        &mut self,
        s: &Settings,
        live: bool,
        inside: bool,
        started: Vec<String>,
    ) -> anyhow::Result<()> {
        self.player.run += 1;
        let run = self.player.run;
        let hear = move |heard| jobs::reply(move |app: &mut App| app.heard(run, heard));
        let (mut link, theirs) = Link::new(hear)?;
        let (mut own, mut waits) = (None, None);
        if inside {
            link.watch(&WATCHED);
            let mut options = mpv::options(s, live);
            // Subtitles in another language are better than none.
            options.insert(0, ("subs-fallback".into(), "yes".into()));
            waits = Some((options, theirs));
        } else {
            own = Some(mpv::start(s, live, &mut link, theirs)?);
        }
        self.player.mpv = Some(Mpv {
            link,
            own,
            inside: waits,
            started,
        });
        Ok(())
    }

    fn close_mpv(&mut self) {
        if let Some(mut mpv) = self.player.mpv.take() {
            mpv.link.send(json!(["quit"]));
            mpv.link.close();
            if let Some(child) = mpv.own {
                mpv::stop(child);
            }
        }
        for timer in [
            "loading", "retry", "time", "facts", "red", "digits", "master",
        ] {
            self.cancel(timer);
        }
        let Player {
            run,
            seen,
            tracks,
            facts,
            shows,
            probed,
            digits,
            full,
            notice,
            ..
        } = &mut self.player;
        *run += 1;
        (*seen, *tracks, *facts) = Default::default();
        (*shows, *probed, *full) = (false, false, false);
        digits.clear();
        notice.clear();
    }

    /// Ends what plays, and closes the player.
    #[cfg(not(target_os = "ios"))]
    pub fn stop_player(&mut self) {
        self.keep_position();
        self.player_let_go(false);
        self.close_mpv();
        self.player.waiting = None;
        if let Some(on) = self.player.on.take() {
            self.player.last = Some((on.listed, on.among));
        }
    }

    /// This program ends; mpv in its own window goes on.
    pub fn keep_playing(&mut self) {
        self.keep_position();
        self.player_let_go(false);
        if self.player.is_inside() {
            return self.close_mpv();
        }
        if self.player.on.as_ref().is_some_and(|on| is_local(&on.item)) {
            // From here on only mpv knows where it was left.
            let option = "file-local-options/save-position-on-quit";
            self.player.set(option, true);
        }
    }

    fn mpv_failed(&mut self, listed: Item, among: Among) {
        self.stop_player();
        let dialog = Dialog::new("mpv could not play this stream")
            .text("Check the mpv executable and settings, or use the embedded player.")
            .buttons(&["Cancel", "Use embedded player"]);
        self.ask(dialog.then(|app, answer| {
            if answer.button == Some(1) {
                app.choose(listed, among, true, false);
            }
        }));
    }

    /// Has mpv open the feed. `arming`: again, for the recorder.
    fn load(&mut self, arming: bool) {
        if !arming {
            // Loading would write over the file mpv records into.
            self.player_let_go(true);
        }
        let Some(on) = &self.player.on else { return };
        let item = on.item.clone();
        let live = item.is_live();
        let position = if live { None } else { self.left_at(&item) };
        let [referrer, agent, origin] = match is_local(&item) {
            true => Default::default(),
            false => self.store.headers(&item),
        };
        let title = self.playing_title(&item);
        let player = &mut self.player;
        if player.is_inside() {
            // Its last picture stays when a video is over.
            player.set("keep-open", !live);
        } else {
            for option in mpv::record_button(live) {
                player.send(json!(["change-list", "script-opts", "append", option]));
            }
        }
        player.set("user-agent", agent);
        player.set("referrer", referrer);
        let origin = (!origin.is_empty()).then(|| format!("Origin: {origin}"));
        player.set("http-header-fields", origin.into_iter().collect::<Vec<_>>());
        player.set("force-media-title", title.clone());
        player.set("start", position.unwrap_or(0).to_string());
        let request = player.send(json!(["loadfile", item.url, "replace"]));
        // Not before that: at the end of a video, mpv pauses again at once.
        player.set("pause", false);
        player.facts.clear();
        if let Some(on) = &mut player.on {
            on.request = request;
            on.title = title;
            on.saved = position.unwrap_or(0) as f64;
            (on.entry, on.time, on.length, on.forward) = (None, None, None, 0.0);
            (on.loaded, on.over) = (false, false);
        }
        self.cancel("time");
        self.cancel("retry");
        self.after("loading", 30_000, |app| app.broke());
    }

    /// Something came from the mpv numbered `run`.
    fn heard(&mut self, run: u32, heard: Heard) {
        if run != self.player.run || self.player.mpv.is_none() {
            return;
        }
        let on = &mut self.player.on;
        match heard {
            Heard::Gone => self.mpv_gone(),
            Heard::Key(key) => self.player_key(key.trim_start_matches("brentv-")),
            Heard::Answer(name, all) => self.answered(&name, all),
            Heard::Property(name, value) => {
                self.player.seen.insert(name, value);
            }
            Heard::Entry(request, entry) => {
                if let Some(on) = on.as_mut().filter(|on| on.request == request) {
                    on.entry = Some(entry);
                }
            }
            Heard::Loaded => self.player_loaded(),
            // It tells already where it goes.
            Heard::Seek => self.poll_player(),
            Heard::Ended(entry, itself) => {
                let current = |on: &&mut Playing| on.entry.is_some() && on.entry == entry;
                let Some(on) = on.as_mut().filter(current) else {
                    return;
                };
                on.entry = None;
                match itself {
                    true => self.stopped(),
                    false => self.keep_position(),
                }
            }
        }
    }

    /// The stream ended by itself: that was the end of a video, or the
    /// connection broke.
    fn stopped(&mut self) {
        let Some(on) = &self.player.on else { return };
        let near = |(time, length): (f64, f64)| length - time < (length / 100.0).max(10.0);
        let end =
            is_local(&on.item) || on.time.is_some() && on.time.zip(on.length).is_none_or(near);
        if on.loaded && !on.item.is_live() && end {
            return self.play_ended();
        }
        self.keep_position();
        self.broke();
    }

    /// A video was watched to its end: the next time it starts over.
    pub(super) fn play_ended(&mut self) {
        if let Some(on) = self.player.on.as_mut().filter(|on| !on.over) {
            on.over = true;
            let item = on.item.clone();
            self.set_left(&item, 0);
        }
    }

    pub fn play_or_pause(&mut self) {
        match self.player.on.as_ref().is_some_and(|on| on.over) {
            true => self.load(false),
            false => _ = self.player.send(json!(["cycle", "pause"])),
        }
    }

    fn mpv_gone(&mut self) {
        let loaded = self
            .player
            .on
            .as_ref()
            .is_none_or(|on| on.loaded || on.retries > 0);
        let child = self.player.mpv.as_mut().and_then(|m| m.own.take());
        self.stop_player();
        let Some(child) = child else { return };
        let Some((listed, among)) = self.player.last.clone() else {
            return;
        };
        work(
            move || mpv::wait(child),
            move |app, well| {
                if !well && !loaded && !app.player.is_open() {
                    app.mpv_failed(listed, among);
                }
            },
        );
    }

    fn player_loaded(&mut self) {
        let Some(on) = self.player.on.as_mut().filter(|on| on.entry.is_some()) else {
            return;
        };
        on.loaded = true;
        let (item, first) = (on.item.clone(), on.feed == 0);
        self.cancel("loading");
        self.poll_player();
        if self.player.is_inside() {
            // mpv keeps them for a stream with the same tracks.
            self.player.ask("tracks", &["options/aid", "options/sid"]);
        }
        self.go_on_recording();
        let settings = &self.store.state.settings;
        let wanted = settings.find_qualities && first && item.is_live() && !item.key.key.is_empty();
        if wanted && !self.player.is_inside() {
            self.after("master", 1000, move |app| app.find_master(item));
        }
    }

    /// Looks if the channel has a playlist with several qualities, where that
    /// takes nobody a connection.
    fn find_master(&mut self, item: Item) {
        let Some(source) = self.store.source(item.key.source).cloned() else {
            return;
        };
        let (used, own) = (
            self.connections(item.key.source, true),
            self.store.state.media.streams,
        );
        let headers = self.store.headers(&item);
        let url = item.url.clone();
        work(
            move || {
                let limit = if own > 0 {
                    own
                } else {
                    media::provider_limit(&source)
                };
                (limit > used)
                    .then(|| hls::master(&url, &headers))
                    .flatten()
            },
            move |app, master| {
                if let (Some(on), Some(master)) = (&mut app.player.on, master)
                    && same(&on.feeds[0].0, &item)
                {
                    on.feeds[0].0.url = master;
                }
            },
        );
    }

    /// Asks where it is, as long as somebody needs to know.
    pub fn poll_player(&mut self) {
        let there = |on: &&Playing| on.loaded && on.entry.is_some();
        let Some(on) = self.player.on.as_ref().filter(there) else {
            return;
        };
        if on.item.is_live() && on.forward >= 3.0 && !self.player.is_inside() {
            return;
        }
        self.player
            .ask("time", &["time-pos", "eof-reached", "duration"]);
        self.after("time", 1000, App::poll_player);
    }

    fn answered(&mut self, name: &str, all: Vec<String>) {
        match name {
            "time" => {
                let at = all[0].parse::<f64>().ok().filter(|t| t.is_finite());
                let Some(on) = self.player.on.as_mut().filter(|on| on.loaded) else {
                    return;
                };
                let Some(at) = at else { return };
                let past = on.time.replace(at);
                if on.item.is_live() {
                    on.forward += past.map_or(0.0, |past| (at - past).clamp(0.0, 5.0));
                    if on.forward >= 3.0 {
                        on.retries = 0;
                    }
                    return;
                }
                on.length = all[2].parse().ok();
                match all[1] == "yes" {
                    true if on.over => {}
                    true => self.stopped(),
                    false => {
                        on.over = false;
                        if (at - on.saved).abs() >= 10.0 {
                            self.keep_position();
                        }
                    }
                }
            }
            "info" => {
                let text = self.info_line(&all);
                self.notice(text, if self.player.is_inside() { 5.0 } else { 3.0 });
            }
            "facts" => self.player.facts = all,
            "tracks" => self.player.tracks = all,
            _ => {}
        }
    }

    fn info_line(&self, all: &[String]) -> String {
        let Some(on) = &self.player.on else {
            return String::new();
        };
        let mut parts = vec![match self.player.is_inside() {
            true => on.item.name.clone(),
            false => on.feeds[on.feed].1.clone(),
        }];
        if !all[0].is_empty() {
            parts.push(format!("{}×{}", all[0], all[1]));
        }
        if let Some(fps) = all[2..4].iter().find_map(|f| f.parse::<f64>().ok()) {
            parts.push(format!("{fps:.1} fps"));
        }
        if let Some(rate) = all[4].parse::<f64>().ok().filter(|r| *r > 0.0) {
            parts.push(format!("{:.1} Mb/s", rate / 1e6));
        }
        if !all[5].is_empty() {
            parts.push(all[5].clone());
        }
        match &all[6][..] {
            "" => {}
            "no" => parts.push("Software".into()),
            how => parts.push(format!("Hardware ({how})")),
        }
        match self.playing_programmes() {
            Some(all) => format!("{}\n{}", parts.join(" · "), all.1),
            None => parts.join(" · "),
        }
    }

    /// The stream ended before its time or did not come.
    fn broke(&mut self) {
        self.cancel("loading");
        self.cancel("time");
        let inside = self.player.is_inside();
        let Some(on) = &mut self.player.on else {
            return;
        };
        let live = on.item.is_live();
        if !live && !on.loaded && on.retries == 0 {
            on.over = true;
            if inside {
                return self.notice("Unable to open this stream.", 8.0);
            }
            let (listed, among) = (on.listed.clone(), on.among.clone());
            return self.mpv_failed(listed, among);
        }
        (on.loaded, on.entry) = (false, None);
        if on.retries < RETRIES {
            on.retries += 1;
            let (n, wait) = (on.retries, 1000 << (on.retries - 1));
            self.notice(format!("Reconnecting ({n}/{RETRIES})"), 3.0);
            return self.after("retry", wait, |app| {
                if let Some(on) = &mut app.player.on {
                    // Its address may be another one by now.
                    on.item = on.feeds[on.feed].0.clone();
                }
                app.load(false);
            });
        }
        if !live {
            on.over = true;
            return self.notice("Connection lost. Play the video again to go on.", 8.0);
        }
        on.failed.push(on.feed);
        let next = (0..on.feeds.len()).find(|i| !on.failed.contains(i));
        match next {
            Some(next) => {
                self.notice("Trying alternate feed", 3.0);
                self.play_feed(next, false);
            }
            None => {
                on.over = true;
                self.player_let_go(false);
                self.notice("Stream unavailable. Try another channel.", 8.0);
            }
        }
    }

    /// Changes to another channel that shows the same.
    pub fn play_feed(&mut self, feed: usize, chosen: bool) {
        let Some(on) = &self.player.on else { return };
        let Some((item, label)) = on.feeds.get(feed).cloned() else {
            return;
        };
        if chosen && feed == on.feed && !on.over {
            return self.notice(label, 3.0);
        }
        let run = self.player.run;
        let first = on.feeds[0].0.clone();
        let full: Full =
            Box::new(|app, _, _| app.notice("Provider connection limit reached.", 5.0));
        self.room(item.key.source, full, move |app| {
            let Some(on) = app
                .player
                .on
                .as_mut()
                .filter(|on| same(&on.feeds[0].0, &first))
            else {
                return;
            };
            if app.player.run != run {
                return;
            }
            (on.item, on.feed, on.retries) = (item, feed, 0);
            if chosen {
                on.failed.clear();
            }
            app.load(false);
            if chosen {
                app.notice(label, 3.0);
            }
        });
    }

    // --- Where a video was left ---

    /// Seconds.
    pub(super) fn left_at(&self, item: &Item) -> Option<i64> {
        match item.key.key.is_empty() {
            false => self.store.position(&item.key),
            true => self
                .store
                .state
                .local
                .iter()
                .find(|l| l.0 == item.url)
                .map(|l| l.1),
        }
    }

    fn set_left(&mut self, item: &Item, seconds: i64) {
        if !item.key.key.is_empty() {
            return self.store.set_position(item, seconds);
        }
        if is_local(item) {
            let all = &mut self.store.state.local;
            all.retain(|l| l.0 != item.url);
            all.push((item.url.clone(), seconds, millis()));
            let old = all.len().saturating_sub(200);
            all.drain(..old);
            self.store.touch();
        }
    }

    pub(super) fn keep_position(&mut self) {
        let video = |on: &&mut Playing| !on.item.is_live() && !on.over;
        let Some(on) = self.player.on.as_mut().filter(video) else {
            return;
        };
        let Some(time) = on.time.filter(|t| *t >= 1.0 && (t - on.saved).abs() >= 1.0) else {
            return;
        };
        on.saved = time;
        let item = on.item.clone();
        self.set_left(&item, time as i64);
    }

    // --- What the person is told ---

    /// Says something in the player's window, or in ours without one.
    pub fn notice(&mut self, text: impl Into<String>, seconds: f64) {
        let text = text.into();
        if !LINUX || !self.player.is_open() {
            return self.say(text);
        }
        let milliseconds = (seconds * 1000.0) as i64;
        if !self.player.is_inside() {
            self.player.send(json!(["show-text", text, milliseconds]));
            return;
        }
        self.player.notice = text;
        self.after("notice", milliseconds, |app| app.player.notice.clear());
    }

    fn playing_who(&self, item: &Item) -> Option<(Who, Entry)> {
        let s = &self.store.state.settings;
        let wanted = s.guide && s.guide_titles && item.is_live() && !item.key.key.is_empty();
        let Entry::Row(row) = self.store.find_row(&item.key).filter(|_| wanted)? else {
            return None;
        };
        Some((self.who(row)?, Entry::Row(row)))
    }

    /// The channel whose programmes the player shows.
    pub fn player_view(&self) -> Option<(Who, Entry)> {
        self.playing_who(&self.player.on.as_ref()?.item)
    }

    /// The programmes of the channel that plays, short and long.
    pub fn playing_programmes(&self) -> Option<(String, String)> {
        self.titles.label(self.player_view()?.0)
    }

    pub(super) fn playing_title(&self, item: &Item) -> String {
        let now = self
            .playing_who(item)
            .and_then(|who| self.titles.now(who.0));
        now.map_or_else(
            || item.name.clone(),
            |now| format!("{} · {}", item.name, now.title),
        )
    }

    /// Another programme may have begun.
    pub fn retitle(&mut self) {
        let Some(on) = self.player.on.as_ref().filter(|on| on.item.is_live()) else {
            return;
        };
        let title = self.playing_title(&on.item);
        if let Some(on) = self.player.on.as_mut().filter(|on| on.title != title) {
            on.title = title.clone();
            #[cfg(target_os = "ios")]
            crate::ios::title(&title);
            #[cfg(not(target_os = "ios"))]
            self.player.set("force-media-title", title);
        }
    }

    // --- Its keys ---

    /// Plays another entry of the list.
    pub fn play_next(&mut self, by: isize) {
        let Some(on) = &mut self.player.on else {
            return;
        };
        on.among.renew(&self.store);
        if let Some(item) = on.among.step(&self.store, &on.listed, by) {
            let among = on.among.clone();
            self.play_other(item, among);
        }
    }

    pub fn play_other(&mut self, item: Item, among: Among) {
        self.choose(item, among, self.player.is_inside(), true);
    }

    pub fn play_before(&mut self) {
        match self.player.before.clone() {
            Some((item, among)) => self.play_other(item, among),
            None => self.notice("No previous channel yet", 3.0),
        }
    }

    pub fn favorites(&self) -> Among {
        Among::listed(&self.store, View::Favorites)
    }

    fn play_number(&mut self, among: Among, number: usize, missing: &str) {
        match number
            .checked_sub(1)
            .and_then(|i| among.item(&self.store, i))
        {
            Some(item) => self.play_other(item, among),
            None => self.notice(missing, 3.0),
        }
    }

    pub fn player_key(&mut self, key: &str) {
        if self.player.on.is_none() {
            return;
        }
        if let Some(digit) = key.strip_prefix("number-") {
            return self.number_key(digit);
        }
        if key == "last" && !self.player.digits.is_empty() {
            self.player.digits.pop();
            return self.show_digits();
        }
        if !key.starts_with("record") && !self.player.digits.is_empty() {
            self.player.digits.clear();
        }
        match key {
            "next" => self.play_next(1),
            "prev" => self.play_next(-1),
            "last" => self.play_before(),
            "feed-next" => self.next_feed(1),
            "feed-prev" => self.next_feed(-1),
            "info" => self.player.ask("info", &INFO),
            "record" => self.record_key(false),
            "record-button" => self.record_key(true),
            _ => {
                let number = key.strip_prefix("favorite-").and_then(|n| n.parse().ok());
                if let Some(number) = number {
                    let missing = format!("Favorite {number} is not set");
                    self.play_number(self.favorites(), number, &missing);
                }
            }
        }
    }

    fn next_feed(&mut self, by: isize) {
        let Some(on) = &self.player.on else { return };
        match on.feeds.len() {
            0 | 1 => self.notice("No alternate feeds for this channel", 3.0),
            count => {
                let next = (on.feed as isize + by).rem_euclid(count as isize);
                self.play_feed(next as usize, true);
            }
        }
    }

    fn number_key(&mut self, digit: &str) {
        if !self.store.state.settings.number_keys {
            return;
        }
        let digits = &mut self.player.digits;
        match digit {
            "cancel" if digits.is_empty() => {
                self.player.send(json!(["quit"]));
            }
            "cancel" => {
                digits.clear();
                self.notice("", 0.0);
            }
            "go" => {
                let number = std::mem::take(digits).parse().unwrap_or(0);
                self.notice("", 0.0);
                if number > 0 {
                    let all = Among::listed(&self.store, View::All);
                    self.play_number(all, number, &format!("No channel at position {number}"));
                }
            }
            digit => {
                if digits.len() < 6 {
                    digits.push_str(digit);
                }
                self.show_digits();
            }
        }
    }

    fn show_digits(&mut self) {
        let text = match &self.player.digits[..] {
            "" => String::new(),
            digits => format!("Channel {digits} (provider order) · Enter to play"),
        };
        self.notice(text, 5.0);
        self.after("digits", 5000, |app| app.player.digits.clear());
    }

    // --- Recording what plays ---

    /// Saves the stream the player shows, or stops doing it. Whether it can.
    pub fn record_here(&mut self, file: Option<&Path>) -> bool {
        let Some(on) = &self.player.on else {
            return false;
        };
        let ready = on.loaded && !on.over;
        let fast = self.store.state.settings.low_latency && on.item.is_live();
        let player = &mut self.player;
        let Some(file) = file else {
            player.set("stream-record", "");
            if std::mem::take(&mut player.probed) {
                player.set("demuxer-lavf-probe-info", "nostreams");
                player.set("demuxer-lavf-analyzeduration", 0.1);
            }
            return true;
        };
        if !ready {
            return false;
        }
        if fast {
            // Opened for low latency, a stream lacks what the recorder has to
            // know: it is opened again.
            player.set("demuxer-lavf-probe-info", "auto");
            player.set("demuxer-lavf-analyzeduration", 0.5);
            player.probed = true;
        }
        player.set("stream-record", file.to_string_lossy());
        if fast {
            self.load(true);
        }
        true
    }

    /// The red dot in mpv's window while something is recorded.
    pub fn show_red(&mut self) {
        if !self.player.is_open() || self.player.is_inside() {
            return;
        }
        let shown = self.player.on.as_ref().map(|on| &on.item.key);
        let all = self.store.state.recordings.iter();
        let mut all = all.filter(|r| r.is_active());
        let own = all.clone().find(|r| Some(&r.key) == shown);
        let red = own.or(all.next()).map(|r| {
            let time = (now() - r.began.unwrap_or(now())).max(0);
            let count = self.recordings_running();
            let more = if count > 1 {
                format!(" ({count})")
            } else {
                String::new()
            };
            format!(
                "{{\\an9\\fs20\\c&H0000FF&}}● REC {:02}:{:02}{more}",
                time / 60,
                time % 60
            )
        });
        let format = if red.is_some() { "ass-events" } else { "none" };
        let on = red.is_some();
        self.player.send(json!({
            "name": "osd-overlay", "id": 73, "format": format, "data": red.unwrap_or_default(),
        }));
        if on {
            self.after("red", 1000, App::show_red);
        }
    }

    /// R or the button in mpv's window: mostly without a dialog, which would
    /// be in the other window.
    fn record_key(&mut self, button: bool) {
        let shortcuts = self.store.state.settings.shortcuts;
        let sure = self.player.sure.take().filter(|s| s.1 >= now());
        let waiting = self.player.waiting.take().filter(|w| w.until >= now());
        if !button && !shortcuts && waiting.is_none() && sure.is_none() {
            return;
        }
        if let Some(w) = waiting {
            let Waiting { listed, among, .. } = w;
            self.stop_recording(w.recording, |_| {});
            return self.play_other(listed, among);
        }
        let Some(on) = &self.player.on else { return };
        let item = on.item.clone();
        if !item.is_live() || item.key.key.is_empty() {
            return;
        }
        if self.player.is_inside() {
            return self.toggle_record(item);
        }
        if let Some(id) = self.recording_of(&item.key).map(|r| r.id) {
            return self.stop_recording(id, |app| app.notice("Recording saved in DVR", 3.0));
        }
        self.programme_end(&item.clone(), move |app, end| {
            app.record_shown(item, end.unwrap_or(now() + 3600), sure);
        });
    }

    fn record_shown(&mut self, item: Item, stop: i64, sure: Option<(Name, i64)>) {
        self.plan_recording(item, "Live TV".into(), now(), stop, move |app, plan| {
            let Plan { recording, limit, conflicts } = plan;
            let source = recording.key.source;
            let used = app.connections(source, true);
            let shown = app.player.on.as_ref().is_some_and(|on| on.item.key == recording.key && on.loaded);
            let here = conflicts == 0 && used >= limit && shown;
            let blocked = !here && (used >= limit || conflicts > 0);
            if blocked && sure.is_none_or(|s| s.0 != recording.key) {
                app.player.sure = Some((recording.key, now() + 8));
                return app.notice(
                    "Provider or schedule conflict. Press R or click Record again within 8 seconds to close the player and choose recording options.",
                    8.0,
                );
            }
            if blocked {
                app.stop_player();
            }
            app.settle_plan(recording, limit, move |app| {
                let more = if here { "\nIt ends if you change channel" } else { "" };
                app.notice(format!("Recording · R stops it{more}"), 5.0);
            });
        });
    }
}

/// What the window asks and tells.
impl App {
    pub fn has_video(&self) -> bool {
        self.player.is_inside()
    }

    /// Somebody looks at it without touching anything.
    pub fn is_watched(&self) -> bool {
        self.player.is_inside() && !self.player.is_paused()
    }

    /// Options and connection of a player to start in the window.
    pub fn new_video(&mut self) -> Option<(Vec<(String, String)>, OwnedFd)> {
        self.player.mpv.as_mut()?.inside.take()
    }

    /// There is a picture.
    pub fn video_shows(&mut self) {
        self.player.shows = true;
    }

    pub fn video_failed(&mut self, e: &anyhow::Error) {
        self.stop_player();
        self.trouble(format!("{e:#}"));
    }
}

/// The recording a person asked for, and what stands in its way.
pub struct Plan {
    pub recording: crate::state::Recording,
    pub limit: u32,
    pub conflicts: usize,
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::os::fd::AsRawFd;
    use std::process::Command;
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};

    use super::*;

    /// 24 seconds of silence.
    fn film() -> Vec<u8> {
        let size = 24 * 8000u32;
        let mut all = b"RIFF".to_vec();
        all.extend((36 + size).to_le_bytes());
        all.extend(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
        all.extend([8000u32.to_le_bytes(); 2].as_flattened());
        all.extend(b"\x01\0\x08\0data");
        all.extend(size.to_le_bytes());
        all.resize(44 + size as usize, 128);
        all
    }

    /// Sends the film, but only half of it as long as `breaks`.
    fn serve(breaks: Arc<AtomicBool>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}/film.wav", listener.local_addr().unwrap());
        let film = Arc::new(film());
        std::thread::spawn(move || {
            for mut socket in listener.incoming().flatten() {
                let (film, breaks) = (film.clone(), breaks.load(SeqCst));
                std::thread::spawn(move || {
                    let mut request = [0; 4096];
                    let n = socket.read(&mut request).unwrap_or(0);
                    let request = String::from_utf8_lossy(&request[..n]).to_lowercase();
                    let from = request.split_once("range: bytes=").map_or("0", |r| r.1);
                    let from: usize = from.split('-').next().unwrap().parse().unwrap();
                    let (last, size) = (film.len() - 1, film.len());
                    let head = format!(
                        "HTTP/1.1 206 X\r\nContent-Range: bytes {from}-{last}/{size}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        size - from,
                    );
                    let end = if breaks { size / 2 } else { size };
                    let _ = socket.write_all(head.as_bytes());
                    let _ = socket.write_all(&film[from.min(end)..end]);
                });
            }
        });
        address
    }

    fn until(app: &mut App, what: &str, done: impl Fn(&Playing) -> bool) {
        let end = Instant::now() + Duration::from_secs(20);
        while !app.player.on.as_ref().is_some_and(&done) {
            assert!(Instant::now() < end, "{what}");
            jobs::replies().into_iter().for_each(|reply| reply(app));
            app.tick();
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// With the real mpv, if there is one: as a window of its own, and with
    /// what the player inside is told.
    #[test]
    fn films_end_and_connections_break() {
        if Command::new("mpv").arg("--version").output().is_err() {
            return;
        }
        let _alone = jobs::ALONE.lock().unwrap_or_else(|e| e.into_inner());
        let folder = std::env::temp_dir().join(format!("brentv-films-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let mut app = App::new(&folder);
        let quiet = "--no-config --vo=null --ao=null --speed=6";
        app.store.state.settings.mpv_options = quiet.into();
        jobs::begin();
        let breaks = Arc::new(AtomicBool::new(true));
        let url = serve(breaks.clone());
        for inside in [false, true] {
            let item = Item {
                key: Name {
                    source: 1,
                    key: format!("1:{}", inside as u8),
                },
                kind: MOVIE,
                url: url.clone(),
                ..Default::default()
            };
            breaks.store(true, SeqCst);
            let among = Among::Items(Arc::new(vec![item.clone()]));
            app.choose(item.clone(), among.clone(), inside, false);
            let mut own = None;
            if let Some((options, link)) = app.new_video() {
                let fd = link.as_raw_fd();
                unsafe { libc::fcntl(fd, libc::F_SETFD, 0) };
                let options = options.iter().map(|(k, v)| format!("--{k}={v}"));
                let mut mpv = Command::new("mpv");
                mpv.args(quiet.split(' ')).args(options);
                mpv.args(["--idle=yes", &format!("--input-ipc-client=fd://{fd}")]);
                own = Some(mpv.stdout(std::process::Stdio::null()).spawn().unwrap());
            }
            until(&mut app, "it plays", |on| on.time.is_some_and(|t| t > 1.0));
            until(&mut app, "it breaks", |on| on.retries == 1);
            let left = app.store.position(&item.key).unwrap();
            assert!((5..=12).contains(&left), "left at {left}");
            breaks.store(false, SeqCst);
            until(&mut app, "it goes on", |on| on.time.is_some());
            let time = app.player.on.as_ref().unwrap().time.unwrap();
            assert!(time >= left as f64 - 1.0, "goes on at {time}");
            until(&mut app, "it ends", |on| on.over);
            assert_eq!(app.store.position(&item.key), Some(0));
            // Nothing more happens by itself.
            let version = app.store.version;
            let end = Instant::now() + Duration::from_millis(1100);
            until(&mut app, "it rests", |_| Instant::now() > end);
            assert_eq!(app.store.version, version);
            match inside {
                true => app.play_or_pause(),
                false => app.choose(item, among, false, false),
            }
            until(&mut app, "it starts over", |on| {
                on.time.is_some_and(|t| t < 9.0)
            });
            app.stop_player();
            if let Some(mut own) = own {
                own.wait().unwrap();
            }
        }
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
