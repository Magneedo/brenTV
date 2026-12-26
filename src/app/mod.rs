//! The app itself: pages that lie on each other, dialogs over them, the
//! player, and what they share.

mod dialog;
mod dvr;
mod files;
mod home;
mod loads;
#[cfg(target_os = "ios")]
mod phone;
mod play;
mod screen;
mod settings;
mod setup;
mod share;
mod timeline;
mod tv;

use std::any::Any;
use std::collections::VecDeque;
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::guide::{self, Titles, Who};
use crate::jobs;
use crate::state::{Page as Place, SourceKind};
use crate::store::Item;
use crate::store::Store;
use crate::ui::*;
pub use dialog::{Answer, Dialog, Part};
use dvr::Full;

pub const NAME: &str = "brenTV";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const NEWS: &str = "\
- brenTV is now one small program written from scratch: it starts at once and uses far less memory and processor time
- Your sources, favorites, history, positions, settings, recordings and downloads were taken over
- Lists show everything at once: no more loading while you scroll
- The program guide keeps the channel names in view and shows what is on now";
const ISSUES: &str = "https://github.com/Magneedo/brenTV/issues/new";
pub const SCALES: [u32; 8] = [75, 90, 100, 110, 125, 150, 175, 200];
const LINUX: bool = cfg!(not(target_os = "ios"));

/// Something that fills the window under the dialogs.
pub trait Page: Any + Send {
    fn pass(&mut self, app: &mut App, ui: &mut Ui, r: Rect);
    /// Its place in the bar at the bottom; pages without one hide the bar.
    fn place(&self) -> Option<Place> {
        None
    }
}

struct Level {
    place: Option<Place>,
    /// Nothing while it is being asked to draw itself.
    page: Option<Box<dyn Page>>,
    /// Keeps the ids of one page apart from those of others.
    serial: u32,
    /// Where the keyboard was when another page came on top.
    focus: Option<Id>,
}

enum Move {
    Open(Box<dyn Page>),
    Back,
    Go(Place),
}

pub type Act = Box<dyn FnOnce(&mut App) + Send>;

struct Timer {
    /// One with the same name takes its place, unless it has none.
    name: &'static str,
    at: Instant,
    act: Act,
}

pub enum Outside {
    Open(String),
    Copy(String),
}

struct Message {
    text: String,
    seconds: f64,
    button: &'static str,
    act: Option<Act>,
}

pub struct App {
    pub store: Store,
    levels: Vec<Level>,
    serial: u32,
    moves: Vec<Move>,
    dialogs: VecDeque<Dialog>,
    timers: Vec<Timer>,
    wishes: Vec<Outside>,
    message: Option<Message>,
    /// What the button of the message on screen does.
    act: Option<Act>,
    pub titles: Titles,
    /// The channels on screen whose programmes are wanted.
    view: Vec<(Who, crate::store::Id)>,
    /// A new database took the place of a damaged one.
    renewed: bool,
    /// Lists are being fetched.
    refreshing: bool,
    /// Sources to refresh after that, and what follows then.
    refreshes: VecDeque<(Vec<u32>, settings::AndThen)>,
    player: play::Player,
    #[cfg(target_os = "ios")]
    phone: phone::Phone,
    dvr: dvr::Dvr,
    loads: loads::Loads,
    sync: share::Runner,
    /// The window has the keyboard.
    active: bool,
}

/// Where a page puts one thing below the other.
pub struct Column {
    pub r: Rect,
    pub y: f32,
}

impl Column {
    pub fn new(r: Rect) -> Column {
        Column { r, y: r.y }
    }
    pub fn take(&mut self, h: f32) -> Rect {
        self.y += h;
        rect(self.r.x, self.y - h, self.r.w, h)
    }
    /// The rest of the page, for text that says how tall it got.
    pub fn rest(&self) -> Rect {
        rect(self.r.x, self.y, self.r.w, 0.0)
    }
    pub fn height(&self) -> f32 {
        self.y - self.r.y
    }
    pub fn text(&mut self, ui: &mut Ui, text: &str, size: f32, color: u32) {
        self.y += ui.paragraph(self.rest(), text, Style::new(size), color, usize::MAX);
    }
}

/// The middle of `r`, up to `width` wide.
pub fn middle(r: Rect, width: f32) -> Rect {
    let width = r.w.min(width);
    rect(r.x + (r.w - width) / 2.0, r.y, width, r.h)
}

/// Puts things side by side, and on the next line when there is no room.
pub struct Wrap {
    r: Rect,
    x: f32,
    pub y: f32,
    height: f32,
}

impl Wrap {
    pub fn new(r: Rect, height: f32) -> Wrap {
        Wrap {
            r,
            x: r.x,
            y: r.y,
            height,
        }
    }
    pub fn place(&mut self, w: f32) -> Rect {
        if self.x > self.r.x && self.x + w > self.r.right() {
            self.x = self.r.x;
            self.y += self.height + 8.0;
        }
        let place = rect(self.x, self.y, w.min(self.r.w), self.height);
        self.x += w + 8.0;
        place
    }
    pub fn button(&mut self, ui: &mut Ui, kind: Kind, icon: Option<char>, label: &str) -> bool {
        let width = ui.button_width(icon, label);
        ui.button(self.place(width), kind, icon, label)
    }
    pub fn bottom(&self) -> f32 {
        self.y + self.height
    }
}

/// Runs `work` in the background, then `done` on the app.
pub fn work<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
    done: impl FnOnce(&mut App, T) + Send + 'static,
) {
    jobs::run(jobs::Kind::Action, move || {
        let result = work();
        jobs::reply(move |app: &mut App| done(app, result));
    });
}

/// Has an iPhone go on for a while after the app was put aside.
fn stay_awake(_on: bool) {
    #[cfg(target_os = "ios")]
    crate::ios::stay_awake(_on);
}

pub fn icon_of(place: Place) -> char {
    match place {
        Place::All => icons::LIST,
        Place::Categories => icons::DASHBOARD,
        Place::Favorites => icons::STAR,
        Place::History => icons::HISTORY,
        Place::Downloads => icons::VIDEO_LIBRARY,
        Place::Recordings => icons::FIBER_MANUAL_RECORD,
        Place::Settings => icons::SETTINGS,
    }
}

pub fn name_of(place: Place) -> &'static str {
    match place {
        Place::All => "All",
        Place::Categories => "Categories",
        Place::Favorites => "Favorites",
        Place::History => "History",
        Place::Downloads => "Media",
        Place::Recordings => "DVR",
        Place::Settings => "Settings",
    }
}

impl App {
    fn new(folder: &Path) -> App {
        let mut app = App {
            store: Store::open(folder),
            levels: vec![],
            serial: 0,
            moves: vec![],
            dialogs: VecDeque::new(),
            timers: vec![],
            wishes: vec![],
            message: None,
            act: None,
            titles: Titles::default(),
            view: vec![],
            renewed: false,
            refreshing: false,
            refreshes: VecDeque::new(),
            player: Default::default(),
            #[cfg(target_os = "ios")]
            phone: Default::default(),
            dvr: Default::default(),
            loads: Default::default(),
            sync: Default::default(),
            active: true,
        };
        #[cfg(target_os = "ios")]
        app.settle_in();
        app.recover_recordings();
        app.recover_downloads();
        if let Some(broken) = app.store.broken.clone() {
            app.unreadable(broken);
            return app;
        }
        if let Some(notice) = app.store.notice.take() {
            app.ask(
                Dialog::new("Library restored")
                    .text(notice)
                    .buttons(&["OK"]),
            );
        }
        app.check_library();
        let first = app.store.state.settings.first_page();
        app.go(first);
        if app.store.state.settings.refresh_on_start && !app.store.state.sources.is_empty() {
            app.refresh_on_start();
        }
        app.sync_now();
        app.news();
        app
    }

    /// Nothing else can be done: a new library would write over the lists of
    /// the one that cannot be read.
    fn unreadable(&mut self, why: String) {
        let text = format!("{why}\n\nRepair the file or move it away, then start brenTV again.");
        let dialog = Dialog::new("Your library cannot be read").text(text);
        self.ask(dialog.buttons(&[]).then(|app, _| app.unreadable(why)));
    }

    /// Has another thread look for damage a failing disk did. A list with
    /// some comes from the provider again.
    fn check_library(&mut self) {
        self.store.back_up();
        let files = self.store.files();
        work(
            move || files.into_iter().filter(|f| !f.is_whole()).collect(),
            |app, bad: Vec<crate::catalog::File>| {
                // Not if a new one took its place meanwhile.
                let bad = bad.iter().filter(|f| !f.is_whole());
                app.store.damaged.extend(bad.map(|f| (f.source, f.kind)));
                let mut sources: Vec<u32> = app.store.damaged.iter().map(|d| d.0).collect();
                sources.dedup();
                if !sources.is_empty() {
                    app.say("A list was damaged on the disk and is fetched again.");
                    app.refresh(sources, |app, results| {
                        if results.iter().any(|r| r.1.error.is_some()) {
                            settings::show_results(app, results);
                        }
                    });
                }
            },
        );
    }

    /// Something could not be saved. All of it is still here, and is saved
    /// again: at once to a new file if the old one was damaged, or later.
    pub fn not_saved(&mut self, why: String, damaged: bool) {
        self.store.not_saved();
        if damaged && !std::mem::replace(&mut self.renewed, true) {
            return self.store.touch();
        }
        self.trouble(format!("{why}. Check the free disk space."));
        self.after("save", 30_000, |app| app.store.touch());
    }

    /// Tells what is new after an update.
    fn news(&mut self) {
        let state = &mut self.store.state;
        if state.sources.is_empty() {
            state.seen = VERSION.into();
        }
        if state.seen == VERSION {
            return;
        }
        let dialog = Dialog::new(format!("New in brenTV {VERSION}"));
        self.ask(
            dialog
                .text(NEWS)
                .buttons(&["Don't show again"])
                .then(|app, answer| {
                    if answer.button.is_some() {
                        app.store.state.seen = VERSION.into();
                        app.store.touch();
                    }
                }),
        );
    }

    // --- Pages ---

    pub fn open(&mut self, page: impl Page) {
        self.moves.push(Move::Open(Box::new(page)));
    }

    pub fn back(&mut self) {
        self.moves.push(Move::Back);
    }

    pub fn go(&mut self, place: Place) {
        self.moves.push(Move::Go(place));
    }

    /// The topmost page if it is a `T`.
    pub fn top<T: Page>(&mut self) -> Option<&mut T> {
        let page: &mut dyn Any = self.levels.last_mut()?.page.as_mut()?.as_mut();
        page.downcast_mut()
    }

    /// An open page that is a `T`, also below others.
    pub fn page<T: Page>(&mut self) -> Option<&mut T> {
        self.levels.iter_mut().rev().find_map(|l| {
            let page: &mut dyn Any = l.page.as_mut()?.as_mut();
            page.downcast_mut()
        })
    }

    fn push(&mut self, page: Box<dyn Page>) {
        self.serial += 1;
        let place = page.place();
        self.levels.push(Level {
            page: Some(page),
            place,
            serial: self.serial,
            focus: None,
        });
    }

    /// Goes where the last pass or an answer wanted to go.
    fn moved(&mut self, ui: &mut Ui) {
        for step in std::mem::take(&mut self.moves) {
            ui.again();
            match step {
                Move::Open(page) => {
                    if let Some(level) = self.levels.last_mut() {
                        level.focus = ui.focused();
                    }
                    ui.unfocus();
                    self.push(page);
                }
                Move::Back if self.levels.len() > 1 => {
                    self.levels.pop();
                    ui.unfocus();
                    if let Some(id) = self.levels.last().and_then(|l| l.focus) {
                        ui.focus_on(id);
                    }
                }
                Move::Back => {}
                Move::Go(place) => {
                    ui.unfocus();
                    self.levels.clear();
                    self.start(place);
                }
            }
        }
    }

    /// Opens a page with nothing below it, or what has to come first.
    fn start(&mut self, place: Place) {
        let settings = &self.store.state.settings;
        let (tv, group) = (settings.tv, settings.start_group.clone());
        if self.store.state.sources.is_empty() {
            return self.push(Box::new(setup::Setup::new(true)));
        }
        if tv {
            self.push(Box::new(tv::Tiles {
                of: None,
                begun: false,
            }));
            if place != Place::Settings {
                return;
            }
        }
        let page = self.page_of(place);
        self.push(page);
        // At the start only, the category chosen for it.
        let group = group.filter(|_| self.serial == 1 && place == Place::Categories);
        if let Some(group) = group.and_then(|g| self.store.find_group(&g)) {
            let list = home::List::group(self, group);
            self.push(Box::new(list));
        }
    }

    fn page_of(&mut self, place: Place) -> Box<dyn Page> {
        match place {
            Place::Recordings => Box::new(dvr::Recordings),
            Place::Downloads => Box::new(files::Files::new()),
            Place::Settings => Box::new(settings::Sections::default()),
            _ => Box::new(home::List::new(self, place)),
        }
    }

    fn levels_open(&self) -> usize {
        self.levels.len()
    }

    // --- Messages, dialogs and timers ---

    /// Says something at the bottom of the window.
    pub fn say(&mut self, text: impl Into<String>) {
        self.say_for(text, 4.0);
    }

    pub fn say_for(&mut self, text: impl Into<String>, seconds: f64) {
        self.message = Some(Message {
            text: text.into(),
            seconds,
            button: "",
            act: None,
        });
    }

    /// Says something and offers to do something about it.
    pub fn offer(
        &mut self,
        text: impl Into<String>,
        button: &'static str,
        act: impl FnOnce(&mut App) + Send + 'static,
    ) {
        let act: Act = Box::new(act);
        self.message = Some(Message {
            text: text.into(),
            seconds: 6.0,
            button,
            act: Some(act),
        });
    }

    /// Something went wrong that the person may want to report.
    pub fn trouble(&mut self, text: String) {
        let short = text.lines().next().unwrap_or("").to_string();
        self.offer(short, "Details", move |app| {
            let dialog = Dialog::new("Error")
                .text("Something went wrong. Please report it if it happens again.")
                .code(&text)
                .buttons(&["Report issue", "Copy", "Close"]);
            app.ask(dialog.then(move |app, answer| match answer.button {
                Some(0) => app.outside(Outside::Open(ISSUES.into())),
                Some(1) => app.outside(Outside::Copy(text)),
                _ => {}
            }));
        });
    }

    pub fn ask(&mut self, dialog: Dialog) {
        self.dialogs.push_back(dialog);
    }

    /// Runs `act` in some milliseconds.
    pub fn after(
        &mut self,
        name: &'static str,
        milliseconds: i64,
        act: impl FnOnce(&mut App) + Send + 'static,
    ) {
        self.cancel(name);
        let at = Instant::now() + Duration::from_millis(milliseconds.max(0) as u64);
        self.timers.push(Timer {
            name,
            at,
            act: Box::new(act),
        });
    }

    pub fn cancel(&mut self, name: &'static str) {
        self.timers.retain(|t| name.is_empty() || t.name != name);
    }

    fn tick(&mut self) {
        let now = Instant::now();
        while let Some(i) = self.timers.iter().position(|t| t.at <= now) {
            let timer = self.timers.remove(i);
            (timer.act)(self);
        }
    }

    // --- The window ---

    fn pass(&mut self, ui: &mut Ui) {
        self.moved(ui);
        self.scale_keys(ui);
        let settings = &self.store.state.settings;
        ui.square = settings.square;
        ui.set_zoom(settings.scale as f32 / 100.0);
        self.view.clear();
        ui.fill(ui.window(), 0.0, BACK);
        let mut r = ui.window();
        r.cut_top(ui.insets[0]);
        r.cut_right(ui.insets[1]);
        r.cut_left(ui.insets[3]);
        self.page_pass(ui, r);
        self.loads_sheet(ui);
        self.dialog_pass(ui);
        self.moved(ui);
        if ui.was_toasted()
            && let Some(act) = self.act.take()
        {
            act(self);
            ui.again();
        }
        for wish in self.wishes.drain(..) {
            match wish {
                Outside::Open(address) => ui.system.open(&address),
                Outside::Copy(text) => ui.system.copy(&text),
            }
        }
        if let Some(m) = self.message.take() {
            ui.toast_for(m.text, m.seconds, m.button);
            self.act = m.act;
        }
    }

    fn page_pass(&mut self, ui: &mut Ui, mut r: Rect) {
        let Some(level) = self.levels.last_mut() else {
            return;
        };
        let (serial, page) = (level.serial, level.page.take());
        let Some(mut page) = page else { return };
        level.place = page.place();
        if let Some(place) = page.place() {
            r.cut_bottom(ui.insets[2].max(ui.keyboard));
            let hidden = ui.keyboard > 0.0 || self.store.state.settings.tv;
            let bar = r.cut_bottom(if hidden { 0.0 } else { 76.0 });
            self.bar(ui, bar, place);
            self.red_strip(ui, &mut r);
        }
        ui.clipped(r, |ui| ui.scoped(serial, |ui| page.pass(self, ui, r)));
        if page.place().is_some() {
            self.loads_button(ui, r);
        }
        if let Some(level) = self.levels.iter_mut().find(|l| l.serial == serial) {
            level.page = Some(page);
        }
        self.keys(ui);
    }

    /// The pages at the bottom of the window.
    fn bar(&mut self, ui: &mut Ui, mut r: Rect, here: Place) {
        if r.is_empty() {
            return;
        }
        ui.fill(r.cut_top(BORDER), 0.0, LINE);
        let pages = self.store.state.settings.pages();
        let width = r.w / pages.len() as f32;
        for (i, page) in pages.iter().enumerate() {
            let place = rect(r.x + i as f32 * width, r.y, width, r.h);
            let tap = ui.tap(ui.id(("bar", i)), place);
            let on = *page == here;
            // Little room is for the pictures alone.
            let named = width >= 60.0;
            let down = if named { 10.0 } else { 20.0 };
            let wide = width.min(60.0);
            let pill = rect(place.x + (width - wide) / 2.0, r.y + down, wide, 32.0);
            if on {
                ui.say(place, "Selected");
                ui.fill(pill, 16.0, ACCENT);
            } else if tap.over || tap.down {
                ui.fill(pill, 16.0, 0x1aeeeeee);
            }
            if tap.focused {
                ui.border(pill, 16.0, if on { TEXT } else { ACCENT }, BORDER);
            }
            let color = if on { TEXT } else { DIM };
            ui.icon(pill, icon_of(*page), 24.0, color);
            let label = rect(place.x + 1.0, pill.bottom() + 4.0, width - 2.0, 16.0);
            let style = Style::new(if width < 70.0 { 10.5 } else { 12.0 });
            match named {
                true => _ = ui.label_at(label, name_of(*page), style, color, Align::Center),
                false => ui.say(place, name_of(*page)),
            }
            if tap.clicked {
                self.visit(ui, *page);
            }
        }
    }

    /// Tells of running recordings above the bar.
    fn red_strip(&mut self, ui: &mut Ui, r: &mut Rect) {
        let count = self.recordings_running();
        if count == 0 {
            return;
        }
        let plural = if count == 1 { "" } else { "s" };
        let text = format!("{count} recording{plural} · Open DVR");
        let place = r.cut_bottom(40.0);
        let tap = ui.tap(ui.id("red"), place);
        if tap.over || tap.focused {
            ui.fill(place, 0.0, if tap.focused { ACCENT } else { 0x12eeeeee });
        }
        let width = ui.fonts.width(Style::new(14.0), &text) + 22.0;
        let mut middle = place.center(width, place.h);
        ui.icon(
            middle.cut_left(20.0),
            icons::FIBER_MANUAL_RECORD,
            14.0,
            URGENT,
        );
        ui.label(
            rect(middle.x, middle.y, middle.w + 2.0, middle.h),
            &text,
            Style::new(14.0),
            TEXT,
        );
        if tap.clicked {
            self.visit(ui, Place::Recordings);
        }
    }

    /// Goes to a page of the bar; the one that is open stays as it is.
    fn visit(&mut self, ui: &mut Ui, place: Place) {
        let open = self.levels.len() == 1 && self.levels[0].place == Some(place);
        match self.store.state.settings.tv {
            _ if open => {}
            true => self.enter(place),
            false => self.go(place),
        }
        ui.again();
    }

    /// The top of a page over others; true for the way back. Returns what is
    /// left of `r`.
    pub fn head(&mut self, ui: &mut Ui, r: &mut Rect, title: &str) {
        let mut top = r.cut_top(56.0);
        let back = top.cut_left(56.0);
        // TV mode has none in the lists.
        let place = self.levels.last().and_then(|l| l.place);
        let list = !matches!(place, None | Some(Place::Recordings | Place::Settings));
        if self.levels.len() > 1 && !(list && self.store.state.settings.tv) {
            if ui.icon_button(back, icons::ARROW_BACK, "Back") {
                self.back();
            }
        } else {
            top.x -= 40.0;
            top.w += 40.0;
        }
        ui.label(top, title, Style::new(22.0), TEXT);
    }

    /// Keys that work on every page.
    fn keys(&mut self, ui: &mut Ui) {
        if ui.typing() {
            return;
        }
        if ui.pressed(Key::Escape) || ui.pressed(Key::Backspace) {
            self.back();
        }
        let settings = &self.store.state.settings;
        let listed = self.levels.last().and_then(|l| l.place);
        if !settings.shortcuts || listed.is_none() {
            return;
        }
        let pages = settings.pages();
        for (i, page) in pages.iter().enumerate() {
            if ui.pressed(Key::Char((b'1' + i as u8) as char)) {
                self.visit(ui, *page);
            }
        }
        if LINUX && ui.pressed(Key::Char('l')) {
            self.visit(ui, Place::Downloads);
        }
        if ui.pressed(Key::Char('?')) {
            self.ask(dialog::shortcuts());
            ui.again();
        }
    }

    fn scale_keys(&mut self, ui: &mut Ui) {
        let at = SCALES.partition_point(|s| *s < self.store.state.settings.scale);
        let next = if ui.ctrl(Key::Char('=')) || ui.ctrl(Key::Char('+')) {
            SCALES[(at + 1).min(SCALES.len() - 1)]
        } else if ui.ctrl(Key::Char('-')) {
            SCALES[at.saturating_sub(1)]
        } else if ui.ctrl(Key::Char('0')) {
            100
        } else {
            return;
        };
        self.store.state.settings.scale = next;
        self.store.touch();
    }

    /// Has the person choose a file.
    #[cfg(not(target_os = "ios"))]
    pub fn pick(
        &mut self,
        title: &'static str,
        act: impl FnOnce(&mut App, PathBuf) + Send + 'static,
    ) {
        self.open(files::Files::picker(title, act));
    }

    /// Asks where to save a file; `done` is told whether that went well.
    #[cfg(not(target_os = "ios"))]
    pub fn save_file(
        &mut self,
        title: &str,
        name: String,
        bytes: Vec<u8>,
        done: impl FnOnce(&mut App, bool) + Send + 'static,
    ) {
        let home = std::env::var("HOME").unwrap_or_default();
        let dialog = Dialog::new(title)
            .field(
                &format!("{home}/{name}"),
                "Absolute file path",
                dialog::Look::Address,
            )
            .buttons(&["Cancel", "Save"])
            .check(|a| match Path::new(a.texts[0].trim()) {
                path if !path.is_absolute() => Err("Enter the whole path, from /".into()),
                path if path.exists() => Err("This file exists already".into()),
                _ => Ok(()),
            });
        self.ask(dialog.then(move |app, answer| {
            if answer.button == Some(1) {
                let saved = share::write(Path::new(answer.texts[0].trim()), &bytes);
                done(app, saved);
            }
        }));
    }

    /// Has the system show a folder.
    fn show_folder(&mut self, folder: String) {
        std::thread::spawn(move || {
            let done = std::process::Command::new("xdg-open").arg(folder).status();
            if !done.is_ok_and(|s| s.success()) {
                jobs::reply(|app: &mut App| app.say("Could not open the folder."));
            }
        });
    }

    /// Asks the system for something.
    pub fn outside(&mut self, what: Outside) {
        self.wishes.push(what);
    }

    /// What is known of the programmes of a channel on screen: a line, and
    /// all of it to be read aloud.
    fn look_at(&mut self, row: u32) -> Option<(String, String)> {
        let entry = crate::store::Id::Row(row);
        let who = self.who(row)?;
        self.view.push((who, entry));
        self.titles.label(who)
    }

    /// Names a channel that has a guide.
    fn who(&self, row: u32) -> Option<Who> {
        let (source, id, name) = self.store.guide_of(row);
        let xmltv = self.store.state.settings.xmltv && !name.is_empty();
        let provider = self.store.source(source)?.kind == SourceKind::Xtream;
        (provider || xmltv).then_some((source, id as u64))
    }

    fn guide_place(&self, row: u32) -> Option<guide::Place> {
        let (source, id, name) = self.store.guide_of(row);
        let source = Box::new(self.store.source(source)?.clone());
        Some(match source.kind {
            SourceKind::Xtream => guide::Place::Provider(source, id),
            _ => guide::Place::Document(source, name.into()),
        })
    }

    /// The channels whose programmes are wanted: the one that plays, and
    /// those on screen while the person looks.
    fn wanted(&self) -> Vec<(Who, crate::store::Id)> {
        let shown = self.view.iter().filter(|_| self.active).copied();
        self.player_view().into_iter().chain(shown).collect()
    }

    /// Asks for the programmes that are wanted, one after the other.
    fn ask_titles(&mut self) {
        let wanted = self.wanted();
        let view: Vec<Who> = wanted.iter().map(|v| v.0).collect();
        let (who, wait) = self.titles.next(&view);
        if let Some(wait) = wait {
            self.after("titles", wait, |_| {});
        }
        let Some(who) = who else { return };
        let row = wanted.iter().find(|v| v.0 == who).map(|v| v.1);
        let place = match row {
            Some(crate::store::Id::Row(row)) => self.guide_place(row),
            _ => None,
        };
        // A document is here already, or loaded once for all its channels.
        if let Some(guide::Place::Provider(..)) = place {
            self.titles.slow_down();
        }
        let epoch = self.titles.epoch;
        work(
            move || match place {
                Some(place) => guide::now_next(&place),
                None => Ok(Default::default()),
            },
            move |app, answer| {
                let view: Vec<Who> = app.wanted().iter().map(|v| v.0).collect();
                app.titles.answer(epoch, who, answer, &view);
            },
        );
    }

    /// Everything is drawn, or something happened while the window is hidden.
    fn settled(&mut self) {
        self.ask_titles();
        self.retitle();
        if std::mem::take(&mut self.store.shared) {
            self.sync_soon();
        }
        self.store.save();
    }
}

/// What the platform's shell asks and tells.
impl App {
    pub fn hides_cursor(&self) -> bool {
        self.player.is_inside() && !self.player.bars
    }

    pub fn is_fullscreen(&self) -> bool {
        self.player.full
    }

    /// The window got or lost the keyboard.
    pub fn active(&mut self, on: bool) {
        if on && !self.active {
            self.sync_again();
        }
        self.active = on;
    }

    /// Ends what still runs, before the program does.
    pub fn finish(&mut self) {
        self.keep_playing();
        self.finish_downloads();
        self.finish_recordings();
        self.sync_at_end();
        self.store.finish();
    }
}

/// The interface and the app, for the platform's shell to drive.
pub struct Shell {
    pub ui: Ui,
    pub app: App,
    start: Instant,
    /// The list of shapes and regions is older than what they show.
    stale: bool,
}

impl Shell {
    pub fn new(system: Box<dyn System>, folder: &Path) -> Shell {
        let app = App::new(folder);
        let mut ui = Ui::new(system);
        let settings = &app.store.state.settings;
        ui.square = settings.square;
        ui.set_zoom(settings.scale as f32 / 100.0);
        ui.fonts.known = serde_json::from_str(&app.store.state.fonts).unwrap_or_default();
        Shell {
            ui,
            app,
            start: Instant::now(),
            stale: true,
        }
    }

    fn pass(&mut self) -> bool {
        self.ui.begin();
        self.app.pass(&mut self.ui);
        self.ui.end()
    }

    /// Hands an event to the interface; true when it has to be painted again.
    pub fn event(&mut self, event: Event) -> bool {
        self.ui.now = self.start.elapsed().as_secs_f64();
        if self.stale && !matches!(event, Event::Move(..) | Event::Wheel(..)) {
            self.settle();
        }
        if self.ui.event(event) {
            self.pass();
            self.stale = true;
        }
        self.stale |= self.ui.is_stale();
        self.stale
    }

    /// Does what a tap on a region does, for a screen reader.
    pub fn activate(&mut self, id: Id) {
        self.settle();
        self.ui.activate(id);
        self.pass();
        self.stale = true;
    }

    /// Background work has news.
    pub fn news(&mut self) {
        for reply in jobs::replies() {
            reply(&mut self.app);
        }
        self.stale = true;
    }

    /// The time asked for through [`Shell::next`] has come.
    pub fn tick(&mut self) {
        self.ui.now = self.start.elapsed().as_secs_f64();
        self.app.tick();
        if self.ui.tick() {
            self.pass();
        }
        self.app.settled();
        self.stale = true;
    }

    /// When to call [`Shell::tick`].
    pub fn next(&self) -> Option<Instant> {
        let at = self
            .ui
            .next()
            .map(|at| self.start + Duration::from_secs_f64(at.max(0.0)));
        at.into_iter()
            .chain(self.app.timers.iter().map(|t| t.at))
            .min()
    }

    /// Brings the list of shapes up to date.
    pub fn settle(&mut self) {
        self.ui.now = self.start.elapsed().as_secs_f64();
        for _ in 0..5 {
            if !self.pass() {
                break;
            }
        }
        self.stale = false;
        if std::mem::take(&mut self.ui.fonts.learned) {
            self.app.store.state.fonts = self.ui.fonts.remembered();
            self.app.store.touch();
        }
        self.app.settled();
    }
}
