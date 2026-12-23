//! TV mode: large tiles instead of the bar, for a remote control.

use super::home::List;
use super::*;

const TILE: (f32, f32) = (200.0, 150.0);
const GAP: f32 = 20.0;

/// The pages, or what kinds to show of one.
pub struct Tiles {
    pub of: Option<Place>,
    pub begun: bool,
}

const KINDS: [(&str, char, [bool; 3], [u32; 2]); 4] = [
    ("All", icons::LIST, [true; 3], [0xff607d8b, 0xff2196f3]),
    (
        "Live",
        icons::LIVE_TV,
        [true, false, false],
        [0xffffc107, 0xffff5722],
    ),
    (
        "Vods",
        icons::MOVIE,
        [false, true, false],
        [0xfff44336, 0xffef5350],
    ),
    (
        "Series",
        icons::LOCAL_MOVIES,
        [false, false, true],
        [0xff9c27b0, 0xff673ab7],
    ),
];

/// Fills a tile from one color to another.
fn shade(ui: &mut Ui, r: Rect, [from, to]: [u32; 2]) {
    const STEPS: usize = 25;
    for i in 0..STEPS {
        let width = r.w / STEPS as f32;
        let strip = rect(r.x + i as f32 * width, r.y, width + 1.0, r.h);
        let color = blend(from, to, i as f32 / STEPS as f32);
        ui.clipped(strip, |ui| ui.fill(r, 20.0, color));
    }
}

impl Page for Tiles {
    fn place(&self) -> Option<Place> {
        self.of.or(Some(Place::All))
    }

    fn pass(&mut self, app: &mut App, ui: &mut Ui, r: Rect) {
        let begins = !std::mem::replace(&mut self.begun, true);
        let pages = app.store.state.settings.pages();
        let tiles: Vec<(&str, char, [u32; 2])> = match self.of {
            Some(_) => KINDS.iter().map(|k| (k.0, k.1, k.3)).collect(),
            None => pages
                .iter()
                .map(|p| (name_of(*p), icon_of(*p), [BACK, ACCENT]))
                .collect(),
        };
        let columns = (((r.w + GAP) / (TILE.0 + GAP)) as usize).clamp(1, tiles.len());
        let rows = tiles.len().div_ceil(columns);
        let height = rows as f32 * (TILE.1 + GAP) - GAP;
        ui.scroll(ui.id("tiles"), r, (height + 20.0).max(r.h), |ui, all| {
            let all = all.center(all.w, height);
            for (i, (name, icon, colors)) in tiles.iter().enumerate() {
                let (row, column) = (i / columns, i % columns);
                let count = columns.min(tiles.len() - row * columns) as f32;
                let left = all.x + (all.w - count * (TILE.0 + GAP) + GAP) / 2.0;
                let x = left + column as f32 * (TILE.0 + GAP);
                let place = rect(x, all.y + row as f32 * (TILE.1 + GAP), TILE.0, TILE.1);
                let id = ui.id(("tile", i));
                if begins && i == 0 {
                    ui.focus_on(id);
                }
                let tap = ui.tap(id, place);
                shade(ui, place, *colors);
                if tap.focused || tap.over {
                    ui.border(place, 20.0, 0xffffffff, 4.0);
                }
                let mut inside = place.center(TILE.0, 96.0);
                ui.icon(inside.cut_top(56.0), *icon, 50.0, TEXT);
                ui.label_at(inside, name, Style::new(24.0), TEXT, Align::Center);
                if tap.clicked {
                    match (self.of, pages.get(i)) {
                        (Some(place), _) => {
                            let mut list = List::new(app, place);
                            list.kinds = Some(KINDS[i].2);
                            app.open(list);
                        }
                        (None, Some(page)) => app.enter(*page),
                        _ => {}
                    }
                }
            }
        });
    }
}

impl App {
    /// Opens a page over the tiles.
    pub(super) fn enter(&mut self, place: Place) {
        let page: Box<dyn Page> = match place {
            Place::Settings | Place::Recordings | Place::Downloads => self.page_of(place),
            _ => Box::new(Tiles {
                of: Some(place),
                begun: false,
            }),
        };
        self.moves.push(Move::Open(page));
    }
}
