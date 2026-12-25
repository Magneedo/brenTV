//! Dialogs: a title, some text, choices and fields, and buttons.

use super::*;

pub enum Part {
    Text(String),
    /// Text as another program wrote it.
    Code(String),
    Head(String),
    /// What a key does.
    Row(&'static str, &'static str),
    /// Answers the dialog when it is chosen.
    Option(String),
    Field(Field, &'static str, Look),
    Switch(String, bool),
    /// Something is being done.
    Busy,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Look {
    Text,
    Address,
    Secret,
    Number,
    /// Digits that nobody else should see.
    Code,
}

/// How a dialog was left: without a button or option if it was closed.
#[derive(Default)]
pub struct Answer {
    pub button: Option<usize>,
    pub option: Option<usize>,
    pub texts: Vec<String>,
    pub switches: Vec<bool>,
}

type Done = Box<dyn FnOnce(&mut App, Answer) + Send>;
type Check = Box<dyn Fn(&Answer) -> Result<(), String> + Send>;

pub struct Dialog {
    title: String,
    parts: Vec<Part>,
    /// The last one is what is meant to happen.
    buttons: Vec<String>,
    width: f32,
    done: Option<Done>,
    check: Option<Check>,
    wrong: String,
    serial: u32,
}

impl Dialog {
    pub fn new(title: impl Into<String>) -> Dialog {
        Dialog {
            title: title.into(),
            parts: vec![],
            buttons: vec!["Close".into()],
            width: 480.0,
            done: None,
            check: None,
            wrong: String::new(),
            serial: 0,
        }
    }

    pub fn part(mut self, part: Part) -> Dialog {
        self.parts.push(part);
        self
    }

    pub fn text(self, text: impl Into<String>) -> Dialog {
        self.part(Part::Text(text.into()))
    }

    pub fn code(self, text: &str) -> Dialog {
        self.part(Part::Code(text.into()))
    }

    pub fn options<T: Into<String>>(mut self, options: impl IntoIterator<Item = T>) -> Dialog {
        self.parts
            .extend(options.into_iter().map(|o| Part::Option(o.into())));
        self
    }

    pub fn field(self, text: &str, label: &'static str, look: Look) -> Dialog {
        self.part(Part::Field(Field::new(text), label, look))
    }

    pub fn switch(self, label: impl Into<String>, on: bool) -> Dialog {
        self.part(Part::Switch(label.into(), on))
    }

    pub fn buttons(mut self, labels: &[&str]) -> Dialog {
        self.buttons = labels.iter().map(|l| l.to_string()).collect();
        self
    }

    /// All buttons but the first work only once this is content.
    pub fn check(
        mut self,
        check: impl Fn(&Answer) -> Result<(), String> + Send + 'static,
    ) -> Dialog {
        self.check = Some(Box::new(check));
        self
    }

    /// Called with the answer, also when the dialog was just closed.
    pub fn then(mut self, done: impl FnOnce(&mut App, Answer) + Send + 'static) -> Dialog {
        self.done = Some(Box::new(done));
        self
    }

    /// Only tells that something is being done.
    pub fn is_busy(&self) -> bool {
        self.parts.iter().any(|p| matches!(p, Part::Busy))
    }

    fn answer(&self) -> Answer {
        let mut answer = Answer::default();
        for part in &self.parts {
            match part {
                Part::Field(f, ..) => answer.texts.push(f.text.clone()),
                Part::Switch(_, on) => answer.switches.push(*on),
                _ => {}
            }
        }
        answer
    }

    /// Draws the inside; tells which option or button was chosen.
    fn draw(&mut self, ui: &mut Ui, r: Rect) -> (f32, Option<usize>, Option<usize>) {
        let (mut option, mut button) = (None, None);
        let mut c = Column::new(r);
        c.y += ui.title(c.rest(), &self.title) + 16.0;
        let mut options = 0;
        let fields = self.parts.iter().enumerate();
        let fields = fields.filter(|p| matches!(p.1, Part::Field(..)));
        let fields: Vec<usize> = fields.map(|p| p.0).collect();
        for (i, part) in self.parts.iter_mut().enumerate() {
            let id = ui.id(("part", i));
            match part {
                Part::Text(text) => {
                    c.text(ui, text, 14.0, DIM);
                    c.y += 14.0;
                }
                Part::Code(text) => {
                    let inside = c.rest().inset(10.0, 0.0);
                    let style = Style {
                        family: MONO,
                        ..Style::new(13.0)
                    };
                    let layout = ui.wrap(text, style, TEXT, inside.w, 200);
                    let height = layout.height.min(200.0);
                    let view = c.take(height + 16.0);
                    ui.fill(view, 8.0, 0xff000000);
                    let view = view.inset(0.0, 8.0);
                    ui.say(view, text);
                    ui.scroll(id, view, layout.height, |ui, r| {
                        ui.draw(&layout, r.x + 10.0, r.y)
                    });
                    c.y += 14.0;
                }
                Part::Head(text) => {
                    c.y += 10.0;
                    ui.label(c.take(24.0), text, Style::new(14.0).bold(), TEXT);
                }
                Part::Row(key, what) => {
                    let mut row = c.rest();
                    let left = rect(row.x, row.y, (row.w * 0.4).min(170.0), 0.0);
                    row.x += left.w + 12.0;
                    row.w -= left.w + 12.0;
                    let a = ui.paragraph(left, key, Style::new(14.0).bold(), TEXT, 9);
                    let b = ui.paragraph(row, what, Style::new(14.0), DIM, 9);
                    c.y += a.max(b) + 4.0;
                }
                Part::Option(text) => {
                    let layout = ui.wrap(text, Style::new(16.0), TEXT, r.w - 16.0, 3);
                    let place = c.take(layout.height + 24.0);
                    if ui.row(id, place, false).clicked {
                        option = Some(options);
                    }
                    ui.say(place, text);
                    ui.draw(&layout, place.x + 8.0, place.y + 12.0);
                    options += 1;
                }
                Part::Field(field, label, look) => {
                    c.y += 4.0;
                    let look = FieldLook {
                        label,
                        secret: matches!(look, Look::Secret | Look::Code),
                        keys: match look {
                            Look::Text => Keys::Text,
                            Look::Number | Look::Code => Keys::Numbers,
                            _ => Keys::Address,
                        },
                        ..Default::default()
                    };
                    let place = c.take(52.0);
                    if ui.field(id, place, field, look) == Some(Typed::Submitted) {
                        match fields.iter().find(|f| **f > i) {
                            Some(next) => ui.focus_on(ui.id(("part", *next))),
                            None => button = Some(self.buttons.len() - 1),
                        }
                    }
                    c.y += 14.0;
                }
                Part::Busy => {
                    ui.busy(c.take(40.0));
                    c.y += 14.0;
                }
                Part::Switch(label, on) => {
                    if ui.switch(id, c.take(52.0), *on, label, "") {
                        *on = !*on;
                        ui.again();
                    }
                }
            }
        }
        if !self.wrong.is_empty() {
            c.text(ui, &self.wrong, 14.0, URGENT);
            c.y += 12.0;
        }
        (c.height(), option, button)
    }

    /// How tall the buttons are when a dialog is this wide inside.
    fn foot(&self, ui: &mut Ui, width: f32) -> f32 {
        let labels = self.buttons.iter();
        let widths: f32 = labels.map(|l| ui.button_width(None, l) + 8.0).sum();
        match self.buttons.len() {
            0 => 0.0,
            _ if widths - 8.0 <= width => 48.0,
            n => n as f32 * 48.0,
        }
    }

    fn draw_buttons(&self, ui: &mut Ui, r: Rect) -> Option<usize> {
        let labels: Vec<&str> = self.buttons.iter().map(|b| &b[..]).collect();
        let mut c = Column::new(r);
        c.y += 8.0;
        if r.h < 50.0 {
            return ui.actions(c.take(40.0), &labels);
        }
        // No room for all side by side.
        let mut button = None;
        for (i, label) in labels.iter().enumerate().rev() {
            let kind = if i + 1 == labels.len() {
                Kind::Filled
            } else {
                Kind::Outlined
            };
            if ui.button(c.take(40.0), kind, None, label) {
                button = Some(i);
            }
            c.y += 8.0;
        }
        button
    }
}

impl App {
    /// Shows the dialog that waits longest.
    pub(super) fn dialog_pass(&mut self, ui: &mut Ui) {
        let Some(mut dialog) = self.dialogs.pop_front() else {
            return;
        };
        let new = dialog.serial == 0;
        if new {
            self.serial += 1;
            dialog.serial = self.serial;
        }
        let (mut option, mut button) = (None, None);
        let id = ui.id(("dialog", dialog.serial));
        let inside = dialog.width.min(ui.window().w - 16.0) - 48.0;
        let foot = dialog.foot(ui, inside);
        let closed = ui.modal(id, dialog.width, foot, |ui, r, bottom| {
            if bottom {
                button = dialog.draw_buttons(ui, r).or(button);
                return 0.0;
            }
            if new {
                let first = |p: &Part| matches!(p, Part::Option(_) | Part::Field(..));
                match dialog.parts.iter().position(first) {
                    Some(i) => ui.focus_on(ui.id(("part", i))),
                    None => {
                        let last = dialog.buttons.last().map_or("", |b| b);
                        ui.focus_on(ui.id(("button", last)));
                    }
                }
            }
            let (height, chosen, pressed) = dialog.draw(ui, r);
            (option, button) = (chosen, pressed.or(button));
            height
        });
        let mut answer = dialog.answer();
        if button.is_some_and(|b| b > 0)
            && let Some(Err(wrong)) = dialog.check.as_ref().map(|c| c(&answer))
        {
            dialog.wrong = wrong;
            button = None;
            ui.again();
        }
        if !closed && option.is_none() && button.is_none() {
            self.dialogs.push_front(dialog);
            return;
        }
        (answer.option, answer.button) = (option, button);
        if let Some(done) = dialog.done {
            done(self, answer);
        }
        ui.again();
    }
}

pub fn shortcuts() -> Dialog {
    let lists = [
        ("/", "Search"),
        ("1–7", "Pages in the visible bottom-bar order"),
        ("Home / End", "Top / bottom of the list"),
        ("Enter", "Play or open"),
        ("F, hold Enter", "Add to or remove from favorites"),
        ("Ctrl+↑ / Ctrl+↓", "Move a favorite earlier / later"),
        ("G", "Program guide"),
        ("R", "Record / stop live TV (Linux)"),
        ("H", "Hide"),
        ("Delete", "Remove from history"),
        ("L", "Local media (Linux)"),
        ("Esc, Backspace", "Back"),
        ("Ctrl+= / Ctrl+-", "Larger / smaller UI"),
        ("Ctrl+0", "Normal UI size"),
        ("?", "This list"),
    ];
    let mpv = [
        ("PgUp / PgDn", "Next / previous channel"),
        ("a / A", "Next / previous feed"),
        ("i", "Stream info, now and next"),
        ("r", "Record / stop; confirm a connection conflict"),
        ("Backspace", "Last channel"),
        ("F1–F9", "Favorites 1–9 in Favorites order"),
        ("Digits, Enter", "Channel number (if turned on)"),
    ];
    let embedded = [
        ("PgUp / PgDn", "Next / previous channel"),
        ("a / A", "Next / previous feed"),
        (
            "Tab, right-click",
            "Open stream, channels, tracks, and info menu",
        ),
        ("i", "Stream info, now and next"),
        ("R", "Record / stop live TV"),
        ("Backspace", "Last channel"),
        ("F1–F9", "Favorites 1–9 in Favorites order"),
        ("Digits, Enter", "Channel number (if turned on)"),
        ("Space, P", "Play / pause"),
        ("← / →", "Back / forward 5 s"),
        ("↑ / ↓, 9 / 0, wheel", "Volume"),
        ("M", "Mute"),
        ("F, double-click", "Fullscreen"),
        ("Z", "Fit picture / fill window"),
        ("Esc", "Close menu, leave fullscreen, close player"),
        ("Q", "Close player"),
    ];
    let mut dialog = Dialog::new("Keyboard shortcuts");
    let sections = [
        ("Lists", &lists[..]),
        ("mpv player", &mpv),
        ("Embedded player", &embedded),
    ];
    for (head, rows) in sections {
        dialog.parts.push(Part::Head(head.into()));
        dialog
            .parts
            .extend(rows.iter().map(|(key, what)| Part::Row(key, what)));
    }
    dialog.parts.push(Part::Head(String::new()));
    dialog
        .text("Settings → Keyboard shortcuts turns off /, 1–7, Home/End, G, H, L, Ctrl+↑/↓ and ?.")
}
