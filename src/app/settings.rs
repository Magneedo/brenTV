//! The settings: sections that open, and the pages behind some of them.

use std::sync::Arc;

use super::setup::Filters;
use super::*;
use crate::media::Folder;
use crate::refresh;
use crate::state::{Settings, Sort, Source, Stats};
use crate::store::{Id as Entry, Query, View};
use crate::util::now;

const KINDS: [&str; 3] = ["Live", "Movies", "Series"];
const SORTS: [(Sort, &str); 3] = [
    (Sort::Up, "Alphabetical ASC"),
    (Sort::Down, "Alphabetical DESC"),
    (Sort::Provider, "Provider"),
];

/// Rows below each other.
struct Rows<'a, 'b> {
    ui: &'a mut Ui,
    c: &'b mut Column,
}

impl Rows<'_, '_> {
    /// A title and what is said about it, as tall as that needs; also gives
    /// the place at its end.
    fn row(&mut self, title: &str, more: &str, end: f32, on: Option<bool>) -> (Tap, Rect) {
        let ui = &mut *self.ui;
        let width = self.c.r.w - 32.0 - end;
        let layout = (!more.is_empty()).then(|| ui.wrap(more, Style::new(14.0), DIM, width, 8));
        let text = 24.0 + layout.as_ref().map_or(0.0, |l| l.height + 2.0);
        let place = self.c.take((text + 20.0).max(56.0));
        let tap = ui.row(ui.id(("row", title)), place.inset(BORDER, 0.0), false);
        let mut inside = place.inset(16.0, 0.0);
        let last = inside.cut_right(end);
        let mut at = inside.center(inside.w, text);
        ui.label(at.cut_top(24.0), title, Style::new(16.0), TEXT);
        if let Some(layout) = layout {
            ui.say(at, more);
            ui.draw(&layout, at.x, at.y + 2.0);
        }
        if let Some(on) = on {
            ui.track(last.center(52.0, 32.0), on, tap.focused);
        }
        (tap, last)
    }

    fn item(&mut self, title: &str, more: &str) -> bool {
        self.row(title, more, 0.0, None).0.clicked
    }

    fn switch(&mut self, title: &str, more: &str, on: &mut bool) -> bool {
        let clicked = self.row(title, more, 60.0, Some(*on)).0.clicked;
        *on ^= clicked;
        clicked
    }

    fn note(&mut self, text: &str) {
        let mut inside = Column::new(rect(
            self.c.r.x + 16.0,
            self.c.y + 10.0,
            self.c.r.w - 32.0,
            0.0,
        ));
        inside.text(self.ui, text, 14.0, DIM);
        self.c.y = inside.y + 12.0;
    }

    /// One of several values, chosen from a menu.
    fn choice(&mut self, title: &str, now: usize, all: &[&str]) -> Option<usize> {
        let place = self.c.take(68.0).inset(16.0, 8.0);
        if let Some(id) = self.ui.choice(place, title, all.get(now).unwrap_or(&"")) {
            let item = |(value, label): (usize, &&str)| MenuItem {
                icon: '\0',
                label: label.to_string(),
                value,
            };
            self.ui.menu(
                id,
                place,
                all.iter().enumerate().map(item).collect(),
                Some(now),
            );
        }
        self.ui.chosen(self.ui.id(("choice", title)))
    }
}

/// Asks for a new value until `set` takes it.
fn edit(
    app: &mut App,
    title: &'static str,
    label: &'static str,
    value: &str,
    wrong: &'static str,
    set: impl Fn(&mut App, &str) -> bool + Send + 'static,
    fits: impl Fn(&str) -> bool + Send + 'static,
) {
    let look = if label == PATH {
        dialog::Look::Address
    } else if label == NUMBER {
        dialog::Look::Number
    } else {
        dialog::Look::Text
    };
    let dialog = Dialog::new(title)
        .field(value, label, look)
        .buttons(&["Cancel", "Save"])
        .check(move |a| fits(a.texts[0].trim()).then_some(()).ok_or(wrong.into()));
    app.ask(dialog.then(move |app, answer| {
        if answer.button == Some(1) && set(app, answer.texts[0].trim()) {
            app.store.touch();
        }
    }));
}

const PATH: &str = "Absolute folder path";
const NUMBER: &str = "Number";

fn edit_number(app: &mut App, title: &'static str, value: i64, most: i64, set: fn(&mut App, i64)) {
    let wrong = "Enter a whole number in the range shown";
    let least = if title.contains("(1") { 1 } else { 0 };
    let read = move |text: &str| {
        text.parse::<i64>()
            .ok()
            .filter(|n| (least..=most).contains(n))
    };
    let apply = move |app: &mut App, text: &str| read(text).map(|n| set(app, n)).is_some();
    edit(
        app,
        title,
        NUMBER,
        &value.to_string(),
        wrong,
        apply,
        move |t| read(t).is_some(),
    );
}

fn edit_folder(app: &mut App, title: &'static str, folder: Folder) {
    let now = app.store.state.media.folder(folder);
    let set = move |app: &mut App, text: &str| {
        let media = &mut app.store.state.media;
        *match folder {
            Folder::Recordings => &mut media.recordings,
            Folder::Movies => &mut media.movies,
            Folder::Series => &mut media.series,
        } = text.into();
        true
    };
    let fits = |text: &str| text.starts_with('/') && !text.contains('\0');
    edit(
        app,
        title,
        PATH,
        &now,
        "Enter the whole path of a folder, from /",
        set,
        fits,
    );
}

type Toggle = (&'static str, &'static str, fn(&mut Settings) -> &mut bool);

const GUIDE: [Toggle; 6] = [
    (
        "Live program guide",
        "Now/next from Xtream; turn off to stop live guide requests",
        |s| &mut s.guide,
    ),
    ("Program text on tiles", "", |s| &mut s.guide_tiles),
    ("Program titles in players", "", |s| &mut s.guide_titles),
    (
        "Full program guide",
        "Loads schedules only when opened",
        |s| &mut s.full_guide,
    ),
    (
        "Catch-up playback",
        "Available for archived Xtream programs",
        |s| &mut s.catch_up,
    ),
    (
        "XMLTV for M3U sources",
        "Configure the guide URL in the source",
        |s| &mut s.xmltv,
    ),
];
const LINUX_LIVE: [Toggle; 2] = [
    ("Low latency for live channels", "", |s| &mut s.low_latency),
    (
        "Automatic quality discovery (external mpv)",
        "Find HLS playlists and alternate feeds in the background",
        |s| &mut s.find_qualities,
    ),
];
const PHONE: [Toggle; 3] = [
    ("Prefer HLS for Xtream live", "", |s| &mut s.prefer_hls),
    ("Background audio", "", |s| &mut s.background_audio),
    ("Picture-in-Picture", "", |s| &mut s.auto_pip),
];

const DECODERS: [&str; 7] = ["auto-safe", "auto", "vaapi", "nvdec", "vulkan", "no", ""];

const SECTIONS: usize = 11;

#[derive(Default)]
pub struct Sections {
    open: [bool; SECTIONS],
}

impl Sections {
    fn toggles(&self, app: &mut App, rows: &mut Rows, all: &[Toggle]) {
        for (title, more, get) in all {
            if rows.switch(title, more, get(&mut app.store.state.settings)) {
                app.store.touch();
                app.titles.clear();
                rows.ui.again();
            }
        }
    }

    fn looks(&self, app: &mut App, rows: &mut Rows) {
        if rows.item("Bottom bar", "Show, hide and reorder pages") {
            app.open(Bar::default());
        }
        let s = &app.store.state.settings;
        let start = match (&s.start_group, s.start) {
            (Some(group), Place::Categories) => format!("Category: {}", group.key),
            _ => name_of(s.first_page()).into(),
        };
        if rows.item(
            "Start page",
            &format!("{start} · star a category to start in it"),
        ) {
            ask_start(app);
        }
        let s = &app.store.state.settings;
        let sort = SORTS.iter().position(|o| o.0 == s.sort).unwrap_or(2);
        if rows.item("Default sort", SORTS[sort].1) {
            choose(app, "Default sort", &SORTS.map(|o| o.1), |s, i| {
                s.sort = SORTS[i].0
            });
        }
        let s = &app.store.state.settings;
        let keys = if LINUX {
            " · Ctrl+= / Ctrl+- / Ctrl+0"
        } else {
            ""
        };
        if rows.item("UI scale", &format!("{}%{keys}", s.scale)) {
            let all = SCALES.map(|s| format!("{s}%"));
            choose(app, "UI scale", &all.each_ref().map(|s| &s[..]), |s, i| {
                s.scale = SCALES[i]
            });
        }
        let square = app.store.state.settings.square;
        if rows.item("Corner style", if square { "Square" } else { "Rounded" }) {
            choose(app, "Corner style", &["Rounded", "Square"], |s, i| {
                s.square = i == 1
            });
        }
        if rows.switch("Always use TV mode", "", &mut app.store.state.settings.tv) {
            app.store.touch();
            app.go(Place::Settings);
        }
        if rows.item("Reset tips", "Show recording and download tips again") {
            app.store
                .state
                .media
                .hints
                .retain(|h| !h.starts_with("tip "));
            app.store.touch();
            app.say("Tips reset.");
        }
    }

    fn recordings(&self, app: &mut App, rows: &mut Rows) {
        let media = &app.store.state.media;
        let (before, after) = (media.before, media.after);
        if rows.item("Recording folder", &media.folder(Folder::Recordings)) {
            edit_folder(app, "Recording folder", Folder::Recordings);
        }
        if rows.item(
            "Padding before (0–60 minutes)",
            &format!("{before} minutes"),
        ) {
            edit_number(
                app,
                "Padding before (0–60 minutes)",
                before,
                60,
                |app, n| {
                    app.store.state.media.before = n;
                },
            );
        }
        if rows.item("Padding after (0–120 minutes)", &format!("{after} minutes")) {
            edit_number(
                app,
                "Padding after (0–120 minutes)",
                after,
                120,
                |app, n| {
                    app.store.state.media.after = n;
                },
            );
        }
        rows.note("Needs ffmpeg (on Arch: pacman -S ffmpeg).\nSchedules run while brenTV is open. Missed starts are marked Missed.");
    }

    fn downloads(&self, app: &mut App, rows: &mut Rows) {
        for (title, folder) in [
            ("Movies folder", Folder::Movies),
            ("Series folder", Folder::Series),
        ] {
            if !LINUX {
                let name = title.trim_end_matches(" folder");
                rows.item(title, &format!("On My iPhone → {NAME} → {name}"));
            } else if rows.item(title, &app.store.state.media.folder(folder)) {
                edit_folder(app, title, folder);
            }
        }
        let media = &app.store.state.media;
        let (at_once, streams) = (media.at_once as i64, media.streams);
        if rows.item(
            "Concurrent downloads",
            &format!("{at_once} · also limited by provider connections"),
        ) {
            edit_number(app, "Concurrent downloads (1–4)", at_once, 4, |app, n| {
                app.store.state.media.at_once = n as usize;
                app.pump();
            });
        }
        let text = match streams {
            0 => "Automatic · what the provider reports".into(),
            1 => "1 · playback, recordings and downloads share it".into(),
            n => format!("{n} · playback, recordings and downloads share them"),
        };
        if rows.item("Provider streams at once", &text) {
            let title = "Provider streams at once (0 = automatic, 1–8)";
            edit_number(app, title, streams.into(), 8, |app, n| {
                app.store.state.media.streams = n as u32;
                app.pump();
            });
        }
        rows.note("Set Provider streams at once to 1 if a recording, a download or playback cuts another one off: some providers allow fewer streams than they report.");
        rows.note("Folder changes apply to new downloads. Active jobs keep their destination. Recordings and playback take priority over queued downloads.");
    }

    fn playback(&self, app: &mut App, rows: &mut Rows) {
        if !LINUX {
            let media = &mut app.store.state.media;
            let more = "Channels Apple’s player cannot show are converted on this iPhone automatically. Turn this on to convert all of them.";
            if rows.switch("Convert every live channel", more, &mut media.relay_always) {
                app.store.touch();
            }
            return self.toggles(app, rows, &PHONE);
        }
        self.toggles(app, rows, &LINUX_LIVE);
        let s = &mut app.store.state.settings;
        let mut changed = false;
        rows.c.y += 8.0;
        if let Some(i) = rows.choice(
            "Player",
            s.embedded as usize,
            &["External mpv", "Embedded mpv"],
        ) {
            s.embedded = i == 1;
            changed = true;
        }
        let from_file = match s.embedded {
            true => "From mpv.conf (external only; auto-safe here)",
            false => "From mpv.conf",
        };
        let names = DECODERS.map(|d| if d.is_empty() { from_file } else { d });
        let decoder = DECODERS.iter().position(|d| *d == s.decoder).unwrap_or(0);
        if let Some(i) = rows.choice("Hardware decoding", decoder, &names) {
            s.decoder = DECODERS[i].into();
            changed = true;
        }
        if changed {
            app.store.touch();
            rows.ui.again();
        }
        let s = &app.store.state.settings;
        let any = |_: &str| true;
        let shown = |text: &str| {
            if text.is_empty() {
                "Default".to_string()
            } else {
                text.into()
            }
        };
        let (embedded, seconds, megabytes) = (s.embedded, s.cache_seconds, s.cache_megabytes);
        let (path, options) = (s.mpv.clone(), s.mpv_options.clone());
        if !embedded && rows.item("mpv path", &shown(&path)) {
            let set = |app: &mut App, text: &str| {
                app.store.state.settings.mpv = if text.is_empty() { "mpv" } else { text }.into();
                true
            };
            edit(app, "mpv path", "Program", &path, "", set, any);
        }
        const LARGE: i64 = u32::MAX as i64;
        if rows.item("Cache seconds", &seconds.to_string()) {
            edit_number(app, "Cache seconds", seconds.into(), LARGE, |app, n| {
                app.store.state.settings.cache_seconds = n as u32;
            });
        }
        if rows.item("Demuxer max MiB", &megabytes.to_string()) {
            edit_number(app, "Demuxer max MiB", megabytes.into(), LARGE, |app, n| {
                app.store.state.settings.cache_megabytes = n as u32;
            });
        }
        if !embedded {
            let reuse = &mut app.store.state.settings.reuse_window;
            if rows.switch("Reuse one mpv window (fast switching)", "", reuse) {
                app.store.touch();
            }
        }
        if rows.item("Extra mpv arguments", &shown(&options)) {
            let set = |app: &mut App, text: &str| {
                app.store.state.settings.mpv_options = text.into();
                true
            };
            let fits = |text: &str| crate::mpv::split(text).is_ok();
            edit(
                app,
                "Extra mpv arguments",
                "Arguments",
                &options,
                "A quote is not closed",
                set,
                fits,
            );
        }
    }

    fn search(&self, app: &mut App, rows: &mut Rows) {
        let s = &mut app.store.state.settings;
        if LINUX {
            let more = "1–7 changes pages; Home/End moves to the ends of a list";
            let mut changed = rows.switch("Keyboard shortcuts", more, &mut s.shortcuts);
            let list = rows.item("Keyboard shortcut list", "Also ? outside text fields");
            let more = "Digits then Enter, in provider order; applies next launch";
            changed |= rows.switch("MPV channel number entry", more, &mut s.number_keys);
            if changed {
                app.store.touch();
            }
            if list {
                app.ask(dialog::shortcuts());
            }
        }
        const DELAYS: [u32; 4] = [0, 100, 300, 500];
        let name = |ms: u32| {
            if ms == 0 {
                "Immediate".into()
            } else {
                format!("{ms} ms")
            }
        };
        if rows.item(
            "Search update delay",
            &name(app.store.state.settings.search_delay),
        ) {
            let names = DELAYS.map(name);
            choose(
                app,
                "Search update delay",
                &names.each_ref().map(|s| &s[..]),
                |s, i| {
                    s.search_delay = DELAYS[i];
                },
            );
        }
    }

    fn visibility(&self, app: &mut App, rows: &mut Rows) {
        rows.note("These switches change visibility. Choose imported media in each source.");
        for (i, title) in ["Show livestreams", "Show movies", "Show series"]
            .iter()
            .enumerate()
        {
            if rows.switch(title, "", &mut app.store.state.settings.shows[i]) {
                app.store.touch();
            }
        }
        let more = "Restore items without losing favorites or history";
        if rows.item("Hidden channels and categories", more) {
            app.open(Hidden::default());
        }
    }

    fn sources(&self, app: &mut App, rows: &mut Rows) {
        if rows.switch(
            "Refresh sources at every start",
            "",
            &mut app.store.state.settings.refresh_on_start,
        ) {
            app.store.touch();
        }
        let any = app.store.state.sources.iter().any(|s| s.enabled);
        let place = rows.c.take(48.0).inset(12.0, 4.0);
        let mut wrap = Wrap::new(place, 40.0);
        if app.refreshing {
            let place = wrap.place(150.0);
            rows.ui.busy(rect(place.x, place.y, 40.0, 40.0));
            rows.ui.label(
                rect(place.x + 44.0, place.y, 106.0, 40.0),
                "Refreshing…",
                Style::new(14.0),
                DIM,
            );
        } else if any && wrap.button(rows.ui, Kind::Plain, Some(icons::REFRESH), "Refresh all") {
            app.refresh_all(show_results);
        }
        if wrap.button(rows.ui, Kind::Plain, Some(icons::ADD), "Add source") {
            app.open(setup::Setup::new(false));
        }
        if app.store.state.sources.is_empty() {
            rows.item("No sources yet", "");
        }
        for source in app.store.state.sources.clone() {
            self.source(app, rows, source);
        }
    }

    fn source(&self, app: &mut App, rows: &mut Rows, source: Source) {
        let id = source.id;
        let names = KINDS
            .iter()
            .zip(source.imports)
            .filter(|k| k.1)
            .map(|k| *k.0);
        let imported = names.collect::<Vec<_>>().join(", ");
        let imported = if imported.is_empty() {
            "None"
        } else {
            &imported
        };
        let state = if source.enabled {
            "Enabled"
        } else {
            "Disabled"
        };
        let mut more = format!("{} · {state}\nImports: {imported}", kind_name(source.kind));
        if let Some(stats) = &source.stats {
            more += &format!("\n{}", summary(stats));
        }
        rows.ui.scoped(("source", id), |ui| {
            let mut rows = Rows {
                ui,
                c: &mut *rows.c,
            };
            let (tap, end) = rows.row(&source.name, &more, 44.0, None);
            let ui = rows.ui;
            let menu = ui.id("menu");
            let place = end.center(40.0, 40.0);
            if ui.icon_button(place, icons::MORE_VERT, "Source actions") || tap.secondary {
                let all = [
                    "Refresh source",
                    "Category filters",
                    "Edit source",
                    if source.enabled {
                        "Disable source"
                    } else {
                        "Enable source"
                    },
                    "Remove source",
                ];
                let on = |i: &usize| *i != 0 || source.enabled && !app.refreshing;
                let item = |i: usize| MenuItem {
                    icon: '\0',
                    label: all[i].into(),
                    value: i,
                };
                ui.menu(
                    menu,
                    place,
                    (0..all.len()).filter(on).map(item).collect(),
                    None,
                );
            } else if tap.clicked {
                return edit_source(app, &source);
            }
            match ui.chosen(menu) {
                Some(0) => app.refresh(vec![id], show_results),
                Some(1) => app.open(Filters::new(&source, true)),
                Some(2) => edit_source(app, &source),
                Some(3) => {
                    if let Some(source) = app.store.source_mut(id) {
                        source.enabled = !source.enabled;
                    }
                    app.store.touch();
                    app.store.load();
                    app.say_for(
                        if source.enabled {
                            "Source disabled"
                        } else {
                            "Source enabled"
                        },
                        0.8,
                    );
                }
                Some(_) => app.confirm_delete("source", &source.name, move |app| {
                    app.store.remove_source(id);
                    app.say("Source deleted");
                    if app.store.state.sources.is_empty() {
                        app.go(Place::All);
                    }
                }),
                None => {}
            }
        });
    }
}

fn kind_name(kind: SourceKind) -> &'static str {
    match kind {
        SourceKind::Xtream => "Xtream",
        SourceKind::Link => "M3U Url",
        SourceKind::File => "M3U",
    }
}

/// Lets one value be chosen in a dialog.
fn choose(app: &mut App, title: &str, all: &[&str], set: fn(&mut Settings, usize)) {
    let dialog = Dialog::new(title).options(all.iter().copied()).buttons(&[]);
    app.ask(dialog.then(move |app, answer| {
        if let Some(i) = answer.option {
            set(&mut app.store.state.settings, i);
            app.store.touch();
        }
    }));
}

/// The page brenTV opens to: one of the bar, or a favorite category.
fn ask_start(app: &mut App) {
    let settings = &app.store.state.settings;
    let pages: Vec<Place> = settings
        .pages()
        .into_iter()
        .filter(|p| *p != Place::Settings)
        .collect();
    let groups = match pages.contains(&Place::Categories) {
        true => app.store.list(&Query {
            view: View::FavoriteCategories,
            kinds: settings.shows,
            group: None,
            text: String::new(),
            words: false,
            sort: Sort::Provider,
            hidden: false,
        }),
        false => vec![],
    };
    let groups: Vec<_> = groups
        .iter()
        .filter_map(|g| match g {
            Entry::Group(g) => Some(app.store.group_key(*g)),
            _ => None,
        })
        .collect();
    let names = pages.iter().map(|p| name_of(*p).to_string());
    let names = names.chain(groups.iter().map(|g| format!("Category: {}", g.key)));
    let dialog = Dialog::new("Start page").options(names).buttons(&[]);
    app.ask(dialog.then(move |app, answer| {
        let Some(i) = answer.option else { return };
        let settings = &mut app.store.state.settings;
        settings.start = pages.get(i).copied().unwrap_or(Place::Categories);
        settings.start_group = groups.get(i.wrapping_sub(pages.len())).cloned();
        app.store.touch();
    }));
}

fn edit_source(app: &mut App, source: &Source) {
    let (id, kind, xtream) = (source.id, source.kind, source.kind == SourceKind::Xtream);
    let mut dialog = Dialog::new(format!("Edit source {}", source.name));
    for (name, on) in KINDS.iter().zip(source.imports) {
        dialog = dialog.switch(format!("Import {}", name.to_lowercase()), on);
    }
    dialog = dialog.field(&source.url, "Url", dialog::Look::Address);
    dialog = match xtream {
        true => dialog
            .field(&source.username, "Username", dialog::Look::Address)
            .field(&source.password, "Password", dialog::Look::Secret),
        false => dialog
            .field(
                &source.guide,
                "XMLTV guide URL (optional)",
                dialog::Look::Address,
            )
            .text("Enable XMLTV in Settings; channels match by tvg-id"),
    };
    let dialog = dialog
        .buttons(&["Cancel", "Save and choose categories…", "Save"])
        .check(move |a| {
            let empty = |i: usize| a.texts[i].trim().is_empty();
            let guide = a.texts[1].trim();
            let known = ["http://", "https://", "file://"]
                .iter()
                .any(|s| guide.starts_with(s));
            match () {
                _ if empty(0) || xtream && (empty(1) || empty(2)) => {
                    Err("Fill in all fields".into())
                }
                _ if !xtream && !empty(1) && !known => Err("Use an HTTP, HTTPS or file URL".into()),
                _ => Ok(()),
            }
        });
    app.ask(dialog.then(move |app, answer| {
        let Some(button @ 1..) = answer.button else {
            return;
        };
        let Some(source) = app.store.source_mut(id) else {
            return;
        };
        let imports = [0, 1, 2].map(|i| answer.switches[i]);
        let changed = source.imports != imports;
        source.imports = imports;
        source.url = answer.texts[0].trim().into();
        match kind {
            SourceKind::Xtream => {
                source.username = answer.texts[1].trim().into();
                source.password = answer.texts[2].clone();
            }
            _ => source.guide = answer.texts[1].trim().into(),
        }
        let source = source.clone();
        app.store.touch();
        app.store.load();
        app.titles.clear();
        if button == 1 {
            app.open(Filters::new(&source, true));
        } else if changed {
            app.offer_refresh(id);
        }
    }));
}

/// "Live 12 · Movies 3 · 4 excluded · 5 min ago"
fn summary(stats: &Stats) -> String {
    let on = stats.kinds.iter().zip(KINDS).filter(|k| k.0.enabled);
    let mut parts: Vec<String> = on
        .map(|(k, name)| match &k.error {
            Some(e) => format!("{name} failed: {e}"),
            None => format!("{name} {}", k.imported),
        })
        .collect();
    let excluded: u32 = stats.kinds.iter().map(|k| k.excluded).sum();
    if excluded > 0 {
        parts.push(format!("{excluded} excluded"));
    }
    parts.extend(stats.error.clone());
    if stats.finished > 0 {
        let minutes = (now() - stats.finished) / 60;
        parts.push(match minutes {
            ..1 => "just now".into(),
            1..60 => format!("{minutes} min ago"),
            60..1440 => format!("{} hr ago", minutes / 60),
            _ => format!("{} days ago", minutes / 1440),
        });
    }
    parts.join(" · ")
}

pub type Results = Vec<(String, Stats)>;
pub type AndThen = Box<dyn FnOnce(&mut App, Results) + Send>;

pub fn show_results(app: &mut App, results: Results) {
    let mut dialog = Dialog::new("Refresh results");
    if results.is_empty() {
        dialog = dialog.text("No enabled sources to refresh.");
    }
    for (name, stats) in results {
        dialog = dialog.part(Part::Head(name)).text(summary(&stats));
        for (kind, title) in stats.kinds.iter().zip(KINDS).filter(|k| k.0.enabled) {
            let failed = kind
                .error
                .as_ref()
                .map(|e| format!("\nFailed (previous rows kept): {e}"));
            dialog = dialog.text(format!(
                "{title}: {} fetched, {} imported, {} excluded, {} categories{}",
                kind.fetched,
                kind.imported,
                kind.excluded,
                kind.categories,
                failed.unwrap_or_default()
            ));
        }
        dialog = dialog.text(format!("{} ms", stats.milliseconds));
    }
    app.ask(dialog);
}

impl App {
    /// Fetches the lists of these sources, after those that are fetched now;
    /// `done` gets how that went.
    pub fn refresh(
        &mut self,
        ids: Vec<u32>,
        done: impl FnOnce(&mut App, Results) + Send + 'static,
    ) {
        self.refreshes.push_back((ids, Box::new(done)));
        self.next_refresh();
    }

    fn next_refresh(&mut self) {
        if self.refreshing {
            return;
        }
        let Some((ids, done)) = self.refreshes.pop_front() else {
            return;
        };
        self.refreshing = true;
        let sources: Vec<_> = ids
            .iter()
            .filter_map(|id| Some((self.store.source(*id)?.clone(), self.store.lists(*id))))
            .collect();
        let folder = self.store.folder.clone();
        work(
            move || {
                std::thread::scope(|scope| {
                    let folder = &folder;
                    let one =
                        |(source, has)| scope.spawn(move || refresh::refresh(source, has, folder));
                    let running: Vec<_> = sources.into_iter().map(one).collect();
                    running
                        .into_iter()
                        .filter_map(|r| r.join().ok())
                        .collect::<Vec<_>>()
                })
            },
            move |app, all| {
                app.refreshing = false;
                let mut results = vec![];
                for new in all {
                    let (name, mut stats) = (new.source.name.clone(), new.stats.clone());
                    if !app.store.apply(new) {
                        stats.error = Some("The source changed while it was refreshed".into());
                    }
                    results.push((name, stats));
                }
                app.titles.clear();
                done(app, results);
                app.next_refresh();
            },
        );
    }

    pub fn refresh_all(&mut self, done: impl FnOnce(&mut App, Results) + Send + 'static) {
        let on = self.store.state.sources.iter().filter(|s| s.enabled);
        self.refresh(on.map(|s| s.id).collect(), done);
    }

    pub fn offer_refresh(&mut self, id: u32) {
        let dialog = Dialog::new("Refresh now?")
            .text("Refresh this source to apply the import filters.")
            .buttons(&["Later", "Refresh now"]);
        self.ask(dialog.then(move |app, answer| {
            if answer.button == Some(1) {
                app.refresh(vec![id], show_results);
            }
        }));
    }

    /// Before anybody asked for it: only failures are told at length.
    pub(super) fn refresh_on_start(&mut self) {
        self.refresh_all(|app, results| {
            if results.iter().any(|r| r.1.error.is_some()) {
                return show_results(app, results);
            }
            let lines: Vec<String> = results.iter().map(|r| summary(&r.1)).collect();
            app.say_for(lines.join("\n"), 2.0);
        });
    }
}

impl Page for Sections {
    fn place(&self) -> Option<Place> {
        Some(Place::Settings)
    }

    fn pass(&mut self, app: &mut App, ui: &mut Ui, r: Rect) {
        let id = ui.id("settings");
        ui.scroll_free(id, r, |ui, all| {
            let mut c = Column::new(middle(all.inset(16.0, 0.0), 900.0));
            c.y += 16.0;
            ui.label(c.take(44.0), "Settings", Style::new(32.0), TEXT);
            c.y += 12.0;
            type Body = fn(&Sections, &mut App, &mut Rows);
            let s = &app.store.state;
            let guide = if s.settings.guide { "Live guide enabled" } else { "Live guide disabled" };
            let on = s.sources.iter().filter(|s| s.enabled).count();
            let sources = format!("{on} enabled · imports and category filters");
            let (keys, timing) = match LINUX {
                true => ("Keyboard and search", "Shortcuts, channel numbers and search timing"),
                false => ("Search", "Search timing"),
            };
            let sections: [(&str, &str, char, Body); SECTIONS] = [
                ("Appearance and navigation", "Start page, scale, corners and TV layout", icons::TUNE, Sections::looks),
                ("Recordings", "DVR folder and schedule padding", icons::FIBER_MANUAL_RECORD, Sections::recordings),
                ("Downloads", "Movie and series folders, queue limits", icons::DOWNLOAD_OUTLINED, Sections::downloads),
                ("Playback", "Player, quality and buffering", icons::PLAY_CIRCLE_OUTLINE, Sections::playback),
                ("Program guide", guide, icons::LIVE_TV, |s, app, rows| s.toggles(app, rows, &GUIDE)),
                (keys, timing, icons::KEYBOARD_OUTLINED, Sections::search),
                ("Library visibility", "Choose what appears in the channel lists", icons::FILTER_LIST, Sections::visibility),
                ("Sources", &sources, icons::PLAYLIST_ADD, Sections::sources),
                ("Private sync", "Favorites, history and movie positions", icons::SYNC, |_, app, rows| {
                    let more = "Automatically through your server, or with an encrypted file. No account.";
                    if rows.item("Sync with another device", more) {
                        app.open(share::Sharing::default());
                    }
                }),
                ("About", "Project and license", icons::INFO_OUTLINE, |_, app, rows| {
                    if rows.item("About brenTV", &format!("{VERSION} · MIT license")) {
                        app.outside(Outside::Open("https://github.com/Magneedo/brenTV".into()));
                    }
                    if rows.item("Licenses", "Of brenTV and what it is built with") {
                        app.open(Licenses(licenses()));
                    }
                }),
                ("", "", '\0', |_, _, _| {}),
            ];
            for (i, (title, more, icon, body)) in sections.iter().enumerate() {
                if title.is_empty() || !LINUX && *title == "Recordings" {
                    continue;
                }
                let top = c.y;
                let height = ui.id(("height", i));
                let known = ui.known_height(height, 72.0);
                ui.fill(rect(c.r.x, top, c.r.w, known), 12.0, CARD);
                let under = std::mem::replace(&mut ui.surface, CARD);
                let place = c.take(72.0);
                let inside = place.inset(BORDER, BORDER);
                if ui.tile_before(ui.id(("section", i)), inside, *icon, title, more, 32.0).clicked {
                    self.open[i] = !self.open[i];
                    ui.again();
                }
                let arrow = if self.open[i] { icons::EXPAND_LESS } else { icons::EXPAND_MORE };
                ui.icon(rect(place.right() - 44.0, place.y, 28.0, place.h), arrow, 24.0, DIM);
                ui.say(place, if self.open[i] { "Open" } else { "Closed" });
                if self.open[i] {
                    body(self, app, &mut Rows { ui, c: &mut c });
                    c.y += 8.0;
                }
                ui.surface = under;
                ui.set_height(height, c.y - top);
                ui.edge(rect(place.x, top, place.w, c.y - top), 12.0, false);
                c.y += 12.0;
            }
            c.y - all.y + 8.0
        });
    }
}

// --- The bar at the bottom ---

/// Shows, hides and moves the pages of the bar.
#[derive(Default)]
struct Bar {
    /// The page that is being dragged.
    held: Option<Place>,
}

impl Page for Bar {
    fn pass(&mut self, app: &mut App, ui: &mut Ui, mut r: Rect) {
        const ROW: f32 = 64.0;
        app.head(ui, &mut r, "Bottom bar");
        ui.scroll_free(ui.id("bar"), r, |ui, all| {
            let mut c = Column::new(middle(all.inset(16.0, 0.0), 900.0));
            c.y += 8.0;
            c.text(ui, "Drag pages or use Move up / Move down. Settings stays last. Keep at least one other page visible.", 14.0, DIM);
            c.y += 12.0;
            let top = c.y;
            let mut bar = app.store.state.settings.bar.clone();
            let before = bar.clone();
            let last = bar.len() - 1;
            let shown = bar[..last].iter().filter(|p| p.1 && (LINUX || p.0 != Place::Recordings)).count();
            let mut to = None;
            for (i, (page, on)) in before.iter().enumerate() {
                let place = c.take(ROW);
                let pinned = i == last;
                let here = LINUX || *page != Place::Recordings;
                ui.scoped(("page", *page as u8), |ui| {
                    if self.held == Some(*page) {
                        ui.fill(place, 8.0, LINE);
                    }
                    let mut inside = place.inset(8.0, 0.0);
                    let icon = inside.cut_left(40.0);
                    ui.icon(rect(icon.x, icon.y, 24.0, icon.h), icon_of(*page), 24.0, DIM);
                    let handle = inside.cut_right(40.0);
                    let track = inside.cut_right(64.0);
                    let (down, up) = (inside.cut_right(40.0), inside.cut_right(40.0));
                    let more = match () {
                        _ if !here => "Available on Linux",
                        _ if pinned => "Always visible",
                        _ => "",
                    };
                    ui.two_lines(inside, name_of(*page), more);
                    if pinned {
                        return ui.track(track.center(52.0, 32.0), true, false);
                    }
                    if i > 0 && ui.icon_button(up, icons::ARROW_UPWARD, "Move up") {
                        to = Some((i, i - 1));
                    }
                    if i + 1 < last && ui.icon_button(down, icons::ARROW_DOWNWARD, "Move down") {
                        to = Some((i, i + 1));
                    }
                    if here && !(*on && shown == 1) {
                        let id = ui.id("on");
                        let tap = ui.tap(id, track);
                        ui.track(track.center(52.0, 32.0), *on, tap.focused);
                        bar[i].1 ^= tap.clicked;
                    } else {
                        ui.track(track.center(52.0, 32.0), *on && here, false);
                    }
                    let id = ui.id("handle");
                    ui.sense(id, handle, PAN);
                    ui.icon(handle, icons::DRAG_HANDLE, 24.0, DIM);
                    if let Some(d) = ui.drag(id) {
                        self.held = (!d.done).then_some(*page);
                        let at = (((d.at.1 - top) / ROW).max(0.0) as usize).min(last - 1);
                        if at != i {
                            to = Some((i, at));
                        }
                        ui.again();
                    }
                });
            }
            if let Some((from, to)) = to {
                let page = bar.remove(from);
                bar.insert(to, page);
            }
            c.y += 8.0;
            let label = "Reset to default";
            let width = ui.button_width(None, label);
            if ui.button(c.take(40.0).center(width, 40.0), Kind::Plain, None, label) {
                bar.clear();
            }
            if bar != before {
                app.store.state.settings.bar = bar;
                app.store.state.settings.arrange();
                app.store.touch();
                ui.again();
            }
            c.y - all.y + 16.0
        });
    }
}

// --- What is hidden ---

#[derive(Default)]
struct Hidden {
    groups: bool,
    /// The state of the library the list is from.
    of: Option<(u32, bool)>,
    found: Arc<Vec<Entry>>,
}

impl Page for Hidden {
    fn pass(&mut self, app: &mut App, ui: &mut Ui, mut r: Rect) {
        const ROW: f32 = 60.0;
        app.head(ui, &mut r, "Hidden items");
        let width = ui.button_width(None, "Restore all");
        let all = rect(r.right() - width - 12.0, r.y - 48.0, width, 40.0);
        if ui.button(all, Kind::Plain, None, "Restore all") {
            app.store.show_all_hidden();
            ui.again();
        }
        let of = Some((app.store.version, self.groups));
        if self.of != of {
            self.of = of;
            self.found = Arc::new(app.store.list(&Query {
                view: if self.groups {
                    View::Categories
                } else {
                    View::All
                },
                kinds: [true; 3],
                group: None,
                text: String::new(),
                words: false,
                sort: Sort::Provider,
                hidden: true,
            }));
        }
        let tabs = r.cut_top(56.0).center(r.w.min(320.0) - 32.0, 40.0);
        if let Some(i) = ui.segments(
            tabs,
            &[('\0', "Channels"), ('\0', "Categories")],
            self.groups as usize,
        ) {
            self.groups = i == 1;
            ui.set_offset(ui.id("hidden"), 0.0);
        }
        if self.found.is_empty() {
            return ui.empty(r, icons::VISIBILITY, "No hidden items");
        }
        let found = self.found.clone();
        ui.scroll(ui.id("hidden"), r, found.len() as f32 * ROW, |ui, all| {
            let all = middle(all, 900.0);
            let from = ((r.y - all.y) / ROW).max(0.0) as usize;
            let to = (((r.bottom() - all.y) / ROW).max(0.0) as usize + 1).min(found.len());
            for (i, entry) in found[from..to].iter().enumerate() {
                let i = from + i;
                let mut place = rect(all.x + 16.0, all.y + i as f32 * ROW, all.w - 32.0, ROW);
                let name = app.store.name(*entry).to_string();
                let item = app.store.item(*entry);
                let group = match entry {
                    Entry::Group(group) => Some(*group),
                    _ => None,
                };
                let own = group.is_some()
                    || item
                        .as_ref()
                        .and_then(|i| app.store.mark(&i.key))
                        .is_some_and(|m| m.hidden);
                let width = ui.button_width(None, "Restore");
                let button = place.cut_right(width).center(width, 40.0);
                let more = if own {
                    ""
                } else {
                    "Hidden by its category · restore the category"
                };
                ui.two_lines(place, &name, more);
                let clicked =
                    own && ui.scoped(i, |ui| ui.button(button, Kind::Plain, None, "Restore"));
                match (clicked, group, item) {
                    (true, Some(group), _) => app.store.hide_group(group, false),
                    (true, _, Some(item)) => app.store.hide(&item, false),
                    _ => {}
                }
            }
        });
    }
}

/// The texts shipped next to the program.
struct Licenses(Vec<String>);

fn licenses() -> Vec<String> {
    let program = std::env::current_exe().and_then(|p| p.canonicalize());
    let text = program.and_then(|p| std::fs::read_to_string(p.with_file_name("licenses.txt")));
    let text = text.unwrap_or_else(|_| "brenTV has the MIT license.".into());
    text.split("\n\n").map(String::from).collect()
}

impl Page for Licenses {
    fn pass(&mut self, app: &mut App, ui: &mut Ui, mut r: Rect) {
        app.head(ui, &mut r, "Licenses");
        ui.scroll_free(ui.id("texts"), r, |ui, all| {
            let mut c = Column::new(middle(all.inset(20.0, 0.0), 860.0));
            for text in &self.0 {
                c.text(ui, text, 12.0, DIM);
                c.y += 12.0;
            }
            c.height() + 24.0
        });
    }
}
