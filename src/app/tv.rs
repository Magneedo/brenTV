//! TV mode: large tiles instead of the bar, for a remote control.

use super::home::List;
use super::*;

const TILE: (f32, f32) = (220.0, 132.0);
const GAP: f32 = 16.0;
const ROUND: f32 = 12.0;

/// The pages, or what kinds to show of one.
pub struct Tiles {
    pub of: Option<Place>,
    pub begun: bool,
}

const KINDS: [(&str, char, [bool; 3]); 4] = [
    ("All", icons::DASHBOARD, [true; 3]),
    ("Live", icons::LIVE_TV, [true, false, false]),
    ("Movies", icons::MOVIE, [false, true, false]),
    ("Series", icons::VIDEO_LIBRARY, [false, false, true]),
];

impl Page for Tiles {
    fn place(&self) -> Option<Place> {
        self.of.or(Some(Place::All))
    }

    fn pass(&mut self, app: &mut App, ui: &mut Ui, r: Rect) {
        let begins = !std::mem::replace(&mut self.begun, true);
        let pages = app.store.state.settings.pages();
        let tiles: Vec<(&str, char)> = match self.of {
            Some(_) => KINDS.iter().map(|k| (k.0, k.1)).collect(),
            None => pages.iter().map(|p| (name_of(*p), icon_of(*p))).collect(),
        };
        let columns = (((r.w + GAP) / (TILE.0 + GAP)) as usize).clamp(1, tiles.len());
        let rows = tiles.len().div_ceil(columns);
        let height = rows as f32 * (TILE.1 + GAP) - GAP;
        ui.scroll(ui.id("tiles"), r, (height + 20.0).max(r.h), |ui, all| {
            let all = all.center(all.w, height);
            for (i, (name, icon)) in tiles.iter().enumerate() {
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
                ui.fill(place, ROUND, ACCENT);
                if ui.focused() == Some(id) || tap.over {
                    ui.border(place, ROUND, TEXT, 3.0);
                }
                let mut inside = place.center(TILE.0, 80.0);
                ui.icon(inside.cut_top(48.0), *icon, 40.0, TEXT);
                ui.label_at(inside, name, Style::new(20.0), TEXT, Align::Center);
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
