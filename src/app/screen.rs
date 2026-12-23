//! The player inside the window: controls over the picture, and a menu at
//! its side.

use super::play::Among;
use super::*;
use crate::util::{clock, now};

const MENU: f32 = 360.0;
const BAR: u32 = 0xe6222222;
const ROW: f32 = 48.0;
const TABS: [&str; 4] = ["Stream", "Channels", "Tracks", "Info"];

/// What the tabs tell of the stream.
const FACTS: [&str; 13] = [
    "cache-speed",
    "demuxer-cache-duration",
    "video-params/w",
    "video-params/h",
    "video-format",
    "estimated-vf-fps",
    "container-fps",
    "video-bitrate",
    "audio-codec-name",
    "audio-params/channel-count",
    "hwdec-current",
    "frame-drop-count",
    "decoder-frame-drop-count",
];

#[derive(Default)]
pub struct Screen {
    menu: bool,
    tab: usize,
    favorites: Option<Among>,
    /// Since when the controls are there, or were wanted again.
    since: f64,
    /// The volume before it was muted.
    loud: f64,
    fill: bool,
    /// Where the seek bar is held.
    seek: Option<f32>,
    /// When the facts were asked for.
    asked: f64,
    /// What part of the window the menu takes from the picture.
    inset: f32,
    /// The channel the list of the menu was opened at.
    shown: Option<usize>,
    /// Chosen tracks.
    tracks: [String; 2],
    of: u64,
    run: u32,
    /// The menu was just opened: the keyboard goes to what is chosen there.
    arrive: bool,
}

impl Screen {
    fn close(&mut self, app: &mut App) {
        app.stop_player();
        app.player.screen = false;
        app.back();
    }

    fn toggle_menu(&mut self, ui: &mut Ui) {
        self.menu = !self.menu;
        self.shown = None;
        self.since = ui.now;
        ui.unfocus();
        self.arrive = self.menu;
        ui.again();
    }

    fn mute(&mut self, app: &mut App) {
        let volume = app.player.number("volume").unwrap_or(100.0);
        let next = match volume > 0.0 {
            true => 0.0,
            false if self.loud > 0.0 => self.loud,
            false => 100.0,
        };
        if volume > 0.0 {
            self.loud = volume;
        }
        set_volume(app, next);
    }

    fn keys(&mut self, app: &mut App, ui: &mut Ui) {
        let inside = self.menu && ui.focused().is_some();
        if !inside {
            for (key, by) in [(Key::Up, 5.0), (Key::Down, -5.0)] {
                if ui.pressed(key) {
                    louder(app, by);
                }
            }
            for (key, by) in [(Key::Left, -5), (Key::Right, 5)] {
                if ui.pressed(key) {
                    seek_by(app, by);
                }
            }
        }
        if ui.repeat {
            return;
        }
        let digits = !app.player.digits.is_empty();
        if ui.pressed(Key::Escape) {
            match () {
                _ if digits => app.player_key("number-cancel"),
                _ if self.menu => self.toggle_menu(ui),
                _ if app.player.full => app.player.full = false,
                _ => self.close(app),
            }
        }
        if (!self.menu && ui.pressed(Key::Tab)) || ui.pressed(Key::Menu) {
            self.toggle_menu(ui);
        }
        if ui.pressed(Key::Char('q')) || ui.pressed(Key::Char('Q')) {
            self.close(app);
        }
        if digits && ui.pressed(Key::Enter) {
            app.player_key("number-go");
        }
        if !inside && ui.pressed(Key::Char(' '))
            || ui.pressed(Key::Char('p'))
            || ui.pressed(Key::PlayPause)
        {
            app.player.send(serde_json::json!(["cycle", "pause"]));
        }
        for (key, pause) in [(Key::Play, false), (Key::Pause, true)] {
            if ui.pressed(key) {
                app.player.set("pause", pause);
            }
        }
        if ui.pressed(Key::Char('m')) {
            self.mute(app);
        }
        if ui.pressed(Key::Char('f')) {
            app.player.full = !app.player.full;
        }
        if ui.pressed(Key::Char('z')) {
            self.toggle_fill(app);
        }
        let shortcuts = app.store.state.settings.shortcuts;
        for (key, what) in [
            (Key::PageUp, "next"),
            (Key::Next, "next"),
            (Key::PageDown, "prev"),
            (Key::Previous, "prev"),
            (Key::Char('a'), "feed-next"),
            (Key::Char('A'), "feed-prev"),
            (Key::Char('i'), "info"),
            (Key::Char('r'), "record"),
            (Key::Backspace, "last"),
        ] {
            if ui.pressed(key) && (shortcuts || what != "record") {
                app.player_key(what);
            }
        }
        for n in 1..=9 {
            if ui.pressed(Key::F(n)) {
                app.player_key(&format!("favorite-{n}"));
            }
        }
        let numbers = app.store.state.settings.number_keys;
        for digit in '0'..='9' {
            if (numbers || matches!(digit, '9' | '0')) && ui.pressed(Key::Char(digit)) {
                match numbers {
                    true => app.player_key(&format!("number-{digit}")),
                    false => louder(app, if digit == '0' { 5.0 } else { -5.0 }),
                }
            }
        }
    }

    fn toggle_fill(&mut self, app: &mut App) {
        self.fill = !self.fill;
        app.player.set("panscan", if self.fill { 1.0 } else { 0.0 });
    }

    fn top_bar(&mut self, app: &mut App, ui: &mut Ui, mut r: Rect) {
        ui.fill(r, 0.0, BAR);
        ui.sense(ui.id("top"), r, TAP | PLAIN);
        r = r.inset(8.0, 0.0);
        if ui.icon_button(r.cut_left(40.0), icons::ARROW_BACK, "Close player (Q)") {
            self.close(app);
        }
        r.cut_left(8.0);
        let (icon, tip) = match self.menu {
            true => (icons::MENU_OPEN, "Hide menu (Tab)"),
            false => (icons::MENU, "Menu (Tab)"),
        };
        if ui.icon_button(r.cut_right(40.0), icon, tip) {
            self.toggle_menu(ui);
        }
        r.cut_right(8.0);
        let Some(on) = &app.player.on else { return };
        let (w, h) = (app.player.number("dwidth"), app.player.number("dheight"));
        if let (Some(w), Some(h)) = (w, h) {
            let text = format!("{w} × {h}");
            let width = ui.fonts.width(Style::new(14.0), &text) + 4.0;
            if width < r.w / 2.0 {
                ui.label(r.cut_right(width), &text, Style::new(14.0), DIM);
                r.cut_right(8.0);
            }
        }
        let name = on.item.name.clone();
        let bold = Style::new(16.0).bold();
        match app.playing_programmes() {
            Some((short, _)) => {
                let place = r.center(r.w, 42.0);
                ui.label(rect(place.x, place.y, place.w, 24.0), &name, bold, TEXT);
                ui.label(
                    rect(place.x, place.y + 24.0, place.w, 18.0),
                    &short,
                    Style::new(12.0),
                    DIM,
                );
            }
            None => _ = ui.label(r, &name, bold, TEXT),
        }
    }

    /// Bars under 540 points of width have two lines.
    fn bottom_bar(&mut self, app: &mut App, ui: &mut Ui, r: Rect) {
        ui.fill(r, 0.0, BAR);
        ui.sense(ui.id("bottom"), r, TAP | PLAIN);
        let Some(on) = &mut app.player.on else { return };
        let live = on.item.is_live();
        on.among.renew(&app.store);
        let several = on.among.len() > 1;
        let item = on.item.clone();
        let paused = app.player.flag("pause");
        let recordable = live && !item.key.key.is_empty();
        let began = app
            .recording_of(&item.key)
            .map(|r| r.began.unwrap_or(now()));
        let red = if began.is_some() { 62.0 } else { 0.0 };
        let width: f32 = if several { 120.0 } else { 40.0 }
            + 40.0
            + 110.0
            + 80.0
            + if recordable { 40.0 + red } else { 0.0 };
        let mut row = r.inset(8.0, 6.0);
        let mut middle = Rect::default();
        if r.h > 60.0 {
            middle = row.cut_top(row.h - 40.0);
            row = row.center(width.min(row.w), 40.0);
        }
        let button = |ui: &mut Ui, r: &mut Rect, icon, tip: &str| {
            ui.icon_button(r.cut_left(40.0), icon, tip)
        };
        if several {
            let tip = if live {
                "Previous channel (PgDn)"
            } else {
                "Previous (PgDn)"
            };
            if button(ui, &mut row, icons::SKIP_PREVIOUS, tip) {
                app.play_next(-1);
            }
        }
        let (icon, tip) = match paused {
            true => (icons::PLAY_ARROW, "Play (Space)"),
            false => (icons::PAUSE, "Pause (Space)"),
        };
        if button(ui, &mut row, icon, tip) {
            app.player.set("pause", !paused);
        }
        if several {
            let tip = if live {
                "Next channel (PgUp)"
            } else {
                "Next (PgUp)"
            };
            if button(ui, &mut row, icons::SKIP_NEXT, tip) {
                app.play_next(1);
            }
        }
        if middle.is_empty() {
            let left = if several { 120.0 } else { 40.0 };
            middle = row.cut_left(row.w - (width - left)).inset(8.0, 0.0);
        }
        if recordable {
            let (icon, tip, color) = match began {
                Some(_) => (icons::STOP_CIRCLE, "Stop recording (R)", URGENT),
                None => (icons::FIBER_MANUAL_RECORD_OUTLINED, "Record now (R)", TEXT),
            };
            if ui.icon_tap(row.cut_left(40.0), icon, tip, color).clicked {
                app.toggle_record(item);
            }
            if let Some(began) = began {
                let time = (now() - began).max(0);
                let text = format!("● {:02}:{:02}", time / 60, time % 60);
                ui.label(row.cut_left(red), &text, Style::new(14.0), URGENT);
                ui.wake_at(ui.now + 1.0);
            }
        }
        let volume = app.player.number("volume").unwrap_or(100.0);
        let icon = match volume {
            0.0 => icons::VOLUME_OFF,
            v if v < 50.0 => icons::VOLUME_DOWN,
            _ => icons::VOLUME_UP,
        };
        let tip = if volume == 0.0 {
            "Unmute (M)"
        } else {
            "Mute (M)"
        };
        if button(ui, &mut row, icon, tip) {
            self.mute(app);
        }
        let place = row.cut_left(110.0);
        let slider = ui.id("volume");
        ui.say(place, "Volume");
        if let Some(v) = ui.slider(slider, place, volume.min(100.0) as f32, (0.0, 100.0), 100) {
            set_volume(app, v as f64);
        }
        let (icon, tip) = match self.fill {
            true => (icons::FIT_SCREEN, "Fit picture (Z)"),
            false => (icons::ASPECT_RATIO, "Fill window (Z)"),
        };
        if button(ui, &mut row, icon, tip) {
            self.toggle_fill(app);
        }
        let (icon, tip) = match app.player.full {
            true => (icons::FULLSCREEN_EXIT, "Leave fullscreen (F)"),
            false => (icons::FULLSCREEN, "Fullscreen (F)"),
        };
        if button(ui, &mut row, icon, tip) {
            app.player.full = !app.player.full;
        }
        if live {
            let tag = rect(middle.x, middle.y + (middle.h - 24.0) / 2.0, 42.0, 24.0);
            ui.fill(tag, 4.0, ACCENT);
            ui.label_at(tag, "LIVE", Style::new(13.0), TEXT, Align::Center);
        } else {
            self.seek_bar(app, ui, middle);
        }
    }

    fn seek_bar(&mut self, app: &mut App, ui: &mut Ui, mut r: Rect) {
        let length = app.player.number("duration").unwrap_or(0.0).max(0.0) as f32;
        let time = app.player.on.as_ref().and_then(|on| on.time).unwrap_or(0.0) as f32;
        let at = self.seek.unwrap_or(time).clamp(0.0, length);
        let style = Style::new(13.0);
        let width = if length >= 3600.0 { 54.0 } else { 40.0 };
        ui.label(r.cut_left(width), &clock(at as i64), style, TEXT);
        ui.label_at(
            r.cut_right(width),
            &clock(length as i64),
            style,
            TEXT,
            Align::Right,
        );
        if length <= 0.0 {
            return ui.progress(r.center(r.w - 24.0, 4.0), 0.0);
        }
        let id = ui.id("seek");
        ui.say(r, "Position");
        let moved = ui.slider(id, r, at, (0.0, length), 1000);
        let held = ui.drag(id).is_some_and(|d| !d.done);
        self.seek = moved.or(self.seek);
        if let Some(to) = self.seek.filter(|_| !held && !ui.holds(id)) {
            self.seek = None;
            seek_to(app, to as f64);
        }
    }

    // --- The menu ---

    fn menu(&mut self, app: &mut App, ui: &mut Ui, mut r: Rect) {
        ui.fill(r, 0.0, BACK);
        ui.sense(ui.id("menu"), r, TAP | PLAIN);
        ui.fill(r.cut_left(BORDER), 0.0, LINE);
        let Some(on) = &app.player.on else { return };
        let (item, listed) = (on.item.clone(), on.listed.clone());
        let live = item.is_live();
        let mut head = r;
        head = rect(head.x + 16.0, head.y + 12.0, head.w - 24.0, 0.0);
        let close = rect(head.right() - 40.0, r.y + 8.0, 40.0, 40.0);
        if ui.icon_button(close, icons::CLOSE, "Hide menu (Tab)") {
            self.toggle_menu(ui);
        }
        head.w -= 48.0;
        let mut y = head.y + ui.paragraph(head, &item.name, Style::new(16.0).bold(), TEXT, 2);
        if let Some((_, all)) = app.playing_programmes() {
            let place = rect(head.x, y + 4.0, head.w, 0.0);
            y += 4.0 + ui.paragraph(place, &all, Style::new(12.0), DIM, 4);
        }
        r.cut_top((y - r.y).max(48.0) + 4.0);
        let mut row = r.cut_top(44.0).inset(8.0, 2.0);
        let tips = match live {
            true => ["Previous channel (PgDn)", "Next channel (PgUp)"],
            false => ["Previous (PgDn)", "Next (PgUp)"],
        };
        ui.scoped("buttons", |ui| {
            if ui.icon_button(row.cut_left(40.0), icons::SKIP_PREVIOUS, tips[0]) {
                app.play_next(-1);
            }
            if ui.icon_button(row.cut_left(40.0), icons::SKIP_NEXT, tips[1]) {
                app.play_next(1);
            }
            let place = row.cut_left(40.0);
            match app.player.before.is_some() {
                true if ui.icon_button(place, icons::HISTORY, "Last channel (Backspace)") => {
                    app.play_before();
                }
                true => {}
                false => ui.icon(place, icons::HISTORY, 24.0, LINE),
            }
            if live && !item.key.key.is_empty() {
                let on = app.recording_of(&item.key).is_some();
                let (icon, tip, color) = match on {
                    true => (icons::STOP_CIRCLE, "Stop recording (R)", URGENT),
                    false => (icons::FIBER_MANUAL_RECORD_OUTLINED, "Record now (R)", TEXT),
                };
                if ui.icon_tap(row.cut_right(40.0), icon, tip, color).clicked {
                    app.toggle_record(item.clone());
                }
            }
        });
        let tabs = r.cut_top(44.0);
        for (i, tab) in TABS.iter().enumerate() {
            let place = rect(
                tabs.x + i as f32 * tabs.w / 4.0,
                tabs.y,
                tabs.w / 4.0,
                tabs.h,
            );
            let tap = ui.tap(ui.id(("tab", i)), place);
            let on = self.tab == i;
            if tap.over || tap.focused {
                ui.fill(place, 0.0, if tap.focused { ACCENT } else { 0x12eeeeee });
            }
            ui.label_at(
                place,
                tab,
                Style::new(14.0),
                if on { TEXT } else { DIM },
                Align::Center,
            );
            if on {
                ui.say(place, "Selected");
                let line = rect(place.x, place.bottom() - 3.0, place.w, 3.0);
                ui.fill(line, 0.0, if tap.focused { TEXT } else { ACCENT });
            }
            if std::mem::take(&mut self.arrive) {
                ui.focus_on(ui.id(("tab", self.tab)));
            }
            if tap.clicked && !on {
                (self.tab, self.shown) = (i, None);
                ui.again();
            }
        }
        match self.tab {
            0 => self.stream(app, ui, r),
            1 => self.channels(app, ui, r, &listed),
            2 => self.track_lists(app, ui, r),
            _ => {
                self.ask(app, ui);
                ui.scroll_free(ui.id("info"), r, |ui, r| table(ui, r, &info(app)));
            }
        }
    }

    /// Asks for the facts once a second while they are shown.
    fn ask(&mut self, app: &mut App, ui: &mut Ui) {
        if ui.now - self.asked >= 0.95 {
            self.asked = ui.now;
            app.player.ask("facts", &FACTS);
        }
        ui.wake_at(self.asked + 1.0);
    }

    fn stream(&mut self, app: &mut App, ui: &mut Ui, r: Rect) {
        self.ask(app, ui);
        let facts = &app.player.facts;
        let fact = |i: usize| facts.get(i).and_then(|f| f.parse::<f64>().ok());
        let local = app
            .player
            .on
            .as_ref()
            .is_some_and(|on| play::is_local(&on.item));
        let rate = fact(0).filter(|r| *r >= 0.0 && !local);
        let unknown = || "Unavailable".to_string();
        let rows = [
            (
                "Input rate",
                rate.map_or_else(unknown, |r| format!("{:.1} Mb/s", r * 8.0 / 1e6)),
            ),
            (
                "Buffered",
                fact(1).map_or_else(unknown, |b| format!("{b:.1} s")),
            ),
        ];
        let settings = &app.store.state.settings;
        let seconds = app
            .player
            .number("cache-secs")
            .unwrap_or(settings.cache_seconds as f64);
        let bytes = app
            .player
            .number("demuxer-max-bytes")
            .map(|b| b / (1 << 20) as f64);
        let megabytes = bytes.unwrap_or(settings.cache_megabytes as f64);
        ui.scroll_free(ui.id("stream"), r, |ui, r| {
            let mut c = Column::new(r);
            c.y += table(ui, r, &rows);
            let limits: [(&str, &str, usize, &[usize]); 2] = [
                (
                    "Cache target",
                    "s",
                    seconds.round() as usize,
                    &[1, 3, 5, 10, 20, 30, 60],
                ),
                (
                    "Packet buffer limit",
                    "MiB",
                    megabytes.round() as usize,
                    &[32, 64, 128, 256, 512],
                ),
            ];
            for (i, (label, unit, now, values)) in limits.into_iter().enumerate() {
                let place = c.take(64.0).inset(16.0, 8.0);
                let id = ui.id(("choice", label));
                if ui.choice(place, label, &format!("{now} {unit}")).is_some() {
                    let mut all = values.to_vec();
                    all.push(now);
                    all.sort_unstable();
                    all.dedup();
                    let item = |v: usize| MenuItem {
                        icon: '\0',
                        label: format!("{v} {unit}"),
                        value: v,
                    };
                    ui.menu(id, place, all.into_iter().map(item).collect(), Some(now));
                }
                match ui.chosen(id) {
                    Some(v) if i == 0 => {
                        app.player.set("cache-secs", v);
                        app.player.set("demuxer-readahead-secs", v);
                    }
                    Some(v) => app.player.set("demuxer-max-bytes", v << 20),
                    None => {}
                }
            }
            let feeds: Vec<(usize, String)> = match &app.player.on {
                Some(on) if on.feeds.len() > 1 => {
                    let label = |f: (usize, &(crate::store::Item, String))| match f.0 {
                        0 => (0, f.1.0.name.clone()),
                        i => (i, f.1.1.clone()),
                    };
                    on.feeds.iter().enumerate().map(label).collect()
                }
                _ => vec![],
            };
            if !feeds.is_empty() {
                c.take(8.0);
                ui.fill(c.take(1.0), 0.0, LINE);
                let place = c.take(40.0).inset(16.0, 0.0);
                ui.label(place, "Feeds (A / Shift+A)", Style::new(14.0), DIM);
                let on = app.player.on.as_ref().map(|on| on.feed);
                for (i, label) in feeds {
                    if pick(ui, ui.id(("feed", i)), c.take(ROW), &label, on == Some(i)) {
                        app.play_feed(i, true);
                    }
                }
            }
            c.height() + 16.0
        });
    }

    fn channels(&mut self, app: &mut App, ui: &mut Ui, mut r: Rect, listed: &crate::store::Item) {
        let top = r.cut_top(56.0).inset(16.0, 8.0);
        let chosen = self.favorites.is_some() as usize;
        if let Some(i) = ui.segments(top, &[('\0', "This list"), ('\0', "Favorites")], chosen) {
            self.favorites = (i == 1).then(|| app.favorites());
            self.shown = None;
        }
        let Some(on) = &mut app.player.on else { return };
        let among = self.favorites.as_mut().unwrap_or(&mut on.among);
        among.renew(&app.store);
        let among = among.clone();
        if among.len() == 0 {
            let text = match self.favorites.is_some() {
                true => "No favorite channels yet.",
                false => "No other channels in this list.",
            };
            ui.paragraph(r.inset(16.0, 16.0), text, Style::new(14.0), DIM, 3);
            return;
        }
        let id = ui.id(("channels", self.favorites.is_some()));
        let here = *self.shown.get_or_insert_with(|| {
            let here = among.find(&app.store, listed).unwrap_or(usize::MAX);
            let first = if here == usize::MAX {
                0
            } else {
                here.saturating_sub(3)
            };
            ui.set_offset(id, first as f32 * ROW);
            here
        });
        let mut chosen = None;
        ui.scroll(id, r, among.len() as f32 * ROW, |ui, view| {
            let first = ((r.y - view.y) / ROW).max(1.0) as usize - 1;
            let last = (first + (r.h / ROW) as usize + 3).min(among.len());
            for i in first..last {
                let name = among.name(&app.store, i);
                let label = match self.favorites.is_some() && i < 9 {
                    true => format!("F{}  {name}", i + 1),
                    false => name.to_string(),
                };
                let place = rect(view.x, view.y + i as f32 * ROW, view.w, ROW);
                if pick(ui, ui.id(("channel", i)), place, &label, i == here) && i != here {
                    chosen = Some(i);
                }
            }
        });
        if let Some(item) = chosen.and_then(|i| among.item(&app.store, i)) {
            (self.shown, self.of) = (chosen, 0);
            app.play_other(item, among);
        }
    }

    fn track_lists(&mut self, app: &mut App, ui: &mut Ui, r: Rect) {
        let all = app
            .player
            .seen
            .get("track-list")
            .and_then(|t| t.as_array())
            .cloned();
        let all = all.unwrap_or_default();
        ui.scroll_free(ui.id("tracks"), r, |ui, r| {
            let mut c = Column::new(r);
            let lists = [("Audio", "audio", "aid"), ("Subtitles", "sub", "sid")];
            for (n, (title, kind, property)) in lists.into_iter().enumerate() {
                let place = c.take(44.0).inset(16.0, 0.0);
                ui.label(place, title, Style::new(14.0).bold(), TEXT);
                let mut choices = vec![
                    ("auto".to_string(), "Auto".to_string()),
                    ("no".into(), "Off".into()),
                ];
                for track in all.iter().filter(|t| t["type"] == *kind) {
                    let id = track["id"].to_string();
                    let parts: Vec<&str> = [&track["lang"], &track["title"]]
                        .iter()
                        .filter_map(|p| p.as_str())
                        .collect();
                    let label = match parts.is_empty() {
                        true => format!("Track {id}"),
                        false => format!("{} ({id})", parts.join(" · ")),
                    };
                    choices.push((id, label));
                }
                for (id, label) in choices {
                    let on = self.tracks[n] == id;
                    if pick(ui, ui.id((property, &id)), c.take(ROW), &label, on) {
                        app.player.set(property, id.clone());
                        self.tracks[n] = id;
                        ui.again();
                    }
                }
            }
            c.height() + 16.0
        });
    }
}

/// A row that can be chosen.
fn pick(ui: &mut Ui, id: Id, r: Rect, label: &str, on: bool) -> bool {
    let tap = ui.row(id, r, on);
    if tap.focused {
        ui.border(r, 0.0, if on { TEXT } else { ACCENT }, BORDER);
    }
    let mut inside = r.inset(16.0, 0.0);
    if on {
        ui.icon(inside.cut_right(24.0), icons::CHECK, 20.0, TEXT);
    }
    let layout = ui.wrap(label, Style::new(14.0), TEXT, inside.w - 8.0, 2);
    ui.say(r, label);
    ui.draw(&layout, inside.x, r.y + (r.h - layout.height) / 2.0);
    tap.clicked
}

fn table(ui: &mut Ui, r: Rect, rows: &[(&str, String)]) -> f32 {
    let style = Style::new(14.0);
    let left = rows
        .iter()
        .map(|r| ui.fonts.width(style, r.0))
        .fold(0.0, f32::max)
        + 16.0;
    let mut y = r.y + 16.0;
    for (label, value) in rows {
        ui.label(rect(r.x + 16.0, y, left, 20.0), label, style, DIM);
        let place = rect(r.x + 16.0 + left, y, r.w - 32.0 - left, 0.0);
        y += ui.paragraph(place, value, style, TEXT, 3).max(20.0) + 6.0;
    }
    y + 10.0 - r.y
}

fn info(app: &App) -> Vec<(&'static str, String)> {
    let Some(on) = &app.player.on else {
        return vec![];
    };
    let all = &app.player.facts;
    let text = |i: usize| all.get(i).map_or("", |f| f);
    let number = |i: usize| text(i).parse::<f64>().ok();
    let mut rows = vec![("Feed", on.item.name.clone())];
    let mut add = |label, value: Option<String>| rows.extend(value.map(|v| (label, v)));
    let joined = |a: String, b: &str| {
        if b.is_empty() {
            a
        } else {
            format!("{a} · {b}")
        }
    };
    let known = |i: usize| (!text(i).is_empty()).then(|| text(i).to_string());
    add(
        "Video",
        known(2).map(|w| joined(format!("{w}×{}", text(3)), text(4))),
    );
    add(
        "Frame rate",
        number(5).or(number(6)).map(|f| format!("{f:.2} fps")),
    );
    add(
        "Bitrate",
        number(7)
            .filter(|b| *b > 0.0)
            .map(|b| format!("{:.1} Mb/s", b / 1e6)),
    );
    let channels = known(9).map_or(String::new(), |c| format!("{c} ch"));
    add("Audio", known(8).map(|a| joined(a, &channels)));
    add(
        "Decoding",
        known(10).map(|h| match &h[..] {
            "no" => "Software".into(),
            how => format!("Hardware ({how})"),
        }),
    );
    let dropped = known(11).or(known(12));
    let count = |i: usize| known(i).unwrap_or("0".into());
    add(
        "Dropped frames",
        dropped.map(|_| format!("{} shown · {} decoded", count(11), count(12))),
    );
    add("Buffered", number(1).map(|b| format!("{b:.1} s")));
    rows
}

fn set_volume(app: &mut App, volume: f64) {
    let volume = volume.clamp(0.0, 100.0);
    app.player.set("volume", volume);
    app.player.seen.insert("volume".into(), volume.into());
}

fn louder(app: &mut App, by: f64) {
    let volume = app.player.number("volume").unwrap_or(100.0);
    set_volume(app, volume + by);
}

fn seek_to(app: &mut App, to: f64) {
    app.player.send(serde_json::json!(["seek", to, "absolute"]));
    if let Some(on) = &mut app.player.on {
        on.time = Some(to);
    }
}

fn seek_by(app: &mut App, by: i64) {
    let Some(on) = &mut app.player.on else { return };
    if on.item.is_live() && app.player.number("duration").unwrap_or(0.0) <= 0.0 {
        return;
    }
    if let Some(on) = &mut app.player.on {
        on.time = on.time.map(|t| (t + by as f64).max(0.0));
    }
    app.player.send(serde_json::json!(["seek", by, "relative"]));
}

impl Page for Screen {
    fn pass(&mut self, app: &mut App, ui: &mut Ui, _: Rect) {
        let Some(on) = app.player.on.as_ref().filter(|_| app.player.is_inside()) else {
            app.player.screen = false;
            return app.back();
        };
        let window = ui.window();
        let (loaded, over, of) = (on.loaded, on.over, on.request);
        if self.of != of {
            // Another stream: its own tracks, and where it is in the list.
            (self.of, self.tracks) = (of, ["auto".into(), "auto".into()]);
        }
        if self.run != app.player.run {
            // Another mpv, which doesn't know how the picture should be.
            (self.run, self.inset) = (app.player.run, 0.0);
            if self.fill {
                app.player.set("panscan", 1.0);
            }
        }
        if self.since == 0.0 {
            self.since = ui.now;
        }
        self.keys(app, ui);
        let paused = app.player.flag("pause");
        let width = if self.menu { MENU.min(window.w) } else { 0.0 };
        let inset = if window.w >= 760.0 { width } else { 0.0 };
        if inset / window.w != self.inset {
            self.inset = inset / window.w;
            app.player.set("video-margin-ratio-right", self.inset);
        }
        let video = rect(0.0, 0.0, window.w - inset, window.h);
        match app.player.shows {
            true => ui.hole(window),
            false => ui.fill(window, 0.0, 0xff000000),
        }
        // Controls stay while the pointer is on them, and vanish some time
        // after it moved last.
        let tall = if video.w < 540.0 { 92.0 } else { 52.0 };
        let (top, bottom) = (
            rect(0.0, 0.0, video.w, 56.0),
            rect(0.0, window.h - tall, video.w, tall),
        );
        let on_bars = ui.pointer.is_some_and(|p| top.has(p) || bottom.has(p));
        let since = self.since.max(ui.moved_at);
        let bars = self.menu || paused || !ui.is_top() || on_bars || ui.now - since < 3.0;
        if bars && !self.menu && !paused && !on_bars {
            ui.wake_at(since + 3.0);
        }
        app.player.bars = bars;
        ui.watch = !bars;
        let area = ui.id("video");
        let tap = ui.sense(area, video, TAP | PLAIN | WHEEL);
        ui.say(video, "Video");
        if tap.clicked {
            self.since = ui.now;
            ui.unfocus();
            if ui.clicks().1 == 2 {
                app.player.full = !app.player.full;
            }
        }
        if tap.secondary {
            self.toggle_menu(ui);
        }
        if let Some(by) = ui.wheel(area) {
            louder(app, if by.1 > 0.0 { 5.0 } else { -5.0 });
        }
        if !over && (!loaded || app.player.flag("paused-for-cache")) {
            ui.busy(video.center(48.0, 48.0));
        }
        if bars {
            self.top_bar(app, ui, top);
            self.bottom_bar(app, ui, bottom);
        }
        if !app.player.notice.is_empty() {
            let text = app.player.notice.clone();
            let layout = ui.wrap(
                &text,
                Style::new(16.0),
                TEXT,
                536.0f32.min(video.w - 56.0),
                8,
            );
            let y = if bars { 76.0 } else { 16.0 };
            let place = rect(16.0, y, layout.width + 25.0, layout.height + 16.0);
            ui.fill(place, 8.0, BAR);
            ui.say(place, &text);
            ui.draw(&layout, place.x + 12.0, place.y + 8.0);
        }
        if self.menu {
            let place = rect(window.w - width, 0.0, width, window.h);
            ui.clipped(place, |ui| self.menu(app, ui, place));
        }
    }
}
