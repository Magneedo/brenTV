//! The person's own videos and music: a folder, and what is in it.

use std::path::PathBuf;
use std::sync::Arc;

use super::play::file_item;
use super::*;
use crate::media;

const ENDS: [&str; 30] = [
    "mp4", "mkv", "webm", "mov", "avi", "m4v", "mpeg", "mpg", "ts", "m2ts", "mts", "vob", "ogv",
    "ogm", "wmv", "flv", "3gp", "mp3", "m4a", "aac", "flac", "ogg", "oga", "opus", "wav", "aiff",
    "aif", "wma", "ape", "alac",
];

const ROW: f32 = 48.0;

fn home() -> PathBuf {
    std::env::var_os("HOME").map_or("/".into(), PathBuf::from)
}

struct Found {
    path: PathBuf,
    name: String,
    folder: bool,
}

type Picked = Box<dyn FnOnce(&mut App, PathBuf) + Send>;

pub struct Files {
    /// What for, and what to do with the file, when one is to be chosen.
    pick: Option<(&'static str, Picked)>,
    root: PathBuf,
    folder: PathBuf,
    found: Option<Result<Vec<Found>, ()>>,
    /// The folder that was left, for the keyboard.
    from: Option<PathBuf>,
    /// Which answer is the newest.
    asked: u32,
    pub stale: bool,
    focus: bool,
}

/// Folders and playable files, in the order of a file browser. Names stay as
/// they are listed, so the way up from a linked folder leads back.
fn look(folder: &Path, any: bool) -> Result<Vec<Found>, ()> {
    let mut all = vec![];
    for entry in std::fs::read_dir(folder).map_err(|_| ())?.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = entry.path();
        let Ok(kind) = std::fs::metadata(&path) else {
            continue;
        };
        let end = name.rsplit_once('.').map(|n| n.1.to_ascii_lowercase());
        let plays = kind.is_file() && (any || end.is_some_and(|e| ENDS.contains(&&e[..])));
        if (any || !name.starts_with('.')) && (kind.is_dir() || plays) {
            let name = name.replace(['\r', '\n', '\t'], " ");
            all.push(Found {
                path,
                name,
                folder: kind.is_dir(),
            });
        }
    }
    let hidden = |f: &Found| f.name.starts_with('.');
    all.sort_by_cached_key(|f| (hidden(f), !f.folder, f.name.to_lowercase(), f.name.clone()));
    Ok(all)
}

impl Files {
    pub fn new() -> Files {
        let root = PathBuf::from(media::videos());
        Files {
            pick: None,
            folder: root.clone(),
            root,
            found: None,
            from: None,
            asked: 0,
            stale: true,
            focus: true,
        }
    }

    /// Has the person choose a file of any kind.
    #[cfg(not(target_os = "ios"))]
    pub fn picker(
        title: &'static str,
        act: impl FnOnce(&mut App, PathBuf) + Send + 'static,
    ) -> Files {
        Files {
            pick: Some((title, Box::new(act))),
            folder: home(),
            root: "/".into(),
            ..Files::new()
        }
    }

    fn look(&mut self) {
        self.stale = false;
        self.asked += 1;
        let (asked, folder, any) = (self.asked, self.folder.clone(), self.pick.is_some());
        work(
            move || look(&folder, any),
            move |app, found| {
                if let Some(page) = app.page::<Files>().filter(|p| p.asked == asked) {
                    page.found = Some(found);
                }
            },
        );
    }

    fn enter(&mut self, folder: PathBuf, from: Option<PathBuf>) {
        (self.folder, self.from, self.found) = (folder, from, None);
        (self.stale, self.focus) = (true, true);
    }

    fn up(&mut self) {
        if let Some(parent) = self.folder.parent().map(Path::to_path_buf) {
            let from = std::mem::take(&mut self.folder);
            self.enter(parent, Some(from));
        }
    }

    fn play(&mut self, app: &mut App, found: &[Found], path: &Path) {
        if let Some((_, act)) = self.pick.take() {
            app.back();
            return act(app, path.into());
        }
        if std::fs::File::open(path).is_err() {
            return app.say("Could not open this media file. It may have moved or access changed.");
        }
        #[cfg(target_os = "ios")]
        let ready = app.playable(path);
        #[cfg(not(target_os = "ios"))]
        let ready = Some(path.to_path_buf());
        let Some(path) = ready else { return };
        let files = found
            .iter()
            .filter(|f| !f.folder)
            .map(|f| file_item(&f.path));
        app.play_file(&path, Arc::new(files.collect()));
    }
}

impl Page for Files {
    fn place(&self) -> Option<Place> {
        self.pick.is_none().then_some(Place::Downloads)
    }

    fn pass(&mut self, app: &mut App, ui: &mut Ui, mut r: Rect) {
        if self.stale {
            self.look();
        }
        let at_root = self.folder == self.root;
        let mut top = r.cut_top(56.0);
        let mut up = false;
        let refresh = ui.button_width(Some(icons::REFRESH), "Refresh");
        let place = top.cut_right(refresh + 12.0);
        let place = rect(place.x, place.y + 10.0, refresh, 36.0);
        if ui.button(place, Kind::Plain, Some(icons::REFRESH), "Refresh") {
            self.found = None;
            self.stale = true;
            ui.again();
        }
        if self.pick.is_some() {
            let width = ui.button_width(None, "Cancel");
            let place = top.cut_right(width).center(width, 36.0);
            if ui.button(place, Kind::Plain, None, "Cancel") {
                app.back();
            }
        }
        if at_root {
            top.cut_left(16.0);
        } else {
            up |= ui.icon_button(top.cut_left(56.0), icons::ARROW_BACK, "Back");
        }
        let (title, name, start) = match &self.pick {
            Some((title, _)) => (*title, "Home", home()),
            None => (
                "Media",
                if LINUX { "Videos" } else { NAME },
                self.root.clone(),
            ),
        };
        ui.label(top, title, Style::new(22.0), TEXT);
        let mut line = r.cut_top(48.0).inset(12.0, 6.0);
        let width = ui.button_width(None, name);
        if ui.button_if(
            line.cut_left(width),
            Kind::Plain,
            None,
            name,
            self.folder != start,
        ) {
            let from = self.folder.clone();
            self.enter(start, Some(from));
            ui.again();
        }
        if !at_root {
            let width = ui.button_width(Some(icons::ARROW_UPWARD), "Up");
            up |= ui.button(
                line.cut_right(width),
                Kind::Plain,
                Some(icons::ARROW_UPWARD),
                "Up",
            );
            let rest = self.folder.strip_prefix(&self.root).unwrap_or(&self.folder);
            let text = format!(
                "/{}",
                rest.to_string_lossy().replace(['\r', '\n', '\t'], " ")
            );
            ui.label(line, &text, Style::new(14.0), DIM);
        }
        if !ui.typing() {
            let back = ui.pressed(Key::Escape) || ui.pressed(Key::Backspace);
            up |= back && !at_root && self.pick.is_none();
            if self.pick.is_some() {
                if back {
                    app.back();
                }
            } else if back && at_root {
                let pages = app.store.state.settings.pages();
                let first = pages
                    .iter()
                    .find(|p| !matches!(p, Place::Downloads | Place::Settings));
                app.go(first.copied().unwrap_or(Place::All));
            }
        }
        let found = self.found.take();
        match &found {
            None => ui.busy(r),
            Some(Err(())) => {
                let text =
                    "This folder could not be read. Check that it exists and that you have access.";
                ui.empty(rect(r.x, r.y, r.w, r.h - 60.0), icons::ERROR_OUTLINE, text);
                let width = ui.button_width(None, "Retry");
                let place = rect(r.x, r.y + r.h / 2.0 + 50.0, r.w, 36.0).center(width, 36.0);
                self.stale |= ui.button(place, Kind::Outlined, None, "Retry");
            }
            Some(Ok(all)) if all.is_empty() && self.pick.is_some() => {
                ui.empty(r, icons::FOLDER_OPEN, "This folder is empty.");
            }
            Some(Ok(all)) if all.is_empty() => {
                let text = "No media here yet.\nAdd videos or music to this folder, then refresh.";
                ui.empty(r, icons::VIDEO_LIBRARY, text);
            }
            Some(Ok(all)) => {
                let id = ui.id(("files", &self.folder));
                if std::mem::take(&mut self.focus) && LINUX {
                    let own = self.from.as_ref();
                    let first = all.iter().position(|f| Some(&f.path) == own).unwrap_or(0);
                    ui.focus_on(ui.id(("file", first)));
                    ui.set_offset(id, first as f32 * ROW - r.h / 2.0);
                }
                let height = all.len() as f32 * ROW + 12.0;
                let mut chosen = None;
                ui.scroll(id, r, height, |ui, view| {
                    let first = ((r.y - view.y) / ROW).max(1.0) as usize - 1;
                    let count = (r.h / ROW) as usize + 4;
                    for (i, f) in all.iter().enumerate().skip(first).take(count) {
                        let place = rect(view.x + 8.0, view.y + i as f32 * ROW, view.w - 16.0, ROW);
                        let tap = ui.row(ui.id(("file", i)), place, false);
                        let mut inside = place.inset(12.0, 0.0);
                        let icon = match self.pick {
                            _ if f.folder => icons::FOLDER_OUTLINED,
                            Some(_) => icons::INSERT_DRIVE_FILE,
                            None => icons::PLAY_CIRCLE_OUTLINE,
                        };
                        let left = inside.cut_left(40.0);
                        ui.icon(rect(left.x, left.y, 24.0, left.h), icon, 24.0, DIM);
                        if f.folder {
                            ui.icon(inside.cut_right(28.0), icons::CHEVRON_RIGHT, 24.0, DIM);
                        }
                        ui.label(inside, &f.name, Style::new(15.0), TEXT);
                        if tap.clicked {
                            chosen = Some(i);
                        }
                    }
                });
                match chosen.map(|i| &all[i]) {
                    Some(f) if f.folder => {
                        self.enter(f.path.clone(), None);
                        return ui.again();
                    }
                    Some(f) => self.play(app, all, &f.path),
                    None => {}
                }
            }
        }
        if up {
            self.up();
            return ui.again();
        }
        if !self.stale {
            self.found = found;
        }
    }
}
