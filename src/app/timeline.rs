//! The program guide: channels below each other, six hours side by side.

use std::collections::HashMap;
use std::sync::Arc;

use super::play::Among;
use super::*;
use crate::guide::{Programme, can_catch_up, catch_up, hour, schedule};
use crate::kind::MOVIE;
use crate::state::{Key as Name, Recording, Sort};
use crate::store::{Id as Entry, Item, Query, View};
use crate::util::{local, now};

const ROW: f32 = 88.0;
const HOUR: i64 = 3600;
/// How much is shown at once, in hours.
const SHOWN: i64 = 6;
const WEEK: i64 = 7 * 86_400;
/// How many channels are remembered that are not on screen.
const KNOWN: usize = 200;

pub struct Timeline {
    /// Only the channels of this category.
    group: Option<Name>,
    favorites: bool,
    /// The channel it was opened for comes first.
    first: Option<Item>,
    rows: Arc<Vec<Entry>>,
    /// The library that was listed.
    of: Option<(u32, u32)>,
    known: HashMap<u32, Result<Vec<Programme>, ()>>,
    from: i64,
    /// How far the hours are moved to the left, and how fast they move.
    x: f32,
    speed: f32,
    moved: f64,
    held: Option<f32>,
    /// The channel that is asked about, and when the next one may be.
    asking: Option<u32>,
    next: f64,
    asked: u32,
}

fn this_hour() -> i64 {
    now().div_euclid(HOUR) * HOUR
}

impl Timeline {
    pub fn new(group: Option<Name>, favorites: bool, first: Option<Item>) -> Timeline {
        Timeline {
            group,
            favorites,
            first,
            rows: Default::default(),
            of: None,
            known: HashMap::new(),
            from: this_hour(),
            x: 0.0,
            speed: 0.0,
            moved: 0.0,
            held: None,
            asking: None,
            next: 0.0,
            asked: 0,
        }
    }

    fn look(&mut self, app: &App) {
        let store = &app.store;
        let of = Some((store.generation, store.version));
        if self.of == of {
            return;
        }
        if self.of.map(|o| o.0) != of.map(|o| o.0) {
            // Rows have other numbers now.
            self.known.clear();
            self.asking = None;
            self.asked += 1;
        }
        self.of = of;
        let group = self
            .group
            .as_ref()
            .map(|g| store.find_group(g).unwrap_or(u32::MAX));
        let mut rows = store.list(&Query {
            view: if self.favorites {
                View::Favorites
            } else {
                View::All
            },
            kinds: [true, false, false],
            group,
            text: String::new(),
            words: false,
            sort: Sort::Provider,
            hidden: false,
        });
        rows.retain(|row| matches!(row, Entry::Row(_)));
        if let Some(item) = &self.first {
            // Asked for at a channel: that one, then the others of its source.
            let (first, source) = (store.find_row(&item.key), item.key.source);
            rows.retain(|row| store.is_from(*row, source) && Some(*row) != first);
            rows.splice(0..0, first);
        }
        self.rows = Arc::new(rows);
    }

    fn show(&mut self, from: i64) {
        if (from - now()).abs() <= WEEK {
            (self.from, self.x, self.speed) = (from, 0.0, 0.0);
        }
    }

    /// Asks for the first of these channels that nothing is known of. One at
    /// a time, and never fast: providers mind.
    fn ask(&mut self, app: &App, ui: &mut Ui, seen: &[Entry]) {
        let missing = seen.iter().find_map(|entry| match entry {
            Entry::Row(row) if !self.known.contains_key(row) => Some(*row),
            _ => None,
        });
        let Some(row) = missing.filter(|_| self.asking.is_none() && app.active) else {
            return;
        };
        if ui.now < self.next {
            return ui.wake_at(self.next);
        }
        if self.known.len() > KNOWN {
            self.known.retain(|row, _| seen.contains(&Entry::Row(*row)));
        }
        let place = app.guide_place(row);
        if let Some(guide::Place::Provider(..)) = place {
            self.next = ui.now + 0.5;
        }
        self.asking = Some(row);
        let asked = self.asked;
        work(
            move || place.map_or(Ok(vec![]), |p| schedule(&p).map_err(|_| ())),
            move |app, all| {
                if let Some(page) = app.page::<Timeline>().filter(|p| p.asked == asked) {
                    page.asking = None;
                    page.known.insert(row, all);
                }
            },
        );
    }

    fn open(&self, app: &mut App, item: Item, p: Programme) {
        let settings = &app.store.state.settings;
        let mut buttons = vec!["Close"];
        if LINUX && p.stop > now() {
            buttons.insert(0, "Record this program");
        }
        if settings.catch_up && can_catch_up(&p, item.days, now()) {
            buttons.push("Play catch-up");
        }
        let text = format!("{}\n{} – {}", item.name, hour(p.start), hour(p.stop));
        let dialog = Dialog::new(p.title.clone()).text(text).buttons(&buttons);
        app.ask(
            dialog.then(move |app, answer| match answer.button.map(|b| buttons[b]) {
                Some("Record this program") => app.record_programme(item, &p),
                Some("Play catch-up") => play_archived(app, item, p),
                _ => {}
            }),
        );
    }

    /// Moves the hours sideways with the pointer, a finger or the wheel.
    fn pan(&mut self, ui: &mut Ui, id: Id, most: f32) {
        if let Some(by) = ui.wheel(id) {
            self.x -= by.0;
            self.speed = 0.0;
        }
        if let Some(d) = ui.drag(id) {
            let held = *self.held.get_or_insert(self.x);
            self.x = held - (d.at.0 - d.start.0);
            self.speed = 0.0;
            if d.done {
                self.held = None;
                self.speed = -d.speed.0;
            }
        } else if self.speed.abs() > 20.0 && !ui.holds(id) {
            let passed = (ui.now - self.moved).clamp(0.0, 0.05) as f32;
            self.x += self.speed * passed;
            self.speed *= (-3.0 * passed).exp();
            ui.again_soon();
        }
        self.moved = ui.now;
        self.x = self.x.clamp(0.0, most);
    }
}

fn play_archived(app: &mut App, item: Item, p: Programme) {
    const FAILED: &str = "Catch-up is unavailable for this program";
    let row = app.store.find_row(&item.key);
    let id = match row {
        Some(Entry::Row(row)) => app.store.guide_of(row).1,
        _ => return app.say(FAILED),
    };
    let Some(source) = app.store.source(item.key.source).cloned() else {
        return;
    };
    let name = format!("{} · {}", item.name, p.title);
    let key = Name {
        source: source.id,
        key: String::new(),
    };
    work(
        move || catch_up(&source, id, &p),
        move |app, url| match url {
            Ok(url) => {
                let item = Item {
                    key,
                    name,
                    url,
                    kind: MOVIE,
                    ..Default::default()
                };
                app.play(item.clone(), Among::Items(Arc::new(vec![item])));
            }
            Err(_) => app.say(FAILED),
        },
    );
}

impl Page for Timeline {
    fn pass(&mut self, app: &mut App, ui: &mut Ui, mut r: Rect) {
        self.look(app);
        app.head(ui, &mut r, "Program guide");
        let mut head = rect(r.x, r.y - 56.0, r.w - 8.0, 56.0);
        if ui.icon_button(head.cut_right(48.0), icons::CHEVRON_RIGHT, "Next six hours") {
            self.show(self.from + SHOWN * HOUR);
            ui.again();
        }
        let width = ui.button_width(None, "Now");
        if ui.button(
            head.cut_right(width).center(width, 36.0),
            Kind::Plain,
            None,
            "Now",
        ) {
            self.show(this_hour());
            ui.again();
        }
        if ui.icon_button(
            head.cut_right(48.0),
            icons::CHEVRON_LEFT,
            "Previous six hours",
        ) {
            self.show(self.from - SHOWN * HOUR);
            ui.again();
        }
        let settings = &app.store.state.settings;
        if !(settings.guide && settings.full_guide) {
            return ui.empty(
                r,
                icons::VIEW_TIMELINE,
                "Enable the program guide in Settings",
            );
        }
        if self.rows.is_empty() {
            return ui.empty(r, icons::VIEW_TIMELINE, "No live channels");
        }
        // The names stay where they are; the hours move under them.
        let names = if r.w < 600.0 { 120.0 } else { 180.0 };
        let hours = rect(r.x + names, r.y, r.w - names, r.h);
        let width = (hours.w / SHOWN as f32).max(180.0);
        let area = ui.id("hours");
        self.pan(ui, area, width * SHOWN as f32 - hours.w);
        let at = |time: i64| hours.x - self.x + (time - self.from) as f32 / HOUR as f32 * width;

        let top = r.cut_top(32.0);
        let day = local(self.from);
        let date = format!("{}-{:02}-{:02}", day.year, day.month, day.day);
        ui.label(
            rect(top.x + 12.0, top.y, names - 12.0, top.h),
            &date,
            Style::new(14.0),
            DIM,
        );
        let line = rect(hours.x, top.y, hours.w, top.h);
        ui.clipped(line, |ui| {
            for time in (0..SHOWN).map(|h| self.from + h * HOUR) {
                let place = rect(at(time) + 8.0, top.y, width - 8.0, top.h);
                ui.label(place, &hour(time), Style::new(14.0), DIM);
            }
        });
        ui.fill(rect(r.x, r.y - 1.0, r.w, 1.0), 0.0, LINE);

        let rows = self.rows.clone();
        let row_at = |y: f32| (y / ROW).max(0.0) as usize;
        let list = ui.id("list");
        let mut pressed = None;
        let mut again = None;
        ui.scroll(list, r, rows.len() as f32 * ROW, |ui, all| {
            let hours = rect(hours.x, r.y, hours.w, r.h);
            ui.sense(area, hours, DRAG | SIDEWAYS);
            let seen = row_at(r.y - all.y)..(row_at(r.bottom() - all.y) + 1).min(rows.len());
            for (i, entry) in rows[seen.clone()].iter().enumerate() {
                let Entry::Row(row) = *entry else { continue };
                let y = all.y + (seen.start + i) as f32 * ROW;
                let name = rect(r.x + 12.0, y + 8.0, names - 20.0, ROW - 16.0);
                ui.clipped(name, |ui| {
                    ui.paragraph(name, app.store.name(*entry), Style::new(14.0), TEXT, 3)
                });
                let line = rect(hours.x, y, hours.w, ROW);
                let text = match self.known.get(&row) {
                    None => "Loading…",
                    Some(Err(())) => "Guide unavailable · tap to retry",
                    Some(Ok(all)) if all.is_empty() => "No program data",
                    Some(Ok(all)) => {
                        ui.clipped(line, |ui| {
                            for (n, p) in all.iter().enumerate() {
                                let place = rect(at(p.start), y + 4.0, 0.0, ROW - 8.0);
                                let place = rect(
                                    place.x,
                                    place.y,
                                    (at(p.stop) - place.x - 4.0).max(2.0),
                                    place.h,
                                );
                                if place.right() < hours.x || place.x > hours.right() {
                                    continue;
                                }
                                let id = ui.id(("programme", row, n));
                                if programme(app, ui, id, place, hours.x, p, *entry) {
                                    pressed = Some((*entry, p.clone()));
                                }
                            }
                        });
                        continue;
                    }
                };
                let failed = matches!(self.known.get(&row), Some(Err(())));
                let id = ui.id(("line", row));
                if failed && ui.row(id, line.inset(4.0, 20.0), false).clicked {
                    again = Some(row);
                }
                ui.label_at(line, text, Style::new(14.0), DIM, Align::Center);
            }
            let now = at(now());
            if now >= hours.x && now < hours.right() {
                ui.fill(rect(now, r.y, 2.0, r.h), 0.0, ACCENT);
            }
        });
        if let Some(row) = again {
            self.known.remove(&row);
            ui.again();
        }
        if let Some((entry, p)) = pressed
            && let Some(item) = app.store.item(entry)
        {
            self.open(app, item, p);
            ui.again();
        }
        let offset = ui.offset(list);
        let seen = row_at(offset)..(row_at(offset + r.h) + 1).min(rows.len());
        self.ask(app, ui, &rows[seen]);
        ui.wake_at(ui.now + 60.0);
    }
}

/// Draws one programme; true when it was chosen. Its text stays in view while
/// its beginning is not.
#[allow(clippy::too_many_arguments)]
fn programme(
    app: &App,
    ui: &mut Ui,
    id: Id,
    place: Rect,
    left: f32,
    p: &Programme,
    entry: Entry,
) -> bool {
    let tap = ui.tap(id, place);
    let runs = p.start <= now() && now() < p.stop;
    ui.fill(
        place,
        8.0,
        if tap.over || tap.down {
            0xff333333
        } else if runs {
            0xff2c2c2c
        } else {
            BACK
        },
    );
    let edge = if tap.focused { ACCENT } else { LINE };
    ui.border(place, 8.0, edge, if tap.focused { BORDER } else { 1.0 });
    let times = format!("{} – {}", hour(p.start), hour(p.stop));
    ui.say(place, &format!("{times} {}", p.title));
    let times = if place.w < 130.0 {
        hour(p.start)
    } else {
        times
    };
    let x = place.x.max(left) + 10.0;
    let mut text = rect(x, place.y + 8.0, place.right() - x - 8.0, place.h - 16.0);
    if text.w < 12.0 {
        return tap.clicked;
    }
    let is_recorded = |r: &Recording| {
        r.is_reserved() && r.title == p.title && r.start <= p.start && r.stop >= p.stop
    };
    let item = || app.store.item(entry).map(|i| i.key);
    let mut recordings = app.store.state.recordings.iter().filter(|r| is_recorded(r));
    if recordings.any(|r| Some(&r.key) == item().as_ref()) {
        let dot = rect(text.x, text.y + 4.0, 12.0, 12.0);
        ui.icon(dot, icons::FIBER_MANUAL_RECORD, 12.0, URGENT);
        ui.say(dot, "Scheduled recording");
        text.x += 16.0;
        text.w -= 16.0;
    }
    ui.clipped(place, |ui| {
        let height = ui.paragraph(text, &p.title, Style::new(14.0), TEXT, 2);
        let times_at = rect(text.x, text.y + height + 2.0, text.w, 16.0);
        ui.label(times_at, &times, Style::new(12.0), DIM);
    });
    tap.clicked
}
