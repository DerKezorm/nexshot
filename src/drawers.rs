//! The list of nextrans drawers beside the field while sending: what is typed
//! narrows it down, or names a new drawer. Shared by the bar under a selection
//! and the panel of a recording.

use std::cell::Cell;

use ab_glyph::FontVec;

use crate::i18n::{Text, tr};
use crate::nexapps::Drawer;
use crate::render::{self, Canvas, RectI};
use crate::theme::theme;

/// The most rows shown at once; the arrow keys and the wheel reach the rest.
const ROWS: usize = 7;

/// Where a capture goes in nextrans.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Place {
    Existing(Drawer),
    /// A new drawer of this name.
    New(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Row {
    /// An index into `Picker::drawers`.
    Drawer(usize),
    New,
}

#[derive(Debug, PartialEq, Eq)]
enum State {
    Loading,
    Ready,
    Failed(String),
}

#[derive(Debug)]
pub struct Picker {
    state: State,
    drawers: Vec<Drawer>,
    /// The chosen row, counted among those that match what is typed.
    chosen: usize,
    /// The first row shown.
    top: Cell<usize>,
}

/// The list on screen, in the pixels of its surface.
#[derive(Clone, Debug)]
pub struct List {
    pub rect: RectI,
    /// Row number and place of what can be clicked.
    pub rows: Vec<(usize, RectI)>,
}

impl Picker {
    pub fn new() -> Self {
        Self { state: State::Loading, drawers: Vec::new(), chosen: 0, top: Cell::new(0) }
    }

    /// The app answered. A list that is there stays when a later try fails.
    pub fn loaded(&mut self, result: Result<Vec<Drawer>, String>, typed: &str) {
        match result {
            Ok(drawers) => {
                let before = match self.rows(typed).get(self.chosen) {
                    Some(Row::Drawer(i)) => Some(self.drawers[*i].id),
                    _ => None,
                };
                self.drawers = drawers;
                self.state = State::Ready;
                self.typed(typed);
                let again = self.rows(typed).iter().position(|r| matches!(r, Row::Drawer(i) if Some(self.drawers[*i].id) == before));
                if let Some(row) = again {
                    self.chosen = row;
                }
            }
            Err(e) if self.state == State::Loading => self.state = State::Failed(e),
            Err(_) => {}
        }
    }

    /// The drawers that match, then the new one once it has a name. Nothing
    /// before the app answered: the drawer meant may well be there already.
    fn rows(&self, typed: &str) -> Vec<Row> {
        if self.state == State::Loading {
            return Vec::new();
        }
        let typed = typed.trim().to_lowercase();
        let mut rows: Vec<Row> = (0..self.drawers.len())
            .filter(|&i| self.drawers[i].name.to_lowercase().contains(&typed))
            .map(Row::Drawer)
            .collect();
        if !typed.is_empty() {
            rows.push(Row::New);
        }
        rows
    }

    /// The text changed: the drawer of exactly this name is chosen, else the first row.
    pub fn typed(&mut self, typed: &str) {
        let name = typed.trim().to_lowercase();
        let exact = self.rows(typed).iter().position(|r| matches!(r, Row::Drawer(i) if self.drawers[*i].name.to_lowercase() == name));
        self.chosen = exact.unwrap_or(0);
        self.top.set(0);
    }

    pub fn choose(&mut self, row: usize) {
        self.chosen = row;
    }

    /// One row down or up; the ends hold.
    pub fn step(&mut self, down: bool, typed: &str) {
        let last = self.rows(typed).len().saturating_sub(1);
        self.chosen = if down { (self.chosen + 1).min(last) } else { self.chosen.saturating_sub(1) };
    }

    /// Where Enter sends to; None while there is nothing to choose.
    pub fn place(&self, typed: &str) -> Option<Place> {
        Some(match self.rows(typed).get(self.chosen)? {
            Row::Drawer(i) => Place::Existing(self.drawers[*i].clone()),
            Row::New => Place::New(typed.trim().to_string()),
        })
    }

    /// What stands in the list instead of rows.
    fn note(&self, typed: &str) -> Option<String> {
        match &self.state {
            State::Loading => Some(tr(Text::DrawersLoading).into()),
            State::Failed(e) => Some(e.clone()),
            State::Ready if self.rows(typed).is_empty() => Some(tr(Text::DrawersNone).into()),
            State::Ready => None,
        }
    }

    /// The list at `field`, below or above `bar`, wherever it fits. `avoid` is
    /// an area being recorded: the list stays off it if it can.
    pub fn layout(&self, typed: &str, field: RectI, bar: RectI, avoid: Option<RectI>, size: (i32, i32), scale: f32) -> List {
        let px = |v: f32| (v * scale) as i32;
        let (pad, gap, row_h) = (px(6.0), px(6.0), px(34.0));
        let count = self.rows(typed).len();
        let note = self.note(typed).is_some() as usize;
        let want = count.min(ROWS) + note;
        let bar_end = bar.y + bar.h;
        let room = |avoid: Option<RectI>| {
            let below = avoid.filter(|a| a.y >= bar_end).map_or(size.1, |a| a.y);
            let above = avoid.filter(|a| a.y + a.h <= bar.y).map_or(0, |a| a.y + a.h);
            let fits = |h: i32| ((h - gap - 2 * pad) / row_h).max(0) as usize;
            (fits(below - bar_end), fits(bar.y - above))
        };
        let (mut below, mut above) = room(avoid);
        if below.max(above) <= note {
            (below, above) = room(None);
        }
        let down = below >= want || below >= above;
        let lines = want.min(if down { below } else { above }).max(1 + note);
        let shown = (lines - note).min(count);
        // Keep the chosen row in sight without moving the list for nothing.
        let mut top = self.top.get().min(count - shown);
        if self.chosen < top {
            top = self.chosen;
        } else if self.chosen >= top + shown {
            top = (self.chosen + 1).saturating_sub(shown);
        }
        self.top.set(top);
        let h = (shown + note).max(1) as i32 * row_h + 2 * pad;
        let y = if down { bar_end + gap } else { bar.y - gap - h };
        let rect = RectI { x: field.x.clamp(0, (size.0 - field.w).max(0)), y, w: field.w, h };
        let rows = (0..shown)
            .map(|i| {
                let y = rect.y + pad + (i + note) as i32 * row_h;
                (top + i, RectI { x: rect.x + pad, y, w: rect.w - 2 * pad, h: row_h })
            })
            .collect();
        List { rect, rows }
    }

    pub fn draw(&self, c: &mut Canvas, list: &List, typed: &str, hover: Option<usize>, scale: f32, font: Option<&FontVec>) {
        let px = |v: f32| v * scale;
        c.panel(list.rect, px(10.0), px(1.0));
        let Some(font) = font else { return };
        let fpx = px(14.0);
        let pad = px(6.0);
        let x = list.rect.x as f32 + pad + px(10.0);
        let room = list.rect.w as f32 - 2.0 * pad - px(20.0);
        if let Some(note) = self.note(typed) {
            let y = list.rect.y as f32 + pad + px(17.0) + fpx * 0.36;
            c.text(font, fpx, x, y, &shorten(font, fpx, &note, room), theme().muted);
        }
        let rows = self.rows(typed);
        for &(n, r) in &list.rows {
            let Some(row) = rows.get(n) else { continue };
            if n == self.chosen {
                c.fill_round_rect(r, px(7.0), theme().active);
            } else if hover == Some(n) {
                c.fill_round_rect(r, px(7.0), theme().panel_hover);
            }
            let ink = theme().text;
            let y = r.y as f32 + r.h as f32 / 2.0 + fpx * 0.36;
            match row {
                Row::New => {
                    let label = tr(Text::DrawerNew).replace("{}", typed.trim());
                    c.text(font, fpx, x, y, &shorten(font, fpx, &label, room), ink);
                }
                Row::Drawer(i) => {
                    let d = &self.drawers[*i];
                    // Whose drawer it is, at the right, for shared ones.
                    let owner = d.owner.as_deref().map(|o| shorten(font, px(12.0), o, room * 0.4));
                    let owner_w = owner.as_deref().map_or(0.0, |o| render::text_width(font, px(12.0), o) + px(10.0));
                    c.text(font, fpx, x, y, &shorten(font, fpx, &d.name, room - owner_w), ink);
                    if let Some(o) = owner {
                        c.text(font, px(12.0), x + room - owner_w + px(10.0), y, &o, theme().muted);
                    }
                }
            }
        }
    }
}

impl List {
    pub fn hit(&self, p: (i32, i32)) -> Option<usize> {
        self.rows.iter().find(|(_, r)| r.contains(p.0, p.1)).map(|(n, _)| *n)
    }
}

/// `text` cut to `room` pixels, with an ellipsis if something is missing.
fn shorten(font: &FontVec, fpx: f32, text: &str, room: f32) -> String {
    if render::text_width(font, fpx, text) <= room {
        return text.to_string();
    }
    let mut kept = text.to_string();
    while kept.pop().is_some() {
        let short = format!("{}…", kept.trim_end());
        if render::text_width(font, fpx, &short) <= room {
            return short;
        }
    }
    String::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn drawer(id: i64, name: &str) -> Drawer {
        Drawer { id, name: name.into(), owner: None }
    }

    fn picker(names: &[&str]) -> Picker {
        let mut p = Picker::new();
        p.loaded(Ok(names.iter().enumerate().map(|(i, n)| drawer(i as i64 + 1, n)).collect()), "");
        p
    }

    #[test]
    fn without_a_name_a_capture_goes_into_a_drawer_that_is_there() {
        let mut p = picker(&["Fotos", "Haus"]);
        assert_eq!(p.place(""), Some(Place::Existing(drawer(1, "Fotos"))));
        p.step(true, "");
        assert_eq!(p.place(""), Some(Place::Existing(drawer(2, "Haus"))));
        // The end holds: no new drawer without a name.
        p.step(true, "");
        assert_eq!(p.place("  "), Some(Place::Existing(drawer(2, "Haus"))));
        assert_eq!(picker(&[]).place(" "), None);
    }

    #[test]
    fn typing_finds_a_drawer_or_names_a_new_one() {
        let mut p = picker(&["Alte Fotos", "Fotos", "Haus"]);
        p.typed("foto");
        assert_eq!(p.place("foto"), Some(Place::Existing(drawer(1, "Alte Fotos"))));
        // The exact name comes before a drawer that only contains it.
        p.typed("fotos ");
        assert_eq!(p.place("fotos "), Some(Place::Existing(drawer(2, "Fotos"))));
        p.step(true, "fotos ");
        assert_eq!(p.place("fotos "), Some(Place::New("fotos".into())));
        p.typed("Urlaub ");
        assert_eq!(p.place("Urlaub "), Some(Place::New("Urlaub".into())));
    }

    #[test]
    fn nothing_is_sent_before_the_drawers_are_known() {
        let mut p = Picker::new();
        assert_eq!(p.place("Fotos"), None);
        p.loaded(Ok(vec![drawer(4, "Fotos")]), "Fotos");
        assert_eq!(p.place("Fotos"), Some(Place::Existing(drawer(4, "Fotos"))));
        // Without the list a new drawer still works.
        let mut p = Picker::new();
        p.loaded(Err("offline".into()), "");
        assert_eq!(p.place(""), None);
        assert_eq!(p.place("Fotos"), Some(Place::New("Fotos".into())));
    }

    #[test]
    fn a_fresh_list_keeps_the_choice() {
        let mut p = picker(&["Fotos", "Haus"]);
        p.step(true, "");
        p.loaded(Ok(vec![drawer(9, "Auto"), drawer(1, "Fotos"), drawer(2, "Haus")]), "");
        assert_eq!(p.place(""), Some(Place::Existing(drawer(2, "Haus"))));
        p.loaded(Err("offline".into()), "");
        assert_eq!(p.place(""), Some(Place::Existing(drawer(2, "Haus"))));
    }

    #[test]
    fn the_list_stays_on_screen_and_off_the_recording() {
        let names: Vec<String> = (0..20).map(|i| format!("Drawer {i}")).collect();
        let mut p = picker(&names.iter().map(String::as_str).collect::<Vec<_>>());
        let size = (1600, 1000);
        let field = RectI { x: 600, y: 0, w: 320, h: 36 };
        for y in (0..=950).step_by(10) {
            let bar = RectI { x: 500, y, w: 600, h: 48 };
            let list = p.layout("", field, bar, None, size, 1.0);
            assert!(list.rect.y >= 0 && list.rect.y + list.rect.h <= size.1, "bar at {y}: {:?}", list.rect);
            assert!(list.rect.y >= bar.y + bar.h || list.rect.y + list.rect.h <= bar.y, "beside the bar at {y}");
            assert_eq!(list.rows.len(), ROWS, "bar at {y}");
        }
        // Below the recorded area there is room for four rows; above is the area.
        let region = RectI { x: 400, y: 100, w: 800, h: 680 };
        let bar = RectI { x: 500, y: 792, w: 600, h: 48 };
        let list = p.layout("", field, bar, Some(region), size, 1.0);
        assert!(list.rect.y >= bar.y + bar.h && list.rect.y + list.rect.h <= size.1);
        assert_eq!(list.rows.len(), 4);
        // The chosen row stays in sight.
        for _ in 0..12 {
            p.step(true, "");
            let list = p.layout("", field, bar, Some(region), size, 1.0);
            assert!(list.rows.iter().any(|(n, _)| *n == p.chosen));
        }
        assert_eq!(p.layout("", field, bar, Some(region), size, 1.0).rows[0].0, 9);
    }
}
