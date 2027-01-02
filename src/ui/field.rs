//! Text fields.

use super::*;

#[derive(Default, Clone)]
pub struct Field {
    pub text: String,
    /// Byte offsets; what lies between them is selected.
    cursor: usize,
    anchor: usize,
    offset: f32,
    /// A secret that the person wants to read.
    open: bool,
    past: Vec<(String, usize)>,
}

#[derive(Default, Clone, Copy)]
pub struct FieldLook<'a> {
    pub label: &'a str,
    pub hint: &'a str,
    pub icon: Option<char>,
    pub secret: bool,
    pub keys: Keys,
    /// Room at the right for something else.
    pub after: f32,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Typed {
    Changed,
    Submitted,
}

const DOT: &str = "•";

impl Field {
    pub fn new(text: impl Into<String>) -> Field {
        let text = text.into();
        Field {
            cursor: text.len(),
            anchor: text.len(),
            text,
            ..Default::default()
        }
    }

    pub fn set(&mut self, text: &str) {
        *self = Field {
            open: self.open,
            ..Field::new(text)
        };
    }

    pub fn select_all(&mut self) {
        (self.anchor, self.cursor) = (0, self.text.len());
    }

    fn selected(&self) -> std::ops::Range<usize> {
        self.cursor.min(self.anchor)..self.cursor.max(self.anchor)
    }

    fn insert(&mut self, text: &str) {
        if self.past.len() >= 100 {
            self.past.remove(0);
        }
        self.past.push((self.text.clone(), self.cursor));
        let range = self.selected();
        self.text.replace_range(range.clone(), text);
        self.cursor = range.start + text.len();
        self.anchor = self.cursor;
    }

    fn step(&self, back: bool, words: bool) -> usize {
        let at = self.cursor;
        let class = |c: char| c.is_alphanumeric() as u8 + 2 * c.is_whitespace() as u8;
        if back {
            let before = &self.text[..at];
            if !words {
                return before.char_indices().next_back().map_or(0, |c| c.0);
            }
            let trimmed = before.trim_end();
            let Some(kind) = trimmed.chars().next_back().map(class) else {
                return 0;
            };
            trimmed.trim_end_matches(|c| class(c) == kind).len()
        } else {
            let after = &self.text[at..];
            if !words {
                return at + after.chars().next().map_or(0, char::len_utf8);
            }
            let Some(kind) = after.chars().next().map(class) else {
                return at;
            };
            let rest = after.trim_start_matches(|c| class(c) == kind);
            self.text.len() - rest.trim_start().len()
        }
    }

    fn word_at(&self, at: usize) -> std::ops::Range<usize> {
        let letter = |c: char| c.is_alphanumeric() || c == '\'' || c == '_';
        let from = self.text[..at].trim_end_matches(letter).len();
        let to = self.text.len() - self.text[at..].trim_start_matches(letter).len();
        from..to
    }

    fn remove(&mut self, to: usize) {
        if self.selected().is_empty() {
            self.anchor = to;
        }
        if !self.selected().is_empty() {
            self.insert("");
        }
    }
}

impl Ui {
    /// A text field. Tells when its text was changed or confirmed.
    pub fn field(&mut self, id: Id, r: Rect, f: &mut Field, mut look: FieldLook) -> Option<Typed> {
        f.cursor = f.cursor.min(f.text.len());
        f.anchor = f.anchor.min(f.text.len());
        let tap = self.sense(id, r, TAP | DRAG | FOCUS | WRITE);
        let active = self.focused() == Some(id) && self.is_top();
        if look.label.is_empty() && self.surface == BACK {
            self.fill(r, 12.0, CARD);
        }
        self.edge(r, 12.0, active);
        self.caption(r, look.label, if active { TEXT } else { DIM });
        let mut inside = r.inset(14.0, BORDER);
        if let Some(icon) = look.icon {
            let place = inside.cut_left(34.0);
            self.icon(rect(place.x - 2.0, place.y, 24.0, place.h), icon, 24.0, DIM);
        }
        inside.cut_right(look.after);
        if look.secret {
            let place = inside.cut_right(36.0);
            let (icon, tip) = match f.open {
                true => (icons::VISIBILITY_OFF, "Hide"),
                false => (icons::VISIBILITY, "Show"),
            };
            if self.scoped(id, |ui| ui.icon_button(place, icon, tip)) {
                f.open = !f.open;
                self.again = true;
                if !self.phone {
                    self.focus_on(id);
                }
            }
            look.secret = !f.open;
        }
        let mut result = None;
        if self.phone {
            if active && self.sees(inside) {
                self.native = Some(Native {
                    id,
                    rect: inside,
                    text: f.text.clone(),
                    hint: look.hint.into(),
                    secret: look.secret,
                    keys: look.keys,
                });
                if let Some(text) = self.replace.take().filter(|t| *t != f.text) {
                    f.set(&text);
                    result = Some(Typed::Changed);
                }
                if std::mem::take(&mut self.submit) {
                    result = Some(Typed::Submitted);
                }
                return result;
            }
        } else if active {
            result = self.edit(f, look);
        }
        // What is shown differs from the text by dots and by what an input
        // method has not finished.
        let mut text = match look.secret {
            true => DOT.repeat(f.text.chars().count()),
            false => f.text.clone(),
        };
        let shown = |f: &Field, at: usize| match look.secret {
            true => f.text[..at].chars().count() * DOT.len(),
            false => at,
        };
        let real = |f: &Field, at: usize| match look.secret {
            true => f
                .text
                .char_indices()
                .nth(at / DOT.len())
                .map_or(f.text.len(), |c| c.0),
            false => at.min(f.text.len()),
        };
        let mut cursor = shown(f, f.cursor);
        let composing = active && !self.preedit.is_empty();
        let from = cursor;
        if composing {
            text.insert_str(cursor, &self.preedit);
            cursor += self.preedit.len();
        }
        let style = Style::new(16.0);
        let mut runs = vec![Run::new(text.len(), style, TEXT)];
        if composing {
            runs.insert(0, Run::new(from, style, TEXT));
            runs.insert(
                1,
                Run {
                    underline: true,
                    ..Run::new(cursor, style, TEXT)
                },
            );
        }
        let shape = Shape::new(f32::MAX / 4.0);
        let layout = self.fonts.layout(&text, &runs, shape);
        let (x, top, height) = layout.cursor(cursor);
        if active {
            // Keeps the cursor in view.
            f.offset = f
                .offset
                .min((layout.width + 2.0 - inside.w).max(0.0))
                .min(x)
                .max(x + 2.0 - inside.w)
                .max(0.0);
        } else {
            f.offset = 0.0;
        }
        let at = (
            inside.x - f.offset,
            inside.y + (inside.h - layout.height) / 2.0,
        );
        if !composing {
            let place = |p: Point| (p.0 - at.0, p.1 - at.1);
            if let Some(drag) = self.drag(id) {
                let ((x, y), (z, w)) = (place(drag.start), place(drag.at));
                (f.anchor, f.cursor) = (real(f, layout.at(x, y)), real(f, layout.at(z, w)));
                self.again = true;
            } else if tap.clicked {
                let (p, count) = self.clicks();
                let (x, y) = place(p);
                let to = real(f, layout.at(x, y));
                let was = f.anchor;
                (f.anchor, f.cursor) = (if self.mods.shift { was } else { to }, to);
                if count == 2 && !look.secret {
                    let word = f.word_at(to);
                    (f.anchor, f.cursor) = (word.start, word.end);
                } else if count > 2 {
                    f.select_all();
                }
                self.again = true;
            }
        }
        self.say(r, [look.label, look.hint][look.label.is_empty() as usize]);
        if !text.is_empty() {
            self.say(r, &text);
        }
        if active && self.listen {
            self.typed = Some((text.clone(), cursor));
        }
        self.clipped(inside, |ui| {
            if text.is_empty() {
                ui.label(inside, look.hint, style, 0xff9e9e9e);
            }
            if active && !f.selected().is_empty() {
                let range = f.selected();
                for [x, y, w, h] in layout.boxes(shown(f, range.start), shown(f, range.end)) {
                    ui.fill(rect(at.0 + x, at.1 + y, w, h), 0.0, ACCENT);
                }
            }
            ui.draw(&layout, at.0, at.1);
            if active {
                let line = rect(at.0 + x, at.1 + top + 1.0, 2.0, height - 2.0);
                ui.fill(line, 0.0, TEXT);
                ui.writing = Some(line);
            }
        });
        if tap.secondary {
            self.focus_on(id);
            let (x, y) = self.pointer.unwrap_or((r.x, r.y));
            let item = |icon, label: &str, value| MenuItem {
                icon,
                label: label.into(),
                value,
            };
            let mut items = vec![];
            if !f.selected().is_empty() && !look.secret {
                items.push(item(icons::COPY, "Copy", 1));
                items.push(item(icons::CLOSE, "Cut", 0));
            }
            items.push(item(icons::EDIT_NOTE, "Paste", 2));
            items.push(item(icons::DONE_ALL, "Select all", 3));
            self.menu(id, rect(x, y, 0.0, 0.0), items, None);
        }
        match self.chosen(id) {
            Some(3) => f.select_all(),
            Some(2) => result = self.paste(f).or(result),
            Some(choice) => {
                self.system.copy(&f.text[f.selected()]);
                if choice == 0 {
                    f.insert("");
                    result = Some(Typed::Changed);
                }
            }
            None => {}
        }
        if result.is_some() {
            self.again = true;
        }
        result
    }

    fn paste(&mut self, f: &mut Field) -> Option<Typed> {
        let text = self.system.paste()?;
        f.insert(&text.trim().replace(['\r', '\n'], " "));
        Some(Typed::Changed)
    }

    /// What the keyboard does to a field.
    fn edit(&mut self, f: &mut Field, look: FieldLook) -> Option<Typed> {
        if let Some(text) = self.commit.take() {
            f.insert(&text);
            return Some(Typed::Changed);
        }
        let (key, text) = self.key.clone()?;
        let Mods {
            ctrl,
            alt,
            shift,
            logo,
        } = self.mods;
        if alt || logo {
            return None;
        }
        let before = f.text.len();
        let mut moved = None;
        let range = f.selected();
        match key {
            Key::Char('a') if ctrl => f.select_all(),
            Key::Char('c' | 'x') if ctrl => {
                if !range.is_empty() && !look.secret {
                    self.system.copy(&f.text[range]);
                    if key == Key::Char('x') {
                        f.insert("");
                    }
                }
            }
            Key::Char('v') if ctrl => {
                self.key = None;
                return self.paste(f);
            }
            Key::Char('z') if ctrl => {
                if let Some((text, cursor)) = f.past.pop() {
                    (f.text, f.cursor, f.anchor) = (text, cursor, cursor);
                    self.key = None;
                    return Some(Typed::Changed);
                }
            }
            Key::Enter => {
                self.key = None;
                return Some(Typed::Submitted);
            }
            Key::Backspace => f.remove(f.step(true, ctrl)),
            Key::Delete => f.remove(f.step(false, ctrl)),
            Key::Left if !range.is_empty() && !shift => moved = Some(range.start),
            Key::Right if !range.is_empty() && !shift => moved = Some(range.end),
            Key::Left => moved = Some(f.step(true, ctrl)),
            Key::Right => moved = Some(f.step(false, ctrl)),
            Key::Home => moved = Some(0),
            Key::End => moved = Some(f.text.len()),
            Key::Char(_) if !ctrl && !text.is_empty() => {
                f.insert(&text);
                self.key = None;
                return Some(Typed::Changed);
            }
            _ => return None,
        }
        if let Some(to) = moved {
            f.cursor = to;
            if !shift {
                f.anchor = to;
            }
        }
        self.key = None;
        self.again = true;
        (f.text.len() != before).then_some(Typed::Changed)
    }
}
