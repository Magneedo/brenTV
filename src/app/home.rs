//! Lists: all entries, categories, favorites, the history, and what is in a
//! category or a series.

use std::sync::Arc;

use super::play::Among;
use super::timeline::Timeline;
use super::*;
use crate::kind::{LIVE, MOVIE, SERIES};
use crate::refresh;
use crate::state::{Episode, Key as Name, NO_SEASON, Sort};
use crate::store::{Id as Entry, Query, Show, View, has_words, season_name};
use crate::util::now;

const ROW: f32 = 64.0;
const GAP: f32 = 12.0;
const AMBER: u32 = 0xffffc107;

/// Where a list is.
enum Inside {
    Nothing,
    Group(Name),
    Series(Series),
    Season(Arc<Show>, i64),
}

struct Series {
    name: Name,
    title: String,
    show: Option<Arc<Show>>,
    /// Why it could not be loaded.
    failed: Option<String>,
}

pub struct List {
    place: Place,
    inside: Inside,
    /// It was opened from a category.
    in_group: bool,
    /// Chosen in TV mode.
    pub(super) kinds: Option<[bool; 3]>,
    field: Field,
    /// What is searched for: the field's text, or for a moment an older one.
    text: String,
    words: bool,
    sort: Sort,
    /// Only this kind; among the favorites, 3 for categories.
    only: Option<u8>,
    asked: Option<(Query, u32)>,
    found: Arc<Vec<Entry>>,
    /// The tile that has or gets the keyboard.
    chosen: usize,
    begun: bool,
}

/// What a tile's menu offers.
#[derive(Clone, Copy, PartialEq)]
enum Choice {
    Favorite,
    Earlier,
    Later,
    Record,
    Download,
    Guide,
    Hide,
    Forget,
}

const CHOICES: [Choice; 8] = [
    Choice::Favorite,
    Choice::Earlier,
    Choice::Later,
    Choice::Record,
    Choice::Download,
    Choice::Guide,
    Choice::Hide,
    Choice::Forget,
];

impl List {
    pub fn new(app: &App, place: Place) -> List {
        List {
            place,
            inside: Inside::Nothing,
            in_group: false,
            kinds: None,
            field: Field::default(),
            text: String::new(),
            words: false,
            sort: match place {
                Place::Favorites => Sort::Provider,
                _ => app.store.state.settings.sort,
            },
            only: (place == Place::Favorites).then_some(LIVE),
            asked: None,
            found: Arc::default(),
            chosen: 0,
            begun: false,
        }
    }

    pub fn group(app: &App, group: u32) -> List {
        let name = app.store.group_key(group);
        List {
            inside: Inside::Group(name),
            in_group: true,
            ..List::new(app, Place::All)
        }
    }

    /// The seasons of a series, or the episodes of one.
    fn within(app: &App, inside: Inside, in_group: bool) -> List {
        List {
            inside,
            in_group,
            sort: Sort::Provider,
            ..List::new(app, Place::All)
        }
    }

    fn is_root(&self, place: Place) -> bool {
        self.place == place && matches!(self.inside, Inside::Nothing)
    }

    fn title(&self) -> Option<String> {
        match &self.inside {
            Inside::Nothing => None,
            Inside::Group(name) => Some(name.key.clone()),
            Inside::Series(s) => Some(s.title.clone()),
            Inside::Season(_, season) => Some(season_name(*season)),
        }
    }

    fn query(&self, app: &App) -> Query {
        let kinds = self.kinds.unwrap_or(app.store.state.settings.shows);
        let only = self.only.filter(|_| matches!(self.inside, Inside::Nothing));
        let view = match self.place {
            Place::Categories => View::Categories,
            Place::Favorites if only == Some(3) => View::FavoriteCategories,
            Place::Favorites => View::Favorites,
            Place::History => View::History,
            _ => View::All,
        };
        Query {
            view,
            kinds: match only.filter(|k| *k < 3) {
                Some(only) => [LIVE, MOVIE, SERIES].map(|k| k == only),
                None => kinds,
            },
            group: match &self.inside {
                Inside::Group(name) => Some(app.store.find_group(name).unwrap_or(u32::MAX)),
                _ => None,
            },
            text: self.text.clone(),
            words: self.words,
            sort: self.sort,
            hidden: false,
        }
    }

    /// Brings the list up to date.
    fn look(&mut self, app: &App) {
        let asked = (self.query(app), app.store.version);
        if self.asked.as_ref() == Some(&asked) {
            return;
        }
        let q = &asked.0;
        let text = q.text.to_ascii_lowercase();
        let words: Vec<&[u8]> = match q.words {
            true => text
                .split(' ')
                .filter(|w| !w.is_empty())
                .map(str::as_bytes)
                .collect(),
            false => vec![text.as_bytes()],
        };
        let mut found = match &self.inside {
            Inside::Nothing | Inside::Group(_) => app.store.list(q),
            Inside::Series(Series { show: None, .. }) => vec![],
            Inside::Series(Series {
                show: Some(show), ..
            }) => {
                let seasons = show.seasons().into_iter().enumerate();
                let seasons = seasons.filter(|s| has_words(&season_name(s.1), &words));
                seasons.map(|s| Entry::Season(s.0 as u32)).collect()
            }
            Inside::Season(show, season) => {
                let marks = app.store.state.marks.iter();
                let marks = marks.filter(|m| m.hidden && m.key.source == show.source);
                let hidden: Vec<_> = marks.filter_map(|m| m.episode.as_ref()).collect();
                let hidden =
                    |e: &Episode| hidden.iter().any(|h| (h.series, h.id) == (e.series, e.id));
                let fits = |e: &Episode| e.season == *season && has_words(&e.name, &words);
                let episodes = show.episodes.iter().enumerate();
                let mut all: Vec<_> = episodes.filter(|e| fits(e.1) && !hidden(e.1)).collect();
                all.sort_by(|a, b| (a.1.number, &a.1.name).cmp(&(b.1.number, &b.1.name)));
                all.into_iter().map(|e| Entry::Shown(e.0 as u32)).collect()
            }
        };
        if matches!(self.inside, Inside::Series(_) | Inside::Season(..)) && q.sort == Sort::Down {
            found.reverse();
        }
        self.found = Arc::new(found);
        self.asked = Some(asked);
    }

    fn name(&self, app: &App, entry: Entry) -> String {
        match (&self.inside, entry) {
            (
                Inside::Series(Series {
                    show: Some(show), ..
                }),
                Entry::Season(i),
            ) => season_name(show.seasons().get(i as usize).copied().unwrap_or(NO_SEASON)),
            (Inside::Season(show, _), Entry::Shown(i)) => show.episodes[i as usize].name.clone(),
            _ => app.store.name(entry).into(),
        }
    }

    fn item(&self, app: &App, entry: Entry) -> Option<Item> {
        match (&self.inside, entry) {
            (Inside::Season(show, _), Entry::Shown(i)) => app
                .store
                .episode_item(show.source, show.episodes.get(i as usize)?),
            _ => app.store.item(entry),
        }
    }

    fn is_favorite(&self, app: &App, entry: Entry) -> bool {
        match entry {
            Entry::Shown(_) => {
                let item = self.item(app, entry);
                let mark = item.as_ref().and_then(|i| app.store.mark(&i.key));
                mark.is_some_and(|m| m.favorite > 0)
            }
            _ => app.store.is_favorite(entry),
        }
    }

    /// Starts over with another list.
    fn again(&mut self, ui: &mut Ui) {
        self.text = self.field.text.clone();
        self.chosen = 0;
        let id = ui.id("list");
        ui.set_offset(id, 0.0);
    }

    fn search(&mut self, app: &mut App, ui: &mut Ui, typed: Option<Typed>, first: Id) {
        if typed == Some(Typed::Changed) {
            match app.store.state.settings.search_delay {
                0 => self.again(ui),
                delay => app.after("search", delay as i64, |app| {
                    if let Some(list) = app.top::<List>() {
                        list.text = list.field.text.clone();
                    }
                }),
            }
        }
        if typed == Some(Typed::Submitted) {
            ui.unfocus();
            if LINUX && !self.found.is_empty() {
                ui.focus_on(first);
            }
        }
    }

    /// The field at the top with its buttons.
    fn head(&mut self, app: &mut App, ui: &mut Ui, r: Rect) {
        let settings = &app.store.state.settings;
        let guide = settings.full_guide && settings.guide;
        let history = self.place == Place::History;
        let filled = !self.field.text.is_empty();
        let count = match LINUX {
            true => 2 + guide as i32 + history as i32 + filled as i32,
            false => 1 + filled as i32,
        };
        let id = ui.id("query");
        let look = FieldLook {
            hint: "Search...",
            icon: Some(icons::SEARCH),
            after: count as f32 * 40.0 - 8.0,
            ..Default::default()
        };
        let typed = ui.field(id, r, &mut self.field, look);
        self.search(app, ui, typed, ui.id(("tile", 0usize)));
        let mut room = r.inset(6.0, 0.0);
        let mut button = |ui: &mut Ui, icon, tip| ui.icon_button(room.cut_right(40.0), icon, tip);
        if LINUX {
            if button(ui, icons::SORT, "Sort") {
                self.ask_sort(app);
            }
            let words = if self.words {
                icons::LABEL
            } else {
                icons::LABEL_OUTLINE
            };
            if button(ui, words, "Match all words in any order") {
                self.words = !self.words;
                self.again(ui);
            }
        } else {
            let place = rect(r.right() - 46.0, r.y, 40.0, r.h);
            let menu = ui.id("options");
            if button(ui, icons::MORE_VERT, "List options") {
                let words = if self.words { icons::CHECK } else { '\0' };
                let mut items = vec![('\0', "Sort", 0), (words, "Match all words", 1)];
                if guide {
                    items.push(('\0', "Program guide", 2));
                }
                if history {
                    items.push(('\0', "Clear history", 3));
                }
                let item = |(icon, label, value): (char, &str, usize)| MenuItem {
                    icon,
                    label: label.into(),
                    value,
                };
                ui.menu(menu, place, items.into_iter().map(item).collect(), None);
            }
            match ui.chosen(menu) {
                Some(0) => self.ask_sort(app),
                Some(1) => {
                    self.words = !self.words;
                    self.again(ui);
                }
                Some(2) => self.open_guide(app),
                Some(3) => clear_history(app),
                _ => {}
            }
        }
        if filled && button(ui, icons::CLOSE, "Clear search") {
            self.field.set("");
            self.again(ui);
        }
        if LINUX && history && button(ui, icons::DELETE_SWEEP_OUTLINED, "Clear history") {
            clear_history(app);
        }
        if LINUX && guide && button(ui, icons::VIEW_TIMELINE, "Program guide") {
            self.open_guide(app);
        }
    }

    fn ask_sort(&mut self, app: &mut App) {
        let sorts = [Sort::Up, Sort::Down, Sort::Provider];
        let names = ["Alphabetical ASC", "Alphabetical DESC", "Provider"];
        app.ask(
            Dialog::new("Sort by")
                .options(names)
                .buttons(&[])
                .then(move |app, answer| {
                    if let (Some(i), Some(list)) = (answer.option, app.top::<List>()) {
                        list.sort = sorts[i];
                    }
                }),
        );
    }

    fn open_guide(&mut self, app: &mut App) {
        let group = match &self.inside {
            Inside::Group(group) => Some(group.clone()),
            _ => None,
        };
        app.open(Timeline::new(group, self.is_root(Place::Favorites), None));
        app.tip("recording", |_| {});
    }

    /// Buttons that leave only one kind.
    fn chips(&mut self, ui: &mut Ui, shows: [bool; 3], y: f32, r: Rect) -> f32 {
        let all = [
            ('\0', "All", None),
            ('\0', "Movies", Some(MOVIE)),
            ('\0', "Series", Some(SERIES)),
            ('\0', "Live", Some(LIVE)),
        ];
        let favorites = [
            (icons::LIVE_TV, "Channels", Some(LIVE)),
            (icons::MOVIE, "Movies", Some(MOVIE)),
            (icons::VIDEO_LIBRARY, "Series", Some(SERIES)),
            (icons::FOLDER_SPECIAL, "Categories", Some(3)),
        ];
        let root = self.is_root(Place::All);
        let chips = if root { all } else { favorites };
        let style = Style::new(14.0);
        let width = |ui: &mut Ui, chip: &(char, &str, Option<u8>)| {
            ui.fonts.width(style, chip.1).ceil() + if chip.0 == '\0' { 26.0 } else { 48.0 }
        };
        let widths: Vec<f32> = chips.iter().map(|c| width(ui, c)).collect();
        let room = r.w - 32.0;
        // As many rows as it takes, each in the middle.
        let (mut from, mut y) = (0, y);
        while from < chips.len() {
            let (mut to, mut sum) = (from, -8.0);
            while to < chips.len() && (to == from || sum + 8.0 + widths[to] <= room) {
                sum += 8.0 + widths[to];
                to += 1;
            }
            let mut x = r.x + (r.w - sum) / 2.0;
            for i in from..to {
                let (icon, label, only) = chips[i];
                let place = rect(x, y, widths[i], 36.0);
                x += widths[i] + 8.0;
                let on = !root || only.is_none_or(|k| shows[k as usize]);
                let tap = match on {
                    true => ui.tap(ui.id(("chip", i)), place),
                    false => Tap::default(),
                };
                let chosen = self.only == only;
                if chosen {
                    ui.say(place, "Selected");
                    ui.fill(place, 8.0, ACCENT);
                } else if tap.over || tap.down {
                    ui.fill(place, 8.0, 0x1aeeeeee);
                }
                let edge = match (tap.focused, chosen) {
                    (true, true) => TEXT,
                    (_, true) | (true, _) => ACCENT,
                    _ => LINE,
                };
                ui.border(place, 8.0, edge, BORDER);
                let color = if !on {
                    0x60eeeeee
                } else if chosen {
                    TEXT
                } else {
                    DIM
                };
                let mut inside = place.inset(12.0, 0.0);
                if icon != '\0' {
                    let place = inside.cut_left(22.0);
                    ui.icon(
                        rect(place.x - 2.0, place.y, 18.0, place.h),
                        icon,
                        18.0,
                        color,
                    );
                }
                inside.w += 2.0;
                ui.label(inside, label, style, color);
                if tap.clicked && !chosen {
                    self.only = only;
                    self.again(ui);
                    ui.again();
                }
            }
            from = to;
            y += 36.0 + 8.0;
        }
        y
    }

    fn empty_text(&self) -> &'static str {
        let favorites = self.is_root(Place::Favorites);
        match (self.text.is_empty(), favorites, self.only) {
            (false, true, _) => "No matching favorites",
            (false, false, _) => "No results",
            (true, false, _) => "Nothing here yet",
            (_, _, Some(3)) => {
                "No favorite categories yet. Star a category from Categories to add it here."
            }
            (_, _, Some(MOVIE)) => "No favorite movies yet. Star a movie to add it here.",
            (_, _, Some(SERIES)) => {
                "No favorite series yet. Star a series or episode to add it here."
            }
            _ => "No favorite channels yet. Star a channel to add it here.",
        }
    }

    fn tile(&mut self, app: &mut App, ui: &mut Ui, r: Rect, i: usize, entry: Entry) {
        let id = ui.id(("tile", i));
        let tap = ui.sense(id, r, TAP | FOCUS | LONG);
        let here = tap.focused || LINUX && ui.focused() == Some(id) && ui.is_top();
        if ui.focused() == Some(id) {
            self.chosen = i;
        }
        let seen = ui.sees(r);
        let is_season = matches!(entry, Entry::Season(_));
        let kind = app.store.kind(entry);
        let movie = matches!(kind, Some(MOVIE | SERIES)) && !app.store.is_series(entry);
        let (mut menu, mut aside) = (None, tap.secondary);
        if seen {
            let color = if here { ACCENT } else { LINE };
            if here {
                ui.fill(r, 12.0, ACCENT);
            } else if tap.over || tap.down {
                ui.fill(r, 12.0, 0x12eeeeee);
            }
            ui.border(r, 12.0, color, BORDER);
            let mut inside = r.inset(16.0, 0.0);
            let mut button = |ui: &mut Ui, place: Rect, icon: char, size: f32, tip: &str| {
                let id = ui.id((tip, i));
                let tap = ui.sense(id, place, TAP);
                if tap.over {
                    ui.fill(place.center(32.0, 32.0), 16.0, 0x1aeeeeee);
                }
                ui.icon(place, icon, size, TEXT);
                ui.say(place, tip);
                aside |= tap.secondary;
                tap.clicked
            };
            if self.place == Place::History {
                let place = inside.cut_right(28.0);
                if button(ui, place, icons::CLOSE, 18.0, "Remove from history") {
                    self.act(app, ui, i, entry, Choice::Forget);
                }
            }
            if !is_season {
                let place = inside.cut_right(36.0);
                if button(ui, place, icons::MORE_VERT, 18.0, "Channel options") {
                    menu = Some(rect(place.x, r.y + 12.0, place.w, 40.0));
                }
            }
            let name = self.name(app, entry);
            ui.say(r, &name);
            if self.is_favorite(app, entry) {
                let place = inside.cut_right(24.0);
                ui.icon(place, icons::STAR, 20.0, AMBER);
                ui.say(place, "Favorite");
            }
            let loads = !app.store.state.downloads.is_empty();
            if loads
                && movie
                && self
                    .item(app, entry)
                    .is_some_and(|i| app.offline(&i).is_some())
            {
                let place = inside.cut_right(36.0);
                ui.icon(place, icons::DOWNLOAD_DONE, 20.0, DIM);
                ui.say(place, "Downloaded · Play watches offline");
            } else if (movie || is_season)
                && button(
                    ui,
                    inside.cut_right(36.0),
                    icons::DOWNLOAD_OUTLINED,
                    20.0,
                    "Download",
                )
            {
                self.act(app, ui, i, entry, Choice::Download);
            }
            inside.cut_right(4.0);
            let programme = self.programme(app, entry);
            let style = Style::new(15.0).bold();
            let lines = if programme.is_some() { 1 } else { 2 };
            let layout = ui.wrap(&name, style, TEXT, inside.w, lines);
            let height = layout.height + if programme.is_some() { 18.0 } else { 0.0 };
            let y = r.y + (r.h - height) / 2.0;
            ui.draw(&layout, inside.x, y);
            if let Some((short, long)) = programme {
                let place = rect(inside.x, y + layout.height, inside.w, 18.0);
                let color = if here { TEXT } else { DIM };
                let quiet = std::mem::take(&mut ui.listen);
                ui.label(place, &short, Style::new(12.0), color);
                ui.listen = quiet;
                ui.say(r, &long);
            }
        }
        if aside {
            let at = ui.pointer.unwrap_or((r.x, r.y));
            menu = Some(rect(at.0, at.1, 0.0, 0.0));
        } else if here && ui.pressed(Key::Menu) {
            menu = Some(r);
        }
        if let Some(at) = menu {
            self.show_menu(app, ui, at, i, entry);
        }
        if let Some(choice) = ui.chosen(ui.id(("menu", i))) {
            self.act(app, ui, i, entry, CHOICES[choice]);
        }
        if tap.held && !is_season {
            self.act(app, ui, i, entry, Choice::Favorite);
        } else if tap.clicked {
            self.chosen = i;
            self.enter(app, ui, entry);
        } else if here {
            self.tile_keys(app, ui, i, entry);
        }
    }

    /// The line about a channel's programme, if it is on screen.
    fn programme(&self, app: &mut App, entry: Entry) -> Option<(String, String)> {
        let settings = &app.store.state.settings;
        let Entry::Row(row) = entry else { return None };
        if !(settings.guide && settings.guide_tiles && app.store.kind(entry) == Some(LIVE)) {
            return None;
        }
        app.look_at(row)
    }

    fn choices(&self, app: &App, entry: Entry) -> Vec<Choice> {
        let settings = &app.store.state.settings;
        let kind = app.store.kind(entry);
        let live = kind == Some(LIVE);
        let playable = kind.is_some() && !app.store.is_series(entry);
        let fits = |c: &Choice| match c {
            Choice::Favorite | Choice::Hide => !matches!(entry, Entry::Season(_)),
            Choice::Earlier | Choice::Later => {
                self.is_root(Place::Favorites) && self.sort == Sort::Provider
            }
            Choice::Record => LINUX && live,
            Choice::Download => playable && !live || matches!(entry, Entry::Season(_)),
            Choice::Guide => live && settings.guide && settings.full_guide,
            Choice::Forget => self.place == Place::History,
        };
        CHOICES.into_iter().filter(fits).collect()
    }

    fn show_menu(&mut self, app: &App, ui: &mut Ui, at: Rect, i: usize, entry: Entry) {
        let favorite = self.is_favorite(app, entry);
        let label = |c: Choice| match c {
            Choice::Favorite if favorite => "Remove from favorites (F)",
            Choice::Favorite => "Add to favorites (F)",
            Choice::Earlier => "Move earlier (Ctrl+↑)",
            Choice::Later => "Move later (Ctrl+↓)",
            Choice::Record => "Record now (R)",
            Choice::Download if matches!(entry, Entry::Season(_)) => "Download season",
            Choice::Download => "Download video",
            Choice::Guide => "Program guide (G)",
            Choice::Hide => "Hide (H)",
            Choice::Forget => "Remove from history (Delete)",
        };
        let item = |c: Choice| MenuItem {
            icon: '\0',
            label: match LINUX {
                true => label(c).into(),
                false => label(c).split(" (").next().unwrap_or("").into(),
            },
            value: CHOICES.iter().position(|own| *own == c).unwrap_or(0),
        };
        // The row may have cut the name.
        let mut items = vec![MenuItem {
            icon: '\0',
            label: self.name(app, entry),
            value: HEAD,
        }];
        items.extend(self.choices(app, entry).into_iter().map(item));
        ui.menu(ui.id(("menu", i)), at, items, None);
    }

    fn tile_keys(&mut self, app: &mut App, ui: &mut Ui, i: usize, entry: Entry) {
        if ui.repeat {
            return;
        }
        let choices = self.choices(app, entry);
        let mut pressed = None;
        if app.store.state.settings.shortcuts {
            let back = ui.ctrl(Key::Up) || ui.ctrl(Key::Left);
            let on = ui.ctrl(Key::Down) || ui.ctrl(Key::Right);
            pressed = match () {
                _ if back => Some(Choice::Earlier),
                _ if on => Some(Choice::Later),
                _ if ui.pressed(Key::Char('r')) => Some(Choice::Record),
                _ if ui.pressed(Key::Char('h')) => Some(Choice::Hide),
                _ if ui.pressed(Key::Char('g')) => Some(Choice::Guide),
                _ => None,
            };
        }
        if ui.pressed(Key::Char('f')) {
            pressed = Some(Choice::Favorite);
        } else if ui.pressed(Key::Delete) {
            pressed = Some(Choice::Forget);
        }
        if let Some(choice) = pressed.filter(|c| choices.contains(c)) {
            self.act(app, ui, i, entry, choice);
        }
    }

    fn act(&mut self, app: &mut App, ui: &mut Ui, i: usize, entry: Entry, choice: Choice) {
        ui.again();
        let group = match entry {
            Entry::Group(group) => Some(group),
            _ => None,
        };
        let item = self.item(app, entry);
        match choice {
            Choice::Favorite => {
                let on = !self.is_favorite(app, entry);
                match (group, &item) {
                    (Some(group), _) => app.store.set_favorite_group(group, on),
                    (_, Some(item)) => app.store.set_favorite(item, on),
                    _ => return,
                }
                let text = if on {
                    "Added to favorites"
                } else {
                    "Removed from favorites"
                };
                app.say_for(text, 0.8);
            }
            Choice::Earlier | Choice::Later => {
                let to = if choice == Choice::Later {
                    i + 1
                } else {
                    i.wrapping_sub(1)
                };
                if let Some(other) = self.found.get(to) {
                    app.store.swap_favorites(entry, *other);
                    ui.focus_on(ui.id(("tile", to)));
                }
            }
            Choice::Hide => {
                match (group, &item) {
                    (Some(group), _) => app.store.hide_group(group, true),
                    (_, Some(item)) => app.store.hide(item, true),
                    _ => return,
                }
                let text = "Hidden · restore from Settings → Hidden items";
                let name = group.map(|g| app.store.group_key(g));
                app.offer(text, "Undo", move |app| match (name, item) {
                    (Some(name), _) => {
                        if let Some(group) = app.store.find_group(&name) {
                            app.store.hide_group(group, false);
                        }
                    }
                    (_, Some(item)) => app.store.hide(&item, false),
                    _ => {}
                });
            }
            Choice::Forget => {
                if let Some(item) = item {
                    app.store.forget_watched(&item);
                    app.say_for("Removed from history", 0.8);
                }
            }
            Choice::Guide => {
                app.open(Timeline::new(None, false, item));
                app.tip("recording", |_| {});
            }
            Choice::Record => {
                if let Some(item) = item {
                    app.toggle_record(item);
                }
            }
            Choice::Download => match (&self.inside, entry, item) {
                (
                    Inside::Series(Series {
                        show: Some(show), ..
                    }),
                    Entry::Season(i),
                    _,
                ) => {
                    if let Some(season) = show.seasons().get(i as usize) {
                        app.download_season(show.clone(), *season);
                    }
                }
                (_, _, Some(item)) => app.download(&item),
                _ => {}
            },
        }
    }

    /// Opens or plays an entry.
    fn enter(&mut self, app: &mut App, ui: &mut Ui, entry: Entry) {
        ui.again();
        let season = |show: &Arc<Show>, i: u32| show.seasons().get(i as usize).copied();
        match (&self.inside, entry) {
            (_, Entry::Group(group)) => {
                let list = List::group(app, group);
                app.open(List {
                    kinds: self.kinds,
                    ..list
                });
            }
            (
                Inside::Series(Series {
                    show: Some(show), ..
                }),
                Entry::Season(i),
            ) => {
                if let Some(season) = season(show, i) {
                    let inside = Inside::Season(show.clone(), season);
                    app.open(List::within(app, inside, self.in_group));
                }
            }
            _ if app.store.is_series(entry) => {
                if let Some(item) = self.item(app, entry) {
                    open_series(app, item, self.in_group);
                }
            }
            _ => {
                let Some(item) = self.item(app, entry) else {
                    return;
                };
                let among = match &self.inside {
                    Inside::Season(show, _) => {
                        let shown = self.found.iter().filter_map(|e| match e {
                            Entry::Shown(i) => app
                                .store
                                .episode_item(show.source, &show.episodes[*i as usize]),
                            _ => None,
                        });
                        Among::Items(Arc::new(shown.collect()))
                    }
                    _ => Among::rows(&app.store, self.query(app), self.found.clone()),
                };
                app.play(item, among);
            }
        }
    }
}

fn series_number(name: &Name) -> Option<i64> {
    name.key.split(':').nth(1)?.parse().ok()
}

/// Opens a series, with the episodes known from last time if the provider's
/// lists are not newer.
fn open_series(app: &mut App, item: Item, in_group: bool) {
    let show = series_number(&item.key).and_then(|n| app.store.show(item.key.source, n));
    let mut series = Series {
        name: item.key,
        title: item.name,
        show: None,
        failed: None,
    };
    let updated = app
        .store
        .source(series.name.source)
        .map_or(0, |s| s.updated);
    match show {
        Some(show) if show.fetched >= updated => series.show = Some(Arc::new(show)),
        old => fetch_series(app, &series, old),
    }
    app.open(List::within(app, Inside::Series(series), in_group));
}

fn fetch_series(app: &App, series: &Series, old: Option<Show>) {
    let Some(source) = app.store.source(series.name.source).cloned() else {
        return;
    };
    let Some(number) = series_number(&series.name) else {
        return;
    };
    let (name, title) = (series.name.clone(), series.title.clone());
    let known = old.clone();
    work(
        move || {
            let result = refresh::show(&source, number, &title, old);
            (source, result)
        },
        move |app, (source, result)| {
            let same = app
                .store
                .source(source.id)
                .is_some_and(|s| s.asks_like(&source));
            let result = match result {
                Ok(_) if !same => {
                    Err("The source changed while this series loaded. Try again.".into())
                }
                Ok(mut show) => {
                    // Asked before the lists that are there now.
                    show.fetched = show.fetched.max(now());
                    if let Err(e) = app.store.save_show(&show) {
                        app.trouble(format!("Could not save the episodes: {e}"));
                    }
                    Ok(show)
                }
                Err(e) => Err(format!("{e:#}")),
            };
            let open = app.levels.iter_mut().rev().find_map(|level| {
                let page: &mut dyn Any = level.page.as_mut()?.as_mut();
                match page.downcast_mut::<List>() {
                    Some(List {
                        inside: Inside::Series(s),
                        asked,
                        ..
                    }) if s.name == name => {
                        *asked = None;
                        Some(s)
                    }
                    _ => None,
                }
            });
            let Some(series) = open else { return };
            match result {
                Ok(show) => series.show = Some(Arc::new(show)),
                Err(text) => {
                    series.show = known.map(Arc::new);
                    if series.show.is_none() {
                        series.failed = Some(text.clone());
                    }
                    app.trouble(text);
                }
            }
        },
    );
}

fn clear_history(app: &mut App) {
    let dialog = Dialog::new("Clear history?")
        .text("Remove all viewing history? Favorites and saved playback positions will be kept.")
        .buttons(&["Cancel", "Clear history"]);
    app.ask(dialog.then(|app, answer| {
        if answer.button == Some(1) {
            app.store.clear_history();
        }
    }));
}

impl Page for List {
    fn place(&self) -> Option<Place> {
        Some(match self.in_group {
            true => Place::Categories,
            false => self.place,
        })
    }

    fn pass(&mut self, app: &mut App, ui: &mut Ui, mut r: Rect) {
        if let Some(title) = self.title() {
            app.head(ui, &mut r, &title);
        }
        self.look(app);
        let settings = &app.store.state.settings;
        let (shows, shortcuts) = (self.kinds.unwrap_or(settings.shows), settings.shortcuts);
        let tv = settings.tv;
        let id = ui.id("list");
        if !self.begun {
            self.begun = true;
            if LINUX {
                ui.focus_on(ui.id(("tile", 0usize)));
            }
            if self
                .found
                .iter()
                .any(|e| matches!(app.store.kind(*e), Some(MOVIE | SERIES)))
            {
                app.tip("offline", |_| {});
            }
        }
        let chips = self.is_root(Place::All) || self.is_root(Place::Favorites);
        let columns = ((r.w / 300.0) as usize).clamp(1, 4);
        let rows = self.found.len().div_ceil(columns);
        let head = ui.id("head");
        let top = ui.known_height(head, 88.0 + if chips { 44.0 } else { 0.0 });
        let height = top + 5.0 + rows as f32 * (ROW + GAP) - GAP + 10.0;
        let height = if rows == 0 { top + 100.0 } else { height };
        ui.scroll(id, r, height, |ui, all| {
            self.head(
                app,
                ui,
                rect(all.x + 16.0, all.y + 16.0, all.w - 32.0, 56.0),
            );
            let mut y = 88.0;
            if chips {
                y = self.chips(ui, shows, all.y + y, all) - all.y;
            }
            ui.set_height(head, y);
            if self.found.is_empty() {
                let place = rect(all.x + 24.0, all.y + y + 16.0, all.w - 48.0, 60.0);
                match &self.inside {
                    Inside::Series(Series {
                        show: None,
                        failed: None,
                        ..
                    }) => ui.busy(place),
                    Inside::Series(Series {
                        failed: Some(text), ..
                    }) => {
                        ui.empty(place.inset(0.0, -20.0), icons::ERROR_OUTLINE, text);
                    }
                    _ => {
                        let text = self.empty_text();
                        ui.say(place, text);
                        let shape = Shape {
                            align: Align::Center,
                            ..Shape::new(place.w)
                        };
                        let run = Run::new(text.len(), Style::new(14.0), TEXT);
                        let layout = ui.fonts.layout(text, &[run], shape);
                        ui.draw(&layout, place.x, place.y);
                    }
                }
            }
            // The rows on screen, and one more on each side for the keyboard.
            let from = all.y + y + 5.0;
            let width = (all.w - 20.0 - GAP * (columns - 1) as f32) / columns as f32;
            let row_at = |y: f32| ((y - from) / (ROW + GAP)).floor().max(0.0) as usize;
            let first = row_at(r.y).saturating_sub(1);
            let last = (row_at(r.bottom()) + 2).min(rows);
            let found = self.found.clone();
            for i in first * columns..(last * columns).min(found.len()) {
                let place = rect(
                    all.x + 10.0 + (i % columns) as f32 * (width + GAP),
                    from + (i / columns) as f32 * (ROW + GAP),
                    width,
                    ROW,
                );
                self.tile(app, ui, place, i, found[i]);
            }
        });
        if !tv && ui.offset(id) > 200.0 {
            let place = rect(r.right() - 72.0, r.bottom() - 72.0, 56.0, 56.0);
            let tap = ui.sense(ui.id("top"), place, TAP);
            ui.fill(place, 28.0, ACCENT);
            if tap.over || tap.down {
                ui.fill(place, 28.0, 0x1aeeeeee);
            }
            ui.icon(place, icons::ARROW_UPWARD, 24.0, TEXT);
            ui.say(place, "Back to the top");
            if tap.clicked {
                ui.glide_to(id, 0.0);
            }
        }
        if ui.typing() {
            if ui.pressed(Key::Escape) {
                ui.unfocus();
                if LINUX && !self.found.is_empty() {
                    ui.focus_on(ui.id(("tile", 0usize)));
                }
            }
        } else if shortcuts && ui.pressed(Key::Char('/')) {
            ui.focus_on(ui.id("query"));
            ui.set_offset(id, 0.0);
        }
    }
}
