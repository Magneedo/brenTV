//! Private sync: the page, and the runs that happen by themselves.

use std::sync::mpsc::channel;

use super::*;
use crate::store::replace;
use crate::sync::{self, make_file, open_file, read_code, show_code};
use crate::util::{local, now};

/// What sync does in the background.
#[derive(Default)]
pub struct Runner {
    running: bool,
    /// Something changed since the run began.
    again: bool,
    /// Something here that the server doesn't know yet.
    pending: bool,
    last: Option<Instant>,
}

type Code = [u8; 16];

impl App {
    fn sync_code(&self) -> Option<(String, Code)> {
        let sync = &self.store.state.sync;
        let code = read_code(&sync.code).filter(|_| !sync.server.is_empty())?;
        Some((sync.server.clone(), code))
    }

    /// The person did something that other devices should know. More may
    /// follow right away.
    pub(super) fn sync_soon(&mut self) {
        if !self.store.state.sync.server.is_empty() {
            self.sync.pending = true;
            self.after("sync", 2000, App::sync_now);
        }
    }

    /// The person is back: others may have changed something meanwhile.
    pub(super) fn sync_again(&mut self) {
        if self
            .sync
            .last
            .is_none_or(|t| t.elapsed() > Duration::from_secs(120))
        {
            self.sync_now();
        }
    }

    pub(super) fn sync_now(&mut self) {
        let Some((server, code)) = self.sync_code() else {
            return;
        };
        self.cancel("sync");
        if self.sync.running {
            self.sync.again = true;
            return;
        }
        (self.sync.running, self.sync.last) = (true, Some(Instant::now()));
        stay_awake(true);
        let pending = std::mem::take(&mut self.sync.pending);
        work(
            move || sync::download(&server, &code),
            move |app, remote| {
                let Some((server, code)) = app.sync_code().filter(|own| own.1 == code) else {
                    app.sync.running = false;
                    return stay_awake(false);
                };
                match remote.and_then(|all| sync::reconcile(&mut app.store, &code, all.as_ref())) {
                    Ok((Some(copy), _)) => work(
                        move || sync::upload(&server, &code, &copy),
                        move |app, result| app.synced(result, pending),
                    ),
                    Ok((None, _)) => app.synced(Ok(()), pending),
                    Err(e) => app.synced(Err(e), pending),
                }
            },
        );
    }

    fn synced(&mut self, result: anyhow::Result<()>, pending: bool) {
        stay_awake(false);
        self.sync.running = false;
        // What didn't reach the server is tried again before the end.
        self.sync.pending |= pending && result.is_err();
        let state = &mut self.store.state.sync;
        match result {
            Ok(()) => (state.last, state.error) = (now(), None),
            Err(e) => state.error = Some(format!("{e:#}")),
        }
        self.store.touch();
        if std::mem::take(&mut self.sync.again) {
            self.sync_now();
        }
    }

    /// Changes nobody else knows of leave before the app is put aside.
    #[cfg(target_os = "ios")]
    pub(super) fn sync_rest(&mut self) {
        if self.sync.pending {
            self.sync_now();
        }
    }

    /// The last chance for changes nobody else knows of, but not for long.
    pub(super) fn sync_at_end(&mut self) {
        let Some((server, code)) = self.sync_code().filter(|_| self.sync.pending) else {
            return;
        };
        let end = Instant::now() + Duration::from_secs(5);
        let left = || end.saturating_duration_since(Instant::now());
        let (send, remote) = channel();
        let from = server.clone();
        std::thread::spawn(move || send.send(sync::download(&from, &code)));
        let Ok(Ok(remote)) = remote.recv_timeout(left()) else {
            return;
        };
        let Ok((Some(copy), _)) = sync::reconcile(&mut self.store, &code, remote.as_ref()) else {
            return;
        };
        let (send, done) = channel();
        std::thread::spawn(move || send.send(sync::upload(&server, &code, &copy)));
        if let Ok(Ok(())) = done.recv_timeout(left()) {
            let state = &mut self.store.state.sync;
            (state.last, state.error) = (now(), None);
            self.store.touch();
        }
    }
}

#[derive(Default)]
pub struct Sharing {
    server: Field,
    shown: bool,
    problem: &'static str,
    status: String,
    busy: bool,
}

const DIGITS: usize = 39;

fn grouped(code: &str) -> String {
    let parts: Vec<&str> = code
        .as_bytes()
        .chunks(5)
        .filter_map(|c| std::str::from_utf8(c).ok())
        .collect();
    parts.join(" ")
}

fn digits(text: &str) -> String {
    text.chars().filter(char::is_ascii_digit).collect()
}

fn ask_number(app: &mut App, action: &str, then: impl FnOnce(&mut App, String) + Send + 'static) {
    let dialog = Dialog::new("Enter sync number")
        .field("", "39-digit number", dialog::Look::Code)
        .buttons(&["Cancel", action])
        .check(|a| {
            let fits = digits(&a.texts[0]).len() == DIGITS;
            fits.then_some(()).ok_or("The number has 39 digits".into())
        });
    app.ask(dialog.then(move |app, answer| {
        if answer.button == Some(1) {
            then(app, digits(&answer.texts[0]));
        }
    }));
}

fn page(app: &mut App) -> Option<&mut Sharing> {
    app.page::<Sharing>()
}

/// Starts automatic sync; without a number, with a new one.
fn set_up(app: &mut App, server: &str, number: Option<String>) {
    let code = match &number {
        Some(number) => read_code(number),
        None => {
            let mut code = Code::default();
            getrandom::fill(&mut code).ok().map(|_| code)
        }
    };
    let (Ok(server), Some(code)) = (sync::server(server), code) else {
        if let Some(page) = page(app) {
            page.problem = "Enter a full https:// address and a 39-digit sync number.";
        }
        return;
    };
    let code = show_code(&code);
    app.store.state.sync = crate::state::Sync {
        server,
        code: code.clone(),
        ..Default::default()
    };
    app.store.touch();
    app.sync = Runner {
        pending: true,
        ..Default::default()
    };
    app.sync_now();
    if number.is_none() {
        let text = "Enter this number and the same server address on your other devices. Keep it private. Anyone with both can read and change your synced activity.";
        app.ask(
            Dialog::new("Your sync number")
                .text(text)
                .part(Part::Code(grouped(&code)))
                .text("You can show it again on this page.")
                .buttons(&["Done"]),
        );
    }
}

fn turn_off(app: &mut App) {
    let dialog = Dialog::new("Turn off automatic sync?")
        .text("This device forgets the sync number and stops syncing. Your activity here stays. Other devices keep syncing, and the server keeps its encrypted copy.")
        .buttons(&["Cancel", "Turn off"]);
    app.ask(dialog.then(|app, answer| {
        if answer.button == Some(1) {
            app.store.state.sync = Default::default();
            app.store.touch();
            app.cancel("sync");
            app.sync = Runner::default();
            if let Some(page) = page(app) {
                page.shown = false;
            }
        }
    }));
}

const FAILED: &str = "Could not sync. Check the file, sync number and available space.";

fn tell(app: &mut App, text: impl Into<String>) {
    if let Some(page) = page(app) {
        (page.busy, page.status) = (false, text.into());
    }
}

fn export(app: &mut App) {
    let Ok((code, bytes, count)) = make_file(&app.store) else {
        return tell(app, FAILED);
    };
    if count == 0 {
        return tell(
            app,
            "No favorites, history or movie positions to share yet.",
        );
    }
    let name = format!("brentv-{}.brensync", now());
    app.save_file(
        "Save encrypted sync file",
        name,
        bytes,
        move |app, saved| {
            if !saved {
                return tell(app, FAILED);
            }
            tell(app, format!("Saved an encrypted file with {count} items."));
            show_number(app, code);
        },
    );
}

/// Until the person says that it is kept.
fn show_number(app: &mut App, code: String) {
    let dialog = Dialog::new("Save your sync number")
        .text("This number unlocks the file you just saved. Keep it separate from the file. Anyone with both can read your activity.")
        .part(Part::Code(grouped(&code)))
        .text("It only appears here. If you lose it, export a new file.")
        .buttons(&["Copy", "Done"]);
    app.ask(dialog.then(move |app, answer| {
        if answer.button == Some(0) {
            app.outside(Outside::Copy(code.clone()));
            app.say("Copied");
        }
        if answer.button != Some(1) {
            show_number(app, code);
        }
    }));
}

fn import(app: &mut App) {
    app.pick("Open a brenTV sync file", |app, path| {
        const MOST: u64 = 8 << 20;
        let size = std::fs::metadata(&path).map_or(0, |m| m.len());
        let data = std::fs::read(&path).ok().filter(|_| (1..=MOST).contains(&size));
        let Some(data) = data else { return tell(app, FAILED) };
        ask_number(app, "Preview", move |app, number| {
            let all = read_code(&number).and_then(|code| Some((code, open_file(&code, &data).ok()?)));
            let Some((code, all)) = all else { return tell(app, FAILED) };
            let matched = sync::count(&app.store, &code, &all);
            if matched == 0 {
                return tell(app, "No matching items. Add or refresh the same sources first.");
            }
            let text = format!(
                "{matched} of {} items match this device. For each favorite and history item, the most recent change on either device wins, removals included. History keeps the 36 most recent items. For movies, the latest saved position wins, even if you rewound.",
                all.len()
            );
            let dialog = Dialog::new("Merge activity?").text(text).buttons(&["Cancel", "Merge"]);
            app.ask(dialog.then(move |app, answer| {
                if answer.button == Some(1) {
                    let done = sync::merge(&mut app.store, &code, &all);
                    app.store.touch();
                    app.sync_soon();
                    tell(app, format!("Merged {done} matching items."));
                }
            }));
        });
    });
}

/// "Last synced at 18:05."
fn when(time: i64) -> String {
    let (at, today) = (local(time), local(now()));
    let hour = guide::hour(time);
    match (at.year, at.month, at.day) == (today.year, today.month, today.day) {
        true => format!("Last synced at {hour}."),
        false => format!(
            "Last synced {}-{:02}-{:02} at {hour}.",
            at.year, at.month, at.day
        ),
    }
}

impl Page for Sharing {
    fn pass(&mut self, app: &mut App, ui: &mut Ui, mut r: Rect) {
        app.head(ui, &mut r, "Private sync");
        ui.scroll_free(ui.id("sync"), r, |ui, all| {
            let mut c = Column::new(middle(all.inset(20.0, 0.0), 860.0));
            c.y += 12.0;
            ui.label(c.take(30.0), "Automatic sync", Style::new(22.0), TEXT);
            c.y += 8.0;
            c.text(ui, "Use the same server and sync number on each device. Your favorites, history and movie positions are encrypted before upload. The server can see your IP address, timing and file size. No account is needed.", 14.0, TEXT);
            c.y += 20.0;
            let sync = app.store.state.sync.clone();
            if sync.server.is_empty() {
                self.start(app, ui, &mut c);
            } else {
                self.running(app, ui, &mut c, &sync);
            }
            if !self.problem.is_empty() {
                c.y += 12.0;
                c.text(ui, self.problem, 14.0, URGENT);
            }
            c.y += 24.0;
            ui.fill(c.take(1.0), 0.0, LINE);
            c.y += 24.0;
            ui.label(c.take(30.0), "Sync with a file", Style::new(22.0), TEXT);
            c.y += 8.0;
            c.text(ui, "Save an encrypted file on this device. Move it to your other device, then open it there with the separate sync number. Repeat when you want to sync again.", 14.0, TEXT);
            c.y += 14.0;
            c.text(ui, "Only matching favorites, categories, history and movie positions are merged. Sources, passwords and media stay on the device. No account or server is involved.", 14.0, TEXT);
            c.y += 20.0;
            if ui.button(c.take(44.0), Kind::Filled, Some(icons::LOCK_OUTLINE), "Save encrypted file") {
                app.after("", 0, export);
            }
            c.y += 12.0;
            if ui.button(c.take(44.0), Kind::Outlined, Some(icons::FOLDER_OPEN), "Open sync file") {
                import(app);
            }
            if !self.status.is_empty() {
                c.y += 16.0;
                c.text(ui, &self.status, 14.0, TEXT);
            }
            c.y - all.y + 24.0
        });
    }
}

impl Sharing {
    fn start(&mut self, app: &mut App, ui: &mut Ui, c: &mut Column) {
        let look = FieldLook {
            label: "Server address",
            hint: "https://example.com/tv-sync/",
            keys: Keys::Address,
            ..Default::default()
        };
        if ui
            .field(ui.id("server"), c.take(52.0), &mut self.server, look)
            .is_some()
        {
            self.problem = "";
        }
        c.y += 16.0;
        let server = self.server.text.trim().to_string();
        let on = !server.is_empty();
        if ui.button_if(
            c.take(44.0),
            Kind::Filled,
            Some(icons::ADD),
            "Create a sync number",
            on,
        ) {
            let server = server.clone();
            app.after("", 0, move |app| set_up(app, &server, None));
        }
        c.y += 12.0;
        if ui.button_if(
            c.take(44.0),
            Kind::Outlined,
            Some(icons::PIN_OUTLINED),
            "Use an existing number",
            on,
        ) {
            ask_number(app, "Use", move |app, number| {
                set_up(app, &server, Some(number))
            });
        }
    }

    fn running(&mut self, app: &mut App, ui: &mut Ui, c: &mut Column, sync: &crate::state::Sync) {
        c.text(ui, &format!("Server: {}", sync.server), 14.0, TEXT);
        c.y += 8.0;
        let mut line = c.take(40.0);
        if ui.icon_button(line.cut_right(40.0), icons::COPY, "Copy number") {
            app.outside(Outside::Copy(sync.code.clone()));
        }
        let (icon, tip) = match self.shown {
            true => (icons::VISIBILITY_OFF, "Hide number"),
            false => (icons::VISIBILITY, "Show number"),
        };
        if ui.icon_button(line.cut_right(40.0), icon, tip) {
            self.shown = !self.shown;
            ui.again();
        }
        let title = if self.shown {
            "Sync number"
        } else {
            "Sync number hidden"
        };
        ui.label(line, title, Style::new(14.0), TEXT);
        if self.shown {
            c.text(ui, &grouped(&sync.code), 16.0, TEXT);
        }
        c.y += 8.0;
        match &sync.error {
            Some(e) => c.text(ui, e, 14.0, URGENT),
            None if sync.last > 0 => c.text(ui, &when(sync.last), 14.0, TEXT),
            None => c.text(ui, "Not synced yet.", 14.0, TEXT),
        }
        c.y += 16.0;
        let busy = app.sync.running;
        if ui.button_if(
            c.take(44.0),
            Kind::Filled,
            Some(icons::SYNC),
            "Sync now",
            !busy,
        ) {
            app.sync_now();
        }
        c.y += 12.0;
        if ui.button_if(
            c.take(44.0),
            Kind::Outlined,
            Some(icons::SYNC_DISABLED),
            "Turn off",
            !busy,
        ) {
            turn_off(app);
        }
        if busy {
            ui.busy(c.take(44.0));
        }
    }
}

/// Writes a file whole or not at all, for those who only know its name.
pub fn write(path: &Path, bytes: &[u8]) -> bool {
    path.parent()
        .is_none_or(|p| std::fs::create_dir_all(p).is_ok())
        && replace(path, bytes).is_ok()
}
