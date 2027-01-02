//! Painting: shapes are listed first, compared with the list of the frame
//! before, and only the part of the window that changed is painted.

use std::sync::{Arc, Mutex};

use super::crew;
use super::text::{Fonts, Word};

/// So many are painted in one go.
const ROWS: i32 = 64;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

pub const fn rect(x: f32, y: f32, w: f32, h: f32) -> Rect {
    Rect { x, y, w, h }
}

impl Rect {
    pub fn right(&self) -> f32 {
        self.x + self.w
    }
    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }
    pub fn has(&self, (x, y): (f32, f32)) -> bool {
        x >= self.x && y >= self.y && x < self.right() && y < self.bottom()
    }
    /// Smaller by `x` at both sides and `y` above and below.
    pub fn inset(&self, x: f32, y: f32) -> Rect {
        let (w, h) = ((self.w - 2.0 * x).max(0.0), (self.h - 2.0 * y).max(0.0));
        rect(self.x + x, self.y + y, w, h)
    }
    pub fn moved(&self, x: f32, y: f32) -> Rect {
        rect(self.x + x, self.y + y, self.w, self.h)
    }
    /// A box of this size in the middle.
    pub fn center(&self, w: f32, h: f32) -> Rect {
        rect(
            self.x + (self.w - w) / 2.0,
            self.y + (self.h - h) / 2.0,
            w,
            h,
        )
    }
    // Each of these cuts a strip off this rectangle and returns it.
    pub fn cut_top(&mut self, h: f32) -> Rect {
        let strip = rect(self.x, self.y, self.w, h.min(self.h).max(0.0));
        self.y += strip.h;
        self.h -= strip.h;
        strip
    }
    pub fn cut_bottom(&mut self, h: f32) -> Rect {
        let h = h.min(self.h).max(0.0);
        self.h -= h;
        rect(self.x, self.bottom(), self.w, h)
    }
    pub fn cut_left(&mut self, w: f32) -> Rect {
        let strip = rect(self.x, self.y, w.min(self.w).max(0.0), self.h);
        self.x += strip.w;
        self.w -= strip.w;
        strip
    }
    pub fn cut_right(&mut self, w: f32) -> Rect {
        let w = w.min(self.w).max(0.0);
        self.w -= w;
        rect(self.right(), self.y, w, self.h)
    }
    pub fn common(&self, other: &Rect) -> Rect {
        let (x, y) = (self.x.max(other.x), self.y.max(other.y));
        let w = self.right().min(other.right()) - x;
        let h = self.bottom().min(other.bottom()) - y;
        rect(x, y, w.max(0.0), h.max(0.0))
    }
    pub fn is_empty(&self) -> bool {
        self.w <= 0.0 || self.h <= 0.0
    }
}

/// Whole pixels of the window.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Area {
    pub x0: i32,
    pub y0: i32,
    pub x1: i32,
    pub y1: i32,
}

impl Area {
    pub fn is_empty(&self) -> bool {
        self.x0 >= self.x1 || self.y0 >= self.y1
    }
    fn common(&self, o: &Area) -> Area {
        Area {
            x0: self.x0.max(o.x0),
            y0: self.y0.max(o.y0),
            x1: self.x1.min(o.x1),
            y1: self.y1.min(o.y1),
        }
    }
    fn join(&self, o: &Area) -> Area {
        if self.is_empty() {
            return *o;
        }
        if o.is_empty() {
            return *self;
        }
        Area {
            x0: self.x0.min(o.x0),
            y0: self.y0.min(o.y0),
            x1: self.x1.max(o.x1),
            y1: self.y1.max(o.y1),
        }
    }
}

#[derive(Clone)]
enum Shape {
    /// 0xAARRGGBB.
    Fill(u32),
    /// Lets what lies under the window show.
    Hole,
    /// A color as before, and how many pixels wide.
    Border(u32, i32),
    /// A color as before, and over how many pixels it fades.
    Shadow(u32, f32),
    Word(Arc<Word>, f32, u32, f32, f32),
}

#[derive(Clone)]
pub struct Item {
    area: Area,
    clip: Area,
    radius: f32,
    shape: Shape,
}

impl Item {
    /// The radius and width of what [`Corner`] is for.
    fn corner(&self) -> Option<(f32, i32)> {
        let a = &self.area;
        let half = (a.x1 - a.x0).min(a.y1 - a.y0) as f32 / 2.0;
        match self.shape {
            Shape::Fill(_) => Some((self.radius.min(half), 0)),
            Shape::Border(_, width) => Some((self.radius.min(half), width)),
            _ => None,
        }
    }

    /// The same elsewhere, as far as `view` shows it.
    fn moved(&self, (x, y): (i32, i32), view: &Area) -> Item {
        let place = |a: &Area| Area {
            x0: a.x0 + x,
            y0: a.y0 + y,
            x1: a.x1 + x,
            y1: a.y1 + y,
        };
        let mut item = self.clone();
        item.area = place(&self.area);
        item.clip = place(&self.clip).common(view);
        if let Shape::Word(_, _, _, left, base) = &mut item.shape {
            *left += x as f32;
            *base += y as f32;
        }
        item
    }
}

impl PartialEq for Item {
    fn eq(&self, o: &Item) -> bool {
        self.area == o.area
            && self.clip == o.clip
            && self.radius == o.radius
            && match (&self.shape, &o.shape) {
                (Shape::Fill(a), Shape::Fill(b)) => a == b,
                (Shape::Hole, Shape::Hole) => true,
                (Shape::Border(a, w), Shape::Border(b, v)) => a == b && w == v,
                (Shape::Shadow(a, w), Shape::Shadow(b, v)) => a == b && w == v,
                (Shape::Word(a, s, c, x, y), Shape::Word(b, t, d, z, w)) => {
                    Arc::ptr_eq(a, b) && s == t && c == d && x == z && y == w
                }
                _ => false,
            }
    }
}

#[derive(Default)]
pub struct Canvas {
    pub scale: f32,
    pub width: i32,
    pub height: i32,
    items: Vec<Item>,
    shown: Vec<Item>,
    /// Which of them belong together: a name, the first and the last.
    groups: Vec<(u64, usize, usize)>,
    shown_groups: Vec<(u64, usize, usize)>,
    /// What the last frames painted, newest first.
    painted: [Area; 3],
    stale: bool,
    corners: Vec<Corner>,
}

impl Canvas {
    pub fn resize(&mut self, width: i32, height: i32, scale: f32) {
        if (self.width, self.height, self.scale) != (width, height, scale) {
            (self.width, self.height, self.scale) = (width, height, scale);
            self.stale = true;
        }
    }

    pub fn clear(&mut self) {
        self.items.clear();
        self.groups.clear();
    }

    /// How many shapes there are so far.
    pub fn count(&self) -> usize {
        self.items.len()
    }

    /// Makes the shapes from `start` on a group.
    pub fn group(&mut self, id: u64, start: usize) {
        self.groups.push((id, start, self.items.len()));
    }

    /// What the window shows of a group.
    pub fn shown(&self, id: u64) -> Vec<Item> {
        let group = self.shown_groups.iter().find(|g| g.0 == id);
        group.map_or(vec![], |g| self.shown[g.1..g.2].to_vec())
    }

    /// Moves the shapes from `start` on by `left` (1 to 0) of the way `from`
    /// somewhere, and has `old` go ahead of them.
    pub fn slide(&mut self, start: usize, from: (f32, f32), left: f32, old: &[Item], view: Rect) {
        let way = self.area(rect(0.0, 0.0, from.0, from.1));
        let view = self.area(view).common(&self.whole());
        let part = |v: i32| (v as f32 * left).round() as i32;
        let by = (part(way.x1), part(way.y1));
        let new = self.items.split_off(start);
        let new = new.iter().map(|i| i.moved(by, &view));
        let ahead = (by.0 - way.x1, by.1 - way.y1);
        let old = old.iter().map(|i| i.moved(ahead, &view));
        let seen = |i: &Item| !i.area.common(&i.clip).is_empty();
        self.items.extend(new.chain(old).filter(seen));
    }

    /// Has the next frame painted in full.
    pub fn forget(&mut self) {
        self.stale = true;
    }

    fn area(&self, r: Rect) -> Area {
        let s = self.scale;
        Area {
            x0: (r.x * s).round() as i32,
            y0: (r.y * s).round() as i32,
            x1: (r.right() * s).round() as i32,
            y1: (r.bottom() * s).round() as i32,
        }
    }

    fn whole(&self) -> Area {
        Area {
            x0: 0,
            y0: 0,
            x1: self.width,
            y1: self.height,
        }
    }

    fn push(&mut self, r: Rect, clip: Rect, radius: f32, shape: Shape) {
        let item = Item {
            area: self.area(r),
            clip: self.area(clip).common(&self.whole()),
            radius: (radius * self.scale).round(),
            shape,
        };
        if !item.area.common(&item.clip).is_empty() {
            self.items.push(item);
        }
    }

    pub fn fill(&mut self, r: Rect, clip: Rect, radius: f32, color: u32) {
        self.push(r, clip, radius, Shape::Fill(color));
    }

    pub fn hole(&mut self, r: Rect, clip: Rect) {
        self.push(r, clip, 0.0, Shape::Hole);
    }

    pub fn border(&mut self, r: Rect, clip: Rect, radius: f32, color: u32, width: f32) {
        let width = (width * self.scale).round().max(1.0) as i32;
        self.push(r, clip, radius, Shape::Border(color, width));
    }

    /// The shadow of a box: nothing at the edges of `r`, all of `color` from
    /// `soft` further in. That far in the box has to cover it.
    pub fn shadow(&mut self, r: Rect, clip: Rect, radius: f32, color: u32, soft: f32) {
        self.push(r, clip, radius, Shape::Shadow(color, soft * self.scale));
    }

    /// A word whose baseline starts at (x, y).
    pub fn word(&mut self, word: &Arc<Word>, size: f32, color: u32, x: f32, y: f32, clip: Rect) {
        let room = rect(
            x - size * 0.4,
            y - size * 1.4,
            word.width + size * 0.8,
            size * 2.2,
        );
        let s = self.scale;
        // Baselines sit on whole pixels, like the glyphs drawn for them.
        let shape = Shape::Word(word.clone(), size * s, color, x * s, (y * s).round());
        self.push(room, clip, 0.0, shape);
    }

    /// The part that differs from what is shown.
    pub fn changed(&self) -> Area {
        if self.stale {
            return self.whole();
        }
        let (new, old) = (&self.items, &self.shown);
        let mut area = Area::default();
        let mut add = |i: &Item| area = area.join(&i.area.common(&i.clip));
        if new.len() == old.len() {
            for (a, b) in new.iter().zip(old).filter(|(a, b)| a != b) {
                add(a);
                add(b);
            }
            return area;
        }
        let same = new.iter().zip(old).take_while(|(a, b)| a == b).count();
        let (new, old) = (&new[same..], &old[same..]);
        let after = new.iter().rev().zip(old.iter().rev());
        let after = after.take_while(|(a, b)| a == b).count();
        new[..new.len() - after].iter().for_each(&mut add);
        old[..old.len() - after].iter().for_each(&mut add);
        area
    }

    /// Has the letters ready that the next frame needs.
    pub fn prepare(&self, fonts: &mut Fonts) {
        self.letters(fonts, &self.whole());
    }

    fn letters(&self, fonts: &mut Fonts, region: &Area) {
        let seen = |i: &&Item| !i.area.common(&i.clip).common(region).is_empty();
        let items = self.items.iter().filter(seen);
        fonts.prepare(items.filter_map(|item| match &item.shape {
            Shape::Word(word, size, _, x, _) => Some((&**word, *size, *x)),
            _ => None,
        }));
    }

    /// Makes the corners the items have.
    fn round(&mut self) {
        let mut known = std::mem::take(&mut self.corners);
        for (radius, width) in self.items.iter().filter_map(Item::corner) {
            if find(&self.corners, radius, width).is_none() {
                let same = known.iter().position(|c| c.is(radius, width));
                let corner = same.map(|i| known.swap_remove(i));
                let new = || Corner::new(radius, width);
                self.corners.push(corner.unwrap_or_else(new));
            }
        }
    }

    /// Paints what changed into `pixels`, `stride` of them to a row. They hold
    /// the frame `age` frames ago (0 when nothing is known about them).
    /// Returns the area it painted.
    pub fn paint(
        &mut self,
        fonts: &mut Fonts,
        pixels: &mut [u32],
        stride: usize,
        age: usize,
    ) -> Area {
        let changed = self.changed();
        let known = !self.stale && (1..=self.painted.len()).contains(&age);
        let region = match known {
            true => self.painted[..age - 1]
                .iter()
                .fold(changed, |a, b| a.join(b)),
            false => self.whole(),
        };
        self.painted.rotate_right(1);
        self.painted[0] = changed;
        self.letters(fonts, &region);
        self.round();
        let fonts = &*fonts;
        // Each core takes the next rows once it is done with some.
        let start = region.y0.max(0) as usize * stride;
        let bands = pixels[start..].chunks_mut(ROWS as usize * stride);
        let bands = Mutex::new(bands.zip((region.y0..region.y1).step_by(ROWS as usize)));
        let work = || {
            loop {
                let next = bands.lock().unwrap().next();
                let Some((pixels, top)) = next else { break };
                let target = Target {
                    pixels,
                    stride,
                    top,
                };
                let part = Area {
                    y0: top,
                    y1: region.y1.min(top + ROWS),
                    ..region
                };
                self.band(target, part, fonts);
            }
        };
        let rows = (region.y1 - region.y0).max(0);
        match rows * (region.x1 - region.x0) < 1_000_000 {
            true => work(), // sooner done than others come
            false => crew::share(&work),
        }
        std::mem::swap(&mut self.items, &mut self.shown);
        std::mem::swap(&mut self.groups, &mut self.shown_groups);
        self.stale = false;
        region
    }

    fn band(&self, mut target: Target, region: Area, fonts: &Fonts) {
        for item in &self.items {
            let clip = item.clip.common(&region);
            let visible = item.area.common(&clip);
            if visible.is_empty() {
                continue;
            }
            match &item.shape {
                Shape::Fill(color) | Shape::Border(color, _) => {
                    let corner = item
                        .corner()
                        .and_then(|(radius, width)| find(&self.corners, radius, width));
                    if let Some(corner) = corner {
                        target.rounded(&item.area, visible, corner, *color);
                    }
                }
                Shape::Hole => {
                    let rows = visible.y0..visible.y1;
                    rows.for_each(|y| target.row(y, visible.x0, visible.x1).fill(0));
                }
                Shape::Shadow(color, soft) => target.shadow(item, visible, *color, *soft),
                Shape::Word(word, size, color, x, y) => {
                    fonts.draw(word, *size, *x, *y, |x, y, mask| {
                        target.mask(x, y, mask, clip, *color)
                    });
                }
            }
        }
    }
}

const OPAQUE: u32 = 0xff000000;

/// `s` over `d`; `a` goes from 0 to 256. The alpha of `d` is kept as it has to
/// be for a window that can be looked through; the one of `s` is in `a`.
fn mix(d: u32, s: u32, a: u32) -> u32 {
    let b = 256 - a;
    let red_blue = ((d & 0xff00ff) * b + (s & 0xff00ff) * a) >> 8 & 0xff00ff;
    let rest = (d >> 8 & 0xff00ff) * b + (s >> 8 & 0xff | 0xff0000) * a;
    rest & 0xff00ff00 | red_blue
}

/// A color between two; `t` goes from 0 to 1.
pub fn blend(a: u32, b: u32, t: f32) -> u32 {
    a & OPAQUE | mix(a, b, (t * 256.0) as u32) & !OPAQUE
}

/// How much of each pixel in the corner of a box is painted, from 0 to 256.
/// All boxes of a kind have the same.
struct Corner {
    radius: f32,
    /// Of the border, or 0 for a full box.
    width: i32,
    /// Pixels to a side.
    size: i32,
    cover: Vec<u16>,
}

fn find(corners: &[Corner], radius: f32, width: i32) -> Option<&Corner> {
    corners.iter().find(|c| c.is(radius, width))
}

impl Corner {
    fn new(radius: f32, width: i32) -> Corner {
        let size = (radius.ceil() as i32).max(width);
        // Of a full box that starts `from` pixels further in.
        let full = |from: f32, radius: f32, x: i32, y: i32| {
            let off = |at: i32| (from + radius - at as f32 - 0.5).max(0.0);
            let far = off(x).hypot(off(y));
            ((radius - far + 0.5).clamp(0.0, 1.0) * 256.0) as u16
        };
        let from = width as f32;
        let hole = |x, y| match width {
            0 => 0,
            _ => full(from, (radius - from).max(0.0), x, y),
        };
        let pixels = (0..size * size).map(|i| (i % size, i / size));
        let cover = pixels.map(|(x, y)| full(0.0, radius, x, y).saturating_sub(hole(x, y)));
        Corner {
            radius,
            width,
            size,
            cover: cover.collect(),
        }
    }

    fn is(&self, radius: f32, width: i32) -> bool {
        (self.radius, self.width) == (radius, width)
    }
}

struct Target<'a> {
    pixels: &'a mut [u32],
    stride: usize,
    /// The row of the window that `pixels` start with.
    top: i32,
}

impl Target<'_> {
    fn row(&mut self, y: i32, from: i32, to: i32) -> &mut [u32] {
        let y = (y - self.top) as usize * self.stride;
        &mut self.pixels[y + from as usize..y + to.max(from) as usize]
    }

    /// A box or a border.
    fn rounded(&mut self, a: &Area, v: Area, corner: &Corner, color: u32) {
        let (size, width) = (corner.size, corner.width);
        let (left, right) = (a.x0 + size, (a.x1 - size).max(a.x0 + size));
        let alpha = (color >> 24) + (color >> 31);
        for y in v.y0..v.y1 {
            let mut line = |from: i32, to: i32| {
                let (from, to) = (from.max(v.x0), to.min(v.x1));
                if from >= to {
                    return;
                }
                let row = self.row(y, from, to);
                match alpha {
                    256 => row.fill(color),
                    _ => row.iter_mut().for_each(|d| *d = mix(*d, color, alpha)),
                }
            };
            let edge = (y - a.y0).min(a.y1 - 1 - y);
            if edge >= size && width > 0 {
                line(a.x0, a.x0 + width);
                line(a.x1 - width, a.x1);
                continue;
            }
            if edge >= size {
                line(a.x0, a.x1);
                continue;
            }
            if edge < width || width == 0 {
                line(left, right);
            }
            let cover = &corner.cover[(edge * size) as usize..][..size as usize];
            for x in (v.x0..left.min(v.x1)).chain(right.max(v.x0)..v.x1) {
                let cover = cover[(x - a.x0).min(a.x1 - 1 - x) as usize] as u32;
                if cover > 0 {
                    let d = &mut self.row(y, x, x + 1)[0];
                    *d = mix(*d, color, (cover * alpha) >> 8);
                }
            }
        }
    }

    fn shadow(&mut self, item: &Item, v: Area, color: u32, soft: f32) {
        let (a, radius) = (&item.area, item.radius);
        let alpha = (color >> 24) as f32;
        let wide = soft.ceil() as i32;
        let (left, right) = (a.x0 + wide, (a.x1 - wide).max(a.x0 + wide));
        // Pixels from the nearer of two edges.
        let depth = |at: i32, from: i32, to: i32| (at - from).min(to - 1 - at) as f32 + 0.5;
        let cover = |depth: f32| {
            let part = (depth / soft).clamp(0.0, 1.0);
            (part * part * (3.0 - 2.0 * part) * alpha) as u32
        };
        for y in v.y0..v.y1 {
            let down = depth(y, a.y0, a.y1);
            if down < soft {
                let (from, to) = (left.clamp(v.x0, v.x1), right.clamp(v.x0, v.x1));
                let cover = cover(down);
                let row = self.row(y, from, to);
                row.iter_mut().for_each(|d| *d = mix(*d, color, cover));
            }
            for x in (v.x0..left.min(v.x1)).chain(right.max(v.x0)..v.x1) {
                let across = depth(x, a.x0, a.x1);
                let depth = match across.max(down) < radius {
                    true => radius - (radius - across).hypot(radius - down),
                    false => across.min(down),
                };
                let d = &mut self.row(y, x, x + 1)[0];
                *d = mix(*d, color, cover(depth));
            }
        }
    }

    fn mask(&mut self, x: i32, y: i32, mask: &super::text::Mask, clip: Area, color: u32) {
        let (from, to) = (x.max(clip.x0), (x + mask.width as i32).min(clip.x1));
        if from >= to {
            return;
        }
        let opacity = (color >> 24) + (color >> 31);
        for row in y.max(clip.y0)..(y + mask.height as i32).min(clip.y1) {
            let start = (row - y) as usize * mask.width + (from - x) as usize;
            let count = (to - from) as usize;
            let line = self.row(row, from, to);
            if mask.colored {
                let source = mask.data[start * 4..][..count * 4].as_chunks::<4>().0;
                for (d, s) in line.iter_mut().zip(source) {
                    let color = (s[0] as u32) << 16 | (s[1] as u32) << 8 | s[2] as u32;
                    let a = s[3] as u32;
                    *d = mix(*d, color, ((a + (a >> 7)) * opacity) >> 8);
                }
                continue;
            }
            for (d, &a) in line.iter_mut().zip(&mask.data[start..][..count]) {
                if a > 0 {
                    let a = a as u32;
                    *d = mix(*d, color, ((a + (a >> 7)) * opacity) >> 8);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{System, Ui};
    use super::*;

    struct Nothing;

    impl System for Nothing {
        fn copy(&mut self, _: &str) {}
        fn paste(&mut self) -> Option<String> {
            None
        }
        fn open(&mut self, _: &str) {}
    }

    /// Wherever they are, also where the scale is not whole.
    #[test]
    fn lines_are_one_thickness() {
        let mut ui = Ui::new(Box::new(Nothing));
        for scale in [1.0, 1.1, 1.25, 1.5, 1.75, 2.0, 3.0] {
            ui.resize(2000, 2000, scale);
            ui.begin();
            for at in (0..40).map(|i| i as f32 * 7.3) {
                ui.line(rect(0.0, at, 90.0, 1.0));
                ui.line(rect(at, 0.0, 1.0, 90.0));
            }
            let thick = ui.canvas.scale.round() as i32;
            for Item { area: a, .. } in &ui.canvas.items {
                assert_eq!((a.x1 - a.x0).min(a.y1 - a.y0), thick, "at {scale}");
            }
        }
    }
}
