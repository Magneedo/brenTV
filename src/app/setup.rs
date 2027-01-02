//! Adding a source step by step, and choosing which of its categories to
//! import.

use super::settings::{Results, show_results};
use super::*;
use crate::address;
use crate::refresh::fetch_categories;
use crate::state::{Rule, Source};
use crate::ui::Kind as Look;

#[derive(Clone, Copy, PartialEq, PartialOrd)]
enum Step {
    Welcome,
    Kind,
    Name,
    Url,
    Username,
    Password,
    Finish,
}

use Step::*;

const STEPS: [Step; 7] = [Welcome, Kind, Name, Url, Username, Password, Finish];
const SOURCES: [(SourceKind, &str); 3] = [
    (SourceKind::File, "M3U"),
    (SourceKind::Link, "M3U Url"),
    (SourceKind::Xtream, "Xtream"),
];

pub struct Setup {
    /// There is no source yet, and no way back.
    first: bool,
    step: Step,
    kind: SourceKind,
    /// Name, address, user name and password.
    fields: [Field; 4],
    wrong: &'static str,
    /// The source is there, but nothing of it yet: what is asked next.
    saved: Option<u32>,
    asked: bool,
    busy: bool,
    begun: bool,
}

impl Setup {
    pub fn new(first: bool) -> Setup {
        Setup {
            first,
            step: Welcome,
            kind: SourceKind::Xtream,
            fields: Default::default(),
            wrong: "",
            saved: None,
            asked: false,
            busy: false,
            begun: false,
        }
    }

    fn turn(&mut self, ui: &mut Ui, by: isize) {
        let at = STEPS.iter().position(|s| *s == self.step).unwrap_or(0);
        self.step = STEPS[at.saturating_add_signed(by).min(STEPS.len() - 1)];
        self.wrong = "";
        self.begun = false;
        ui.slide(ui.id("steps"), by);
        ui.unfocus();
        ui.again();
    }

    fn next(&mut self, app: &mut App, ui: &mut Ui) {
        let text = |i: usize| self.fields[i].text.trim();
        let field = match self.step {
            Name => 0,
            Url => 1,
            Username => 2,
            Password => 3,
            Finish => return app.go(app.store.state.settings.first_page()),
            _ => return self.turn(ui, 1),
        };
        if text(field).is_empty() {
            self.wrong = "This field cannot be empty";
            return;
        }
        if self.step == Name && app.store.state.sources.iter().any(|s| s.name == text(0)) {
            self.wrong = "Another source has this name";
            return;
        }
        match (self.step, self.kind) {
            (Name, SourceKind::File) => app.pick("Select a playlist", |app, path| {
                #[cfg(target_os = "ios")]
                let path = app.keep_list(path);
                if let Some(page) = app.page::<Setup>() {
                    page.fields[1].set(&path.to_string_lossy());
                    ask_imports(app);
                }
            }),
            (Url, SourceKind::Link) | (Password, _) => ask_imports(app),
            _ => self.turn(ui, 1),
        }
    }

    fn draw(&mut self, app: &mut App, ui: &mut Ui, r: Rect) {
        let kind = |s: &Setup| SOURCES.iter().position(|k| k.0 == s.kind).unwrap_or(2);
        let (title, more) = match self.step {
            Welcome if self.first => ("Welcome to brenTV", "Add a source of channels to begin."),
            Welcome => ("New source", "Add channels from another place."),
            Kind => ("Where do your channels come from?", ""),
            Name => ("Name this source", ""),
            Url => ("Address of your provider", ""),
            Username => ("Your user name", ""),
            Password => ("Your password", ""),
            Finish => ("Ready", "Your source is set up."),
        };
        let field = match self.step {
            Name => Some((0, "Name", icons::LABEL_OUTLINE)),
            Url => Some((1, "URL", icons::LINK)),
            Username => Some((2, "Username", icons::PERSON)),
            Password => Some((3, "Password", icons::PASSWORD)),
            _ => None,
        };
        let height = 120.0 + if self.step == Kind { 3.0 * 68.0 } else { 90.0 };
        let mut c = Column::new(r.center(r.w.min(560.0) - 48.0, height));
        let centered = |ui: &mut Ui, c: &mut Column, text: &str, style: Style| {
            let shape = Shape {
                align: Align::Center,
                ..Shape::new(c.r.w)
            };
            let layout = ui
                .fonts
                .layout(text, &[Run::new(text.len(), style, TEXT)], shape);
            let place = c.take(layout.height + 12.0);
            ui.say(place, text);
            ui.draw(&layout, place.x, place.y);
        };
        centered(ui, &mut c, title, Style::new(28.0).bold());
        if !more.is_empty() {
            centered(ui, &mut c, more, Style::new(20.0));
        }
        c.y += 12.0;
        let begins = !std::mem::replace(&mut self.begun, true);
        if self.step == Kind {
            for (i, (value, name)) in SOURCES.iter().enumerate() {
                let place = c.take(60.0);
                let id = ui.id(("kind", i));
                if begins && i == kind(self) {
                    ui.focus_on(id);
                }
                let tap = ui.tap(id, place);
                let on = self.kind == *value;
                if on {
                    ui.say(place, "Selected");
                }
                ui.fill(
                    place,
                    12.0,
                    if on {
                        ACCENT
                    } else if tap.over {
                        0xff333333
                    } else {
                        CARD
                    },
                );
                if !on {
                    ui.edge(place, 12.0, tap.focused);
                } else if tap.focused {
                    ui.border(place, 12.0, TEXT, BORDER);
                }
                ui.label(place.inset(16.0, 0.0), name, Style::new(16.0), TEXT);
                if tap.clicked && on {
                    self.next(app, ui);
                } else if tap.clicked {
                    self.fields[1].set("");
                    self.kind = *value;
                    ui.again();
                }
                c.y += 8.0;
            }
        }
        if let Some((i, label, icon)) = field {
            let id = ui.id(("field", i));
            if begins {
                ui.focus_on(id);
            }
            let look = FieldLook {
                label,
                icon: Some(icon),
                secret: i == 3,
                keys: if i > 0 { Keys::Address } else { Keys::Text },
                ..Default::default()
            };
            let typed = ui.field(id, c.take(56.0), &mut self.fields[i], look);
            if typed.is_some() {
                self.wrong = "";
            }
            if !self.wrong.is_empty() {
                c.y += 8.0;
                c.text(ui, self.wrong, 14.0, URGENT);
            }
            if typed == Some(Typed::Submitted) {
                self.next(app, ui);
            }
        }
    }
}

/// What to import, once everything about the source is known.
fn ask_imports(app: &mut App) {
    let dialog = Dialog::new("Import media")
        .switch("Live", true)
        .switch("Movies", true)
        .switch("Series", true)
        .buttons(&["Cancel", "Continue"])
        .check(|a| {
            a.switches
                .contains(&true)
                .then_some(())
                .ok_or("Choose at least one".into())
        });
    app.ask(dialog.then(|app, answer| {
        let Some(page) = app.page::<Setup>().filter(|_| answer.button == Some(1)) else {
            return;
        };
        let [name, url, username, password] =
            page.fields.each_ref().map(|f| f.text.trim().to_string());
        let mut source = Source::new(page.kind);
        source.imports = [0, 1, 2].map(|i| answer.switches[i]);
        (source.name, source.url) = (name, url);
        if source.kind == SourceKind::File {
            return save(app, source);
        }
        if !source.url.contains("://") {
            source.url.insert_str(0, "http://");
        }
        source.url = address::typed(&source.url);
        if source.kind == SourceKind::Link {
            return save(app, source);
        }
        (source.username, source.password) = (username, password);
        let after = source.url.splitn(4, '/').nth(3).unwrap_or("");
        if !after.is_empty() {
            return save(app, source);
        }
        let dialog = Dialog::new("Check the address")
            .text("This does not look like the address of an Xtream server. brenTV can correct it.")
            .buttons(&["Keep it", "Correct it"]);
        app.ask(dialog.then(move |app, answer| {
            if answer.button == Some(1)
                && let Some(url) = address::join(&source.url, "/player_api.php")
            {
                source.url = url;
            }
            if answer.button.is_some() {
                save(app, source);
            }
        }));
    }));
}

fn save(app: &mut App, source: Source) {
    let id = app.store.add_source(source);
    if let Some(page) = app.page::<Setup>() {
        (page.saved, page.asked) = (Some(id), false);
    }
}

/// The source is there: its categories can be chosen before anything comes in.
fn ask_import(app: &mut App, id: u32, kind: SourceKind) {
    let text = match kind {
        SourceKind::Xtream => "Choose categories before importing, or import now.",
        _ => {
            "Enter exact category names to filter the first import. Discovered categories are listed after importing."
        }
    };
    let dialog =
        Dialog::new("Source saved")
            .text(text)
            .buttons(&["Cancel", "Choose categories…", "Import"]);
    app.ask(dialog.then(move |app, answer| {
        let source = app.store.source(id).cloned();
        let Some(page) = app.page::<Setup>() else {
            return;
        };
        match (answer.button, source) {
            (Some(1), Some(source)) => {
                page.asked = false;
                app.open(Filters::new(&source, false));
            }
            (Some(2), _) => {
                page.busy = true;
                app.refresh(vec![id], move |app, results| imported(app, id, results));
            }
            _ => {
                page.saved = None;
                app.store.remove_source(id);
            }
        }
    }));
}

fn imported(app: &mut App, id: u32, results: Results) {
    let well = results.iter().any(|r| r.1.error.is_none());
    if !well {
        app.store.remove_source(id);
    }
    show_results(app, results);
    if let Some(page) = app.page::<Setup>() {
        (page.busy, page.saved) = (false, None);
        if well {
            page.step = Finish;
        }
    }
}

impl Page for Setup {
    fn pass(&mut self, app: &mut App, ui: &mut Ui, mut r: Rect) {
        if let Some(id) = self.saved.filter(|_| !self.asked) {
            self.asked = true;
            ask_import(app, id, self.kind);
            ui.again();
        }
        r.cut_bottom(ui.insets[2].max(ui.keyboard));
        if !self.first && app.levels_open() > 1 && self.step == Welcome {
            app.head(ui, &mut r, "");
        }
        let at = STEPS.iter().position(|s| *s == self.step).unwrap_or(0);
        let line = r.cut_top(38.0).inset(24.0, 16.0);
        ui.progress(line, (at + 1) as f32 / STEPS.len() as f32);
        let mut foot = r.cut_bottom(96.0).inset(24.0, 24.0);
        if self.busy {
            ui.busy(r);
            // The field has the focus again if this fails.
            self.begun = false;
            return ui.unfocus();
        }
        let label = match self.step {
            Name if self.kind == SourceKind::File => "Select file",
            Finish => "Finish",
            _ => "Next",
        };
        let id = ui.id("steps");
        ui.moving(id, r, |ui| self.draw(app, ui, r));
        let on = foot.cut_right(ui.button_width(None, label) + 24.0);
        let back = foot.cut_left(ui.button_width(None, "Back") + 24.0);
        let ends = matches!(self.step, Welcome | Finish);
        if ends && ui.focused().is_none() {
            ui.focus_on(ui.id(("button", label)));
        }
        if ui.button(on, Look::Filled, None, label) {
            self.next(app, ui);
        }
        let away = !ui.typing() && ui.pressed(Key::Backspace) || ui.pressed(Key::Escape);
        if !ends && (ui.button(back, Look::Outlined, None, "Back") || away) {
            self.turn(ui, -1);
        } else if away && self.step == Welcome && !self.first {
            app.back();
        }
    }
}

// --- Categories ---

/// Which categories of a source to import.
pub struct Filters {
    source: u32,
    xtream: bool,
    kinds: Vec<usize>,
    tab: usize,
    rules: [Rule; 3],
    field: Field,
    busy: bool,
    /// Ask whether to refresh once it is saved.
    offer: bool,
}

impl Filters {
    pub fn new(source: &Source, offer: bool) -> Filters {
        Filters {
            source: source.id,
            xtream: source.kind == SourceKind::Xtream,
            kinds: (0..3).filter(|k| source.imports[*k]).collect(),
            tab: 0,
            rules: source.rules.clone(),
            field: Field::default(),
            busy: false,
            offer,
        }
    }

    fn load(&mut self, app: &mut App) {
        let Some(source) = app.store.source(self.source).cloned() else {
            return;
        };
        self.busy = true;
        work(
            move || fetch_categories(&source),
            |app, all| {
                let Some(page) = app.page::<Filters>() else {
                    return;
                };
                page.busy = false;
                match all {
                    Ok(all) => {
                        for (rule, categories) in page.rules.iter_mut().zip(all) {
                            if let Some(categories) = categories {
                                rule.update(categories, false);
                            }
                        }
                    }
                    Err(e) => app.trouble(format!("{e:#}")),
                }
            },
        );
    }

    fn save(&mut self, app: &mut App) {
        let id = self.source;
        if let Some(source) = app.store.source_mut(id) {
            source.rules = self.rules.clone();
            app.store.touch();
            if self.offer {
                app.offer_refresh(id);
            }
        }
        app.back();
    }
}

impl Page for Filters {
    fn pass(&mut self, app: &mut App, ui: &mut Ui, mut r: Rect) {
        const ROW: f32 = 60.0;
        app.head(ui, &mut r, "Category filters");
        let width = ui.button_width(None, "Save");
        let save = rect(r.right() - width - 12.0, r.y - 48.0, width, 40.0);
        if ui.button_if(save, Look::Plain, None, "Save", !self.busy) {
            self.save(app);
        }
        let Some(kind) = self.kinds.get(self.tab).copied() else {
            return ui.empty(
                r,
                icons::FILTER_LIST,
                "Enable a media type in the source settings first.",
            );
        };
        r.cut_bottom(ui.insets[2].max(ui.keyboard));
        let mut c = Column::new(middle(r.inset(16.0, 0.0), 900.0));
        let tabs: Vec<(char, &str)> = self
            .kinds
            .iter()
            .map(|k| ('\0', ["Live", "Movies", "Series"][*k]))
            .collect();
        if let Some(i) = ui.segments(c.take(40.0), &tabs, self.tab) {
            self.tab = i;
            ui.set_offset(ui.id("categories"), 0.0);
        }
        c.y += 12.0;
        if self.xtream {
            let place = c.take(40.0);
            let label = "Load from provider";
            let width = ui.button_width(Some(icons::DOWNLOAD), label);
            if self.busy {
                ui.busy(place);
            } else if ui.button(
                place.center(width, 40.0),
                Look::Outlined,
                Some(icons::DOWNLOAD),
                label,
            ) {
                self.load(app);
            }
            c.y += 14.0;
        }
        let look = FieldLook {
            label: "Search categories",
            icon: Some(icons::SEARCH),
            ..Default::default()
        };
        if ui.field(ui.id("query"), c.take(52.0), &mut self.field, look) == Some(Typed::Submitted) {
            ui.unfocus();
        }
        c.y += 10.0;
        let rule = &mut self.rules[kind];
        let modes = [('\0', "Exclude selected"), ('\0', "Only import selected")];
        if let Some(i) = ui.segments(c.take(40.0), &modes, rule.only as usize) {
            rule.only = i == 1;
        }
        c.y += 6.0;
        let mut wrap = Wrap::new(rect(c.r.x, c.y, c.r.w, 0.0), 40.0);
        for (label, on) in [("Select all", true), ("Select none", false)] {
            if wrap.button(ui, Look::Plain, None, label) {
                rule.categories.iter_mut().for_each(|c| c.listed = on);
            }
        }
        if wrap.button(ui, Look::Plain, None, "Add name…") {
            let dialog = Dialog::new("Add category name")
                .field("", "Exact provider category name", dialog::Look::Text)
                .buttons(&["Cancel", "Add"]);
            app.ask(dialog.then(move |app, answer| {
                let Some(page) = app.page::<Filters>().filter(|_| answer.button == Some(1)) else {
                    return;
                };
                let rule = &mut page.rules[kind];
                let old = rule
                    .categories
                    .iter()
                    .filter(|c| c.listed)
                    .map(|c| c.name.clone());
                let all: Vec<String> = old.chain(answer.texts).collect();
                rule.list(rule.only, &all);
            }));
        }
        let list = rect(
            r.x,
            wrap.bottom() + 8.0,
            r.w,
            r.bottom() - wrap.bottom() - 8.0,
        );
        let text = self.field.text.trim().to_lowercase();
        let rule = &mut self.rules[kind];
        let fits = |c: &&mut crate::state::Category| {
            text.is_empty() || c.name.to_lowercase().contains(&text)
        };
        let mut shown: Vec<_> = rule.categories.iter_mut().filter(fits).collect();
        ui.scroll(
            ui.id("categories"),
            list,
            shown.len() as f32 * ROW,
            |ui, all| {
                let all = middle(all.inset(16.0, 0.0), 900.0);
                let from = ((list.y - all.y) / ROW).max(0.0) as usize;
                let rows = (list.h / ROW) as usize + 2;
                for (i, category) in shown
                    .iter_mut()
                    .enumerate()
                    .skip(from.saturating_sub(1))
                    .take(rows + 1)
                {
                    let place = rect(all.x, all.y + i as f32 * ROW, all.w, ROW);
                    let more = match category.count {
                        Some(n) => format!("{n} streams"),
                        None => "Stream count unknown".into(),
                    };
                    if ui.switch(
                        ui.id(("category", i)),
                        place,
                        category.listed,
                        &category.name,
                        &more,
                    ) {
                        category.listed = !category.listed;
                        ui.again();
                    }
                }
            },
        );
    }
}
