//! The settings window: folders, file name, text recognition languages and the
//! nex apps captures can be sent to.
//!
//! A normal window drawn with the same renderer as the overlay. Its buffer has
//! the window's real pixel size (fractional scale when the compositor offers it)
//! and a viewport maps it onto the logical size, so it stays sharp at any scale.
//! Every change is saved right away.

use ab_glyph::FontVec;
use anyhow::Result;
use smithay_client_toolkit::{
    compositor::CompositorState,
    seat::keyboard::{KeyEvent, Keysym},
    shell::{
        WaylandSurface,
        xdg::{
            XdgShell,
            window::{DecorationMode, Window, WindowConfigure, WindowDecorations},
        },
    },
    shm::{Shm, slot::SlotPool},
};
use wayland_client::{QueueHandle, protocol::wl_shm, protocol::wl_surface::WlSurface};
use wayland_protocols::wp::cursor_shape::v1::client::wp_cursor_shape_device_v1::Shape as Cursor;
use wayland_protocols::wp::fractional_scale::v1::client::{
    wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1, wp_fractional_scale_v1::WpFractionalScaleV1,
};
use wayland_protocols::wp::viewporter::client::{wp_viewport::WpViewport, wp_viewporter::WpViewporter};

use std::collections::{HashMap, HashSet};

use crate::config::Config;
use crate::nexapps::{self, Target};
use crate::overlay::{App, NoEvents, ScaleData};
use crate::i18n::{Text, tr};
use crate::ocr;
use crate::render::{self, Canvas, Icon, RectI, Rgba};
use crate::theme::theme;

const WIDTH: f32 = 820.0;
const MIN_HEIGHT: f32 = 560.0;
/// The side bar with the pages.
const SIDE: f32 = 220.0;
const CONTENT_X: f32 = SIDE + 40.0;
const CONTENT_W: f32 = WIDTH - CONTENT_X - 40.0;
/// Inside a card.
const PAD: f32 = 20.0;
/// Text sizes; about the size of the desktop's own text.
const BODY: f32 = 14.0;
const SMALL: f32 = 13.0;

/// The choices for how long a nextrans drawer stays.
const DAYS: [u32; 3] = [1, 7, 30];
const DELAYS: [u32; 3] = [3, 5, 10];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FolderKind {
    Screenshots,
    Videos,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Save,
    Ocr,
    Apps,
    Keys,
    About,
}

impl Page {
    const ALL: [Page; 5] = [Page::Save, Page::Ocr, Page::Apps, Page::Keys, Page::About];

    fn title(self) -> Text {
        match self {
            Page::Save => Text::PageSave,
            Page::Ocr => Text::PageOcr,
            Page::Apps => Text::PageApps,
            Page::Keys => Text::PageKeys,
            Page::About => Text::PageAbout,
        }
    }

    fn icon(self) -> Icon {
        match self {
            Page::Save => Icon::Save,
            Page::Ocr => Icon::Ocr,
            Page::Apps => Icon::Send,
            Page::Keys => Icon::Keys,
            Page::About => Icon::Info,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Hit {
    /// The close button, where the desktop draws no title bar.
    CloseWindow,
    BindHotkey,
    Page(Page),
    Folder(FolderKind),
    Name,
    /// None is "Automatic".
    Lang(Option<usize>),
    Connect(Target),
    Disconnect(Target),
    Url(Target),
    Key(Target),
    CheckSave(Target),
    Cancel,
    Days(u32),
    Delay(u32),
    /// The language of nexshot; empty for the desktop's.
    UiLang(&'static str),
}

/// The text field being typed into.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Field {
    Name,
    Url(Target),
    Key(Target),
}

/// What the window wants from its owner after an input event.
#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    None,
    Redraw,
    /// The config changed: save it and redraw.
    Changed,
    PickFolder(FolderKind),
    /// Check address and key, then keep them.
    Check(Target, String, String),
    Disconnect(Target),
    /// Fetch the clipboard's text and hand it to `paste`.
    Paste,
    Close,
    /// Let the desktop move the window with the pointer.
    Move,
    /// Give Meta+Shift+S to nexshot.
    BindHotkey,
}

#[derive(Clone, Copy, Debug)]
struct R {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

impl R {
    fn contains(&self, p: (f32, f32)) -> bool {
        p.0 >= self.x && p.0 < self.x + self.w && p.1 >= self.y && p.1 < self.y + self.h
    }
}

pub struct SettingsWindow {
    pub window: Window,
    viewport: WpViewport,
    fractional: Option<WpFractionalScaleV1>,
    /// Preferred scale in 120ths, from wp_fractional_scale; 0 if unknown.
    scale120: u32,
    /// Integer scale from the compositor, the fallback.
    int_scale: i32,
    logical: (i32, i32),
    configured: bool,
    frame_pending: bool,
    dirty: bool,
    pool: Option<SlotPool>,
    /// Show the overlay again when this window closes.
    pub back_to_overlay: bool,
    view: View,
}

/// What the window shows, apart from the window itself; it draws on any canvas.
struct View {
    hover: Option<Hit>,
    editing: Option<Field>,
    /// The app whose address and key are being entered.
    open: Option<Target>,
    draft_url: String,
    draft_key: String,
    checking: bool,
    problem: Option<String>,
    /// Apps with a key in the keyring.
    keys: HashSet<Target>,
    langs: Vec<String>,
    page: Page,
    /// The nex icons: None is nexshot's own.
    icons: HashMap<Option<Target>, tiny_skia::Pixmap>,
    /// The window's height, for the side bar.
    height: f32,
    /// The desktop draws no title bar (GNOME).
    own_decorations: bool,
    /// Who has Meta+Shift+S.
    hotkey: crate::hotkey::State,
}

impl View {
    fn new(langs: Vec<String>) -> Self {
        Self {
            hover: None,
            editing: None,
            open: None,
            draft_url: String::new(),
            draft_key: String::new(),
            checking: false,
            problem: None,
            keys: HashSet::new(),
            langs,
            page: Page::Save,
            icons: nex_icons(),
            height: MIN_HEIGHT,
            own_decorations: false,
            hotkey: crate::hotkey::State::Unknown,
        }
    }

    /// Lays the window out and, given a canvas, draws it. Returns the clickable
    /// areas and the height the page needs, both in logical units.
    fn paint(&self, mut c: Option<&mut Canvas>, k: f32, page: Page, config: &Config, font: Option<&FontVec>) -> (Vec<(Hit, R)>, f32) {
        let mut hits = Vec::new();
        let tw = |size: f32, text: &str| font.map(|f| render::text_width(f, size, text)).unwrap_or(text.len() as f32 * size * 0.55);
        let hover = self.hover;
        let height = self.height;

        // Small helpers that draw only when there is a canvas.
        let rect = |c: &mut Option<&mut Canvas>, r: R, radius: f32, color: Rgba| {
            if let Some(c) = c.as_deref_mut() {
                let ri = RectI {
                    x: (r.x * k).round() as i32,
                    y: (r.y * k).round() as i32,
                    w: (r.w * k).round() as i32,
                    h: (r.h * k).round() as i32,
                };
                c.fill_round_rect(ri, radius * k, color);
            }
        };
        let text = |c: &mut Option<&mut Canvas>, size: f32, x: f32, baseline: f32, s: &str, color: Rgba| {
            if let (Some(c), Some(font)) = (c.as_deref_mut(), font) {
                c.text(font, size * k, x * k, baseline * k, s, color);
            }
        };
        let icon = |c: &mut Option<&mut Canvas>, i: Icon, x: f32, y: f32, size: f32, color: Rgba| {
            if let Some(c) = c.as_deref_mut() {
                c.icon(i, x * k, y * k, size * k, color);
            }
        };
        let image = |c: &mut Option<&mut Canvas>, img: Option<&tiny_skia::Pixmap>, x: f32, y: f32, size: f32| {
            if let (Some(c), Some(img)) = (c.as_deref_mut(), img) {
                c.image(img, x * k, y * k, size * k);
            }
        };
        let button = |c: &mut Option<&mut Canvas>, hits: &mut Vec<(Hit, R)>, hit: Hit, r: R, label: &str, accent: bool| {
            let color = match (accent, hover == Some(hit)) {
                (true, false) => render::ACCENT,
                (true, true) => theme().accent_hover,
                (false, false) => theme().button,
                (false, true) => theme().button_hover,
            };
            rect(c, r, 8.0, color);
            let w = tw(BODY, label);
            text(c, BODY, r.x + (r.w - w) / 2.0, r.y + r.h / 2.0 + BODY * 0.36, label, if accent { theme().on_accent } else { theme().text });
            hits.push((hit, r));
        };
        let button_w = |label: &str| tw(BODY, label) + 32.0;
        let chip = |c: &mut Option<&mut Canvas>, hits: &mut Vec<(Hit, R)>, hit: Hit, r: R, label: &str, on: bool| {
            let color = match (on, hover == Some(hit)) {
                (true, _) => render::ACCENT,
                (false, false) => theme().button,
                (false, true) => theme().button_hover,
            };
            rect(c, r, r.h / 2.0, color);
            text(c, BODY, r.x + 16.0, r.y + r.h / 2.0 + BODY * 0.36, label, if on { theme().on_accent } else { theme().text });
            hits.push((hit, r));
        };
        let editing = self.editing;
        let input = |c: &mut Option<&mut Canvas>, hits: &mut Vec<(Hit, R)>, hit: Hit, field: Field, r: R, value: &str, empty: &str| {
            let on = editing == Some(field);
            let border = if on { render::ACCENT } else if hover == Some(hit) { theme().button_hover } else { theme().line };
            rect(c, r, 8.0, border);
            rect(c, R { x: r.x + 1.5, y: r.y + 1.5, w: r.w - 3.0, h: r.h - 3.0 }, 7.0, theme().field);
            let x = r.x + 14.0;
            let base = r.y + r.h / 2.0 + BODY * 0.36;
            // Long values show their end, where typing happens.
            let shown = ellipsize_start(value, r.w - 34.0, |s| tw(BODY, s));
            if value.is_empty() && !on {
                text(c, BODY, x, base, empty, theme().muted);
            } else {
                text(c, BODY, x, base, &shown, theme().text);
            }
            if on {
                let cx = x + tw(BODY, &shown) + 1.5;
                rect(c, R { x: cx, y: r.y + 10.0, w: 1.7, h: r.h - 20.0 }, 0.0, theme().text);
            }
            hits.push((hit, r));
        };
        // Wrapped lines of small text; returns the new y.
        let para = |c: &mut Option<&mut Canvas>, x: f32, y: f32, width: f32, s: &str, color: Rgba| {
            let mut y = y;
            for line in wrap(s, width, |t| tw(SMALL, t)) {
                text(c, SMALL, x, y + SMALL, &line, color);
                y += SMALL * 1.5;
            }
            y
        };
        let label = |c: &mut Option<&mut Canvas>, y: f32, s: &str| {
            text(c, SMALL, CONTENT_X, y + SMALL, s, theme().muted);
            y + SMALL + 10.0
        };
        let card = |c: &mut Option<&mut Canvas>, y: f32, h: f32| rect(c, R { x: CONTENT_X, y, w: CONTENT_W, h }, 12.0, theme().card);
        let rule = |c: &mut Option<&mut Canvas>, y: f32| rect(c, R { x: CONTENT_X + PAD, y, w: CONTENT_W - 2.0 * PAD, h: 1.0 }, 0.0, theme().line);

        // The side bar: who we are, then the pages.
        rect(&mut c, R { x: 0.0, y: 0.0, w: SIDE, h: height.max(1.0) }, 0.0, theme().side_bg);
        image(&mut c, self.icons.get(&None), 22.0, 26.0, 40.0);
        text(&mut c, 17.0, 74.0, 42.0, "nexshot", theme().text);
        text(&mut c, SMALL, 74.0, 64.0, env!("CARGO_PKG_VERSION"), theme().muted);
        let mut y = 100.0;
        for p in Page::ALL {
            let r = R { x: 12.0, y, w: SIDE - 24.0, h: 42.0 };
            let hit = Hit::Page(p);
            if p == page {
                rect(&mut c, r, 9.0, Rgba(0x4c, 0x8d, 0xff, 0x38));
            } else if hover == Some(hit) {
                rect(&mut c, r, 9.0, theme().button);
            }
            icon(&mut c, p.icon(), 26.0, y + 10.0, 22.0, if p == page { theme().text } else { theme().muted });
            text(&mut c, BODY, 60.0, y + 21.0 + BODY * 0.36, tr(p.title()), theme().text);
            hits.push((hit, r));
            y += 46.0;
        }
        let side_h = y + 20.0;

        // The page.
        let mut y = 34.0;
        text(&mut c, 22.0, CONTENT_X, y + 24.0, tr(page.title()), theme().text);
        y += 58.0;
        let inner_x = CONTENT_X + PAD;
        let inner_w = CONTENT_W - 2.0 * PAD;
        let right = CONTENT_X + CONTENT_W - PAD;
        match page {
            Page::Save => {
                y = label(&mut c, y, tr(Text::Folders));
                let row = 72.0;
                card(&mut c, y, 2.0 * row);
                for (i, (kind, name, path)) in [
                    (FolderKind::Screenshots, tr(Text::Screenshots), config.screenshot_dir()),
                    (FolderKind::Videos, tr(Text::Videos), config.video_dir()),
                ]
                .into_iter()
                .enumerate()
                {
                    let ry = y + i as f32 * row;
                    if i > 0 {
                        rule(&mut c, ry);
                    }
                    let change = tr(Text::Change);
                    let bw = button_w(change);
                    text(&mut c, BODY, inner_x, ry + 30.0, name, theme().text);
                    let shown = ellipsize_start(&tilde(&path), inner_w - bw - 16.0, |s| tw(SMALL, s));
                    text(&mut c, SMALL, inner_x, ry + 52.0, &shown, theme().muted);
                    button(&mut c, &mut hits, Hit::Folder(kind), R { x: right - bw, y: ry + 17.0, w: bw, h: 38.0 }, change, false);
                }
                y += 2.0 * row + 28.0;

                y = label(&mut c, y, tr(Text::FileName));
                let example = format!("{}: {}", tr(Text::Example), config.file_name_now());
                // Measured first, then drawn on its card.
                let body = |c: &mut Option<&mut Canvas>, hits: &mut Vec<(Hit, R)>| -> f32 {
                    let mut iy = y + PAD;
                    input(c, hits, Hit::Name, Field::Name, R { x: inner_x, y: iy, w: inner_w, h: 42.0 }, &config.file_name, "");
                    iy += 42.0 + 12.0;
                    iy = para(c, inner_x, iy, inner_w, &example, theme().muted);
                    para(c, inner_x, iy + 2.0, inner_w, tr(Text::Placeholders), theme().muted) + PAD - 4.0 - y
                };
                let h = body(&mut None, &mut Vec::new());
                card(&mut c, y, h);
                body(&mut c, &mut hits);
                y += h + 28.0;

                // How long the timer button waits.
                y = label(&mut c, y, tr(Text::DelayTitle));
                card(&mut c, y, 76.0);
                let words = tr(Text::DelayIntro);
                text(&mut c, SMALL, inner_x, y + 38.0 + SMALL * 0.36, words, theme().muted);
                let mut x = right;
                for d in DELAYS.iter().rev() {
                    let name = tr(Text::Seconds).replace("{}", &d.to_string());
                    let w = tw(BODY, &name) + 32.0;
                    x -= w;
                    chip(&mut c, &mut hits, Hit::Delay(*d), R { x, y: y + 20.0, w, h: 36.0 }, &name, config.delay_secs == *d);
                    x -= 8.0;
                }
                y += 76.0 + 28.0;

                // The language of nexshot itself; each one named in its own words.
                y = label(&mut c, y, tr(Text::LanguageTitle));
                card(&mut c, y, 76.0);
                let mut x = inner_x;
                let mut choices = vec![("", tr(Text::LanguageSystem))];
                choices.extend(crate::i18n::languages());
                for (code, name) in choices {
                    let w = tw(BODY, name) + 32.0;
                    chip(&mut c, &mut hits, Hit::UiLang(code), R { x, y: y + 20.0, w, h: 36.0 }, name, config.language == code);
                    x += w + 8.0;
                }
                y += 76.0;
            }
            Page::Ocr => {
                y = para(&mut c, CONTENT_X, y, CONTENT_W, tr(Text::OcrIntro), theme().muted) + 16.0;
                if self.langs.is_empty() {
                    card(&mut c, y, 70.0);
                    para(&mut c, inner_x, y + 22.0, inner_w, tr(Text::NoTesseract), theme().text);
                    y += 70.0;
                } else {
                    let auto = config.ocr_languages.iter().all(|l| !self.langs.contains(l));
                    let chips: Vec<(Option<usize>, String, bool)> = std::iter::once((None, tr(Text::Automatic).to_string(), auto))
                        .chain(self.langs.iter().enumerate().map(|(i, l)| (Some(i), ocr::language_name(l), !auto && config.ocr_languages.contains(l))))
                        .collect();
                    // Lay out first to know the card's height.
                    let mut spots = Vec::new();
                    let (mut x, mut cy) = (inner_x, y + PAD);
                    for (i, name, on) in chips {
                        let w = tw(BODY, &name) + 32.0;
                        if x + w > right {
                            x = inner_x;
                            cy += 46.0;
                        }
                        spots.push((Hit::Lang(i), R { x, y: cy, w, h: 36.0 }, name, on));
                        x += w + 10.0;
                    }
                    let h = cy + 36.0 + PAD - y;
                    card(&mut c, y, h);
                    for (hit, r, name, on) in spots {
                        chip(&mut c, &mut hits, hit, r, &name, on);
                    }
                    y += h;
                }
            }
            Page::Apps => {
                y = para(&mut c, CONTENT_X, y, CONTENT_W, tr(Text::NexappsIntro), theme().muted) + 16.0;
                for t in Target::ALL {
                    let url = config.nexapps.url(t);
                    let linked = !url.is_empty() && self.keys.contains(&t);
                    // Lay the card out twice: once to measure, then to draw on it.
                    let draw_card = |c: &mut Option<&mut Canvas>, hits: &mut Vec<(Hit, R)>| -> f32 {
                        let mut cy = y + 18.0;
                        image(c, self.icons.get(&Some(t)), inner_x, cy, 46.0);
                        text(c, 16.0, inner_x + 62.0, cy + 19.0, t.id(), theme().text);
                        let status = if linked { tr(Text::LinkedAs).replace("{}", nexapps::host_of(url)) } else { tr(Text::NotLinked).into() };
                        text(c, SMALL, inner_x + 62.0, cy + 40.0, &status, theme().muted);
                        if self.open != Some(t) {
                            let (hit, word) = if linked { (Hit::Disconnect(t), tr(Text::Disconnect)) } else { (Hit::Connect(t), tr(Text::Connect)) };
                            let bw = button_w(word);
                            button(c, hits, hit, R { x: right - bw, y: cy + 4.0, w: bw, h: 38.0 }, word, !linked);
                        }
                        cy += 46.0 + 18.0;
                        if self.open == Some(t) {
                            rule(c, cy);
                            cy += 18.0;
                            text(c, SMALL, inner_x, cy + SMALL, tr(Text::Address), theme().muted);
                            cy += SMALL + 8.0;
                            let placeholder = format!("https://{}.example.org", t.id());
                            input(c, hits, Hit::Url(t), Field::Url(t), R { x: inner_x, y: cy, w: inner_w, h: 42.0 }, &self.draft_url, &placeholder);
                            cy += 42.0 + 14.0;
                            text(c, SMALL, inner_x, cy + SMALL, tr(Text::ApiKey), theme().muted);
                            cy += SMALL + 8.0;
                            let masked = mask(&self.draft_key);
                            input(c, hits, Hit::Key(t), Field::Key(t), R { x: inner_x, y: cy, w: inner_w, h: 42.0 }, &masked, tr(Text::PasteKey));
                            cy += 42.0 + 10.0;
                            let hint = match t {
                                Target::Notes => Text::NotesKey,
                                Target::Paper => Text::PaperKey,
                                Target::Trans => Text::TransKey,
                            };
                            cy = para(c, inner_x, cy, inner_w, tr(hint), theme().muted);
                            if let Some(problem) = &self.problem {
                                cy = para(c, inner_x, cy + 4.0, inner_w, problem, theme().bad);
                            }
                            cy += 12.0;
                            let check = if self.checking { tr(Text::Checking) } else { tr(Text::CheckSave) };
                            let cw = button_w(check);
                            let cancel = tr(Text::Cancel);
                            let xw = button_w(cancel);
                            button(c, hits, Hit::CheckSave(t), R { x: right - cw, y: cy, w: cw, h: 38.0 }, check, true);
                            button(c, hits, Hit::Cancel, R { x: right - cw - 10.0 - xw, y: cy, w: xw, h: 38.0 }, cancel, false);
                            cy += 38.0 + 18.0;
                        } else if t == Target::Trans && linked {
                            // How long a drawer stays.
                            rule(c, cy);
                            cy += 14.0;
                            let words = tr(Text::TransDays);
                            text(c, SMALL, inner_x, cy + 18.0 + SMALL * 0.36, words, theme().muted);
                            let mut x = inner_x + tw(SMALL, words) + 14.0;
                            for d in DAYS {
                                let name = if d == 1 { tr(Text::Day1).to_string() } else { tr(Text::Days).replace("{}", &d.to_string()) };
                                let w = tw(BODY, &name) + 32.0;
                                chip(c, hits, Hit::Days(d), R { x, y: cy, w, h: 36.0 }, &name, config.nexapps.nextrans_days == d);
                                x += w + 8.0;
                            }
                            cy += 36.0 + 14.0;
                        }
                        cy - y
                    };
                    let h = draw_card(&mut None, &mut Vec::new());
                    card(&mut c, y, h);
                    draw_card(&mut c, &mut hits);
                    y += h + 12.0;
                }
                y -= 12.0;
            }
            Page::Keys => {
                y = label(&mut c, y, tr(Text::HotkeyTitle));
                use crate::hotkey::{Desktop, State};
                let desktop = Desktop::current();
                // GNOME calls the key Super.
                let keys = if desktop == Desktop::Gnome {
                    tr(Text::HotkeyKeys).replace("Meta", "Super")
                } else {
                    tr(Text::HotkeyKeys).to_string()
                };
                let (words, line, bind) = match (&self.hotkey, desktop.config_line()) {
                    (State::Ours, _) => (tr(Text::HotkeyOurs).replace("{}", &keys), None, None),
                    (State::Taken(who), _) => {
                        (tr(Text::HotkeyTaken).replacen("{}", &keys, 1).replacen("{}", who, 1), None, Some(tr(Text::HotkeyTake)))
                    }
                    (State::Free, _) => (tr(Text::HotkeyFree).to_string(), None, Some(tr(Text::HotkeyUse))),
                    (State::Unknown, Some(line)) => (tr(Text::HotkeyConfig).to_string(), Some(line), None),
                    (State::Unknown, None) => (tr(Text::Hotkey).to_string(), None, None),
                };
                let bind = bind.map(|b| b.replace("{}", &keys));
                let button_space = bind.as_deref().map(|b| button_w(b) + 16.0).unwrap_or(0.0);
                let top = y;
                let mut end = para(&mut None, inner_x, y + PAD, inner_w - button_space, &words, theme().text);
                if line.is_some() {
                    end += 8.0 + 36.0;
                }
                let h = (end - top + PAD - 6.0).max(if bind.is_some() { 76.0 } else { 0.0 });
                card(&mut c, top, h);
                // Beside a button the words sit in the middle of the card.
                let words_y = if bind.is_some() {
                    let words_h = para(&mut None, 0.0, 0.0, inner_w - button_space, &words, theme().text) - SMALL * 0.5;
                    top + (h - words_h) / 2.0 - 4.0
                } else {
                    y + PAD
                };
                para(&mut c, inner_x, words_y, inner_w - button_space, &words, theme().text);
                if let Some(line) = line {
                    let r = R { x: inner_x, y: end - 36.0, w: inner_w, h: 32.0 };
                    rect(&mut c, r, 6.0, theme().field);
                    text(&mut c, SMALL, r.x + 12.0, r.y + r.h / 2.0 + SMALL * 0.36, line, theme().text);
                }
                if let Some(b) = &bind {
                    let w = button_w(b);
                    button(&mut c, &mut hits, Hit::BindHotkey, R { x: right - w, y: top + (h - 36.0) / 2.0, w, h: 36.0 }, b, true);
                }
                y = top + h + 28.0;

                y = label(&mut c, y, tr(Text::InOverlay));
                let rows = crate::i18n::shortcuts();
                let keys_w = rows.iter().map(|(keys, _)| tw(SMALL, keys)).fold(0.0, f32::max) + 24.0;
                let row = 40.0;
                card(&mut c, y, rows.len() as f32 * row + 8.0);
                let mut ry = y + 4.0;
                for (i, (keys, what)) in rows.iter().enumerate() {
                    if i > 0 {
                        rule(&mut c, ry);
                    }
                    let kw = tw(SMALL, keys) + 16.0;
                    rect(&mut c, R { x: inner_x, y: ry + 8.0, w: kw, h: 24.0 }, 6.0, theme().button);
                    text(&mut c, SMALL, inner_x + 8.0, ry + 20.0 + SMALL * 0.36, keys, theme().text);
                    let shown = ellipsize_end(what, inner_w - keys_w - 8.0, |s| tw(SMALL, s));
                    text(&mut c, SMALL, inner_x + keys_w + 8.0, ry + 20.0 + SMALL * 0.36, &shown, theme().muted);
                    ry += row;
                }
                y = ry + 4.0;
            }
            Page::About => {
                y = para(&mut c, CONTENT_X, y, CONTENT_W, tr(Text::AboutWhat), theme().muted) + 16.0;

                // The licence, read from Cargo.toml so it cannot drift.
                let licence = tr(Text::AboutLicence).replace("{}", env!("CARGO_PKG_LICENSE"));
                let body = |c: &mut Option<&mut Canvas>| -> f32 {
                    text(c, BODY, inner_x, y + PAD + BODY, &licence, theme().text);
                    para(c, inner_x, y + PAD + BODY + 8.0, inner_w, tr(Text::AboutFree), theme().muted) + PAD - 4.0 - y
                };
                let h = body(&mut None);
                card(&mut c, y, h);
                body(&mut c);
                y += h + 28.0;

                // The libraries, grouped by licence: licence left, names beside it.
                y = label(&mut c, y, tr(Text::AboutLibs));
                let groups = crate::about::groups();
                let col = groups.iter().map(|(l, _)| tw(SMALL, l)).fold(0.0, f32::max) + 20.0;
                let more = tr(Text::AboutMore).replace("{}", &crate::about::MORE.join(", "));
                let body = |c: &mut Option<&mut Canvas>| -> f32 {
                    let mut iy = y + PAD - 4.0;
                    for (licence, names) in &groups {
                        text(c, SMALL, inner_x, iy + SMALL, licence, theme().text);
                        iy = para(c, inner_x + col, iy, inner_w - col, &names.join(", "), theme().muted) + 6.0;
                    }
                    rule(c, iy + 2.0);
                    para(c, inner_x, iy + 14.0, inner_w, &more, theme().muted) + PAD - 8.0 - y
                };
                let h = body(&mut None);
                card(&mut c, y, h);
                body(&mut c);
                y += h + 28.0;

                // Programs it calls: name, what for, licence on the right.
                y = label(&mut c, y, tr(Text::AboutPrograms));
                let progs = crate::about::PROGRAMS;
                let name_w = progs.iter().map(|(n, _, _)| tw(SMALL, n)).fold(0.0, f32::max) + 20.0;
                let row = 30.0;
                card(&mut c, y, progs.len() as f32 * row + 12.0);
                let mut ry = y + 6.0;
                for (name, licence, what) in progs {
                    let base = ry + row / 2.0 + SMALL * 0.36;
                    text(&mut c, SMALL, inner_x, base, name, theme().text);
                    text(&mut c, SMALL, inner_x + name_w, base, tr(*what), theme().muted);
                    text(&mut c, SMALL, right - tw(SMALL, licence), base, licence, theme().muted);
                    ry += row;
                }
                y = ry + 6.0;
            }
        }
        // Without a title bar from the desktop (GNOME): a close button; the
        // window moves where nothing else takes the click.
        if self.own_decorations {
            let r = R { x: WIDTH - 48.0, y: 16.0, w: 32.0, h: 32.0 };
            if hover == Some(Hit::CloseWindow) {
                rect(&mut c, r, 16.0, theme().button_hover);
            }
            icon(&mut c, Icon::Close, r.x + 6.0, r.y + 6.0, 20.0, theme().muted);
            hits.push((Hit::CloseWindow, r));
        }
        (hits, (y + 36.0).max(side_h))
    }

    /// The height every page fits in, so switching pages keeps the window still.
    fn needed_height(&self, config: &Config, font: Option<&FontVec>) -> i32 {
        Page::ALL.iter().map(|p| self.paint(None, 1.0, *p, config, font).1).fold(MIN_HEIGHT, f32::max).ceil() as i32
    }

}

pub struct Globals<'a> {
    pub compositor: &'a CompositorState,
    pub xdg: &'a XdgShell,
    pub viewporter: &'a WpViewporter,
    pub fractional: Option<&'a WpFractionalScaleManagerV1>,
    pub shm: &'a Shm,
}

impl SettingsWindow {
    pub fn new(g: Globals, qh: &QueueHandle<App>, config: &Config, font: Option<&FontVec>) -> Result<Self> {
        let surface = g.compositor.create_surface(qh);
        let viewport = g.viewporter.get_viewport(&surface, qh, NoEvents);
        let fractional = g.fractional.map(|m| m.get_fractional_scale(&surface, qh, ScaleData));
        let window = g.xdg.create_window(surface, WindowDecorations::RequestServer, qh);
        window.set_title(tr(Text::SettingsTitle));
        window.set_app_id("io.github.derkezorm.nexshot");
        let langs = ocr::installed_languages();
        let mut me = Self {
            window,
            viewport,
            fractional,
            scale120: 0,
            int_scale: 1,
            logical: (WIDTH as i32, 400),
            configured: false,
            frame_pending: false,
            dirty: false,
            pool: Some(SlotPool::new(4 * 1024 * 1024, g.shm)?),
            back_to_overlay: false,
            view: View::new(langs),
        };
        // NEXSHOT_DEMO=page:<n> opens on page n (0 to 3), to look at it.
        if let Some(n) = std::env::var("NEXSHOT_DEMO").ok().and_then(|d| d.strip_prefix("page:").and_then(|n| n.parse::<usize>().ok())) {
            me.view.page = Page::ALL[n.min(3)];
        }
        let height = me.view.needed_height(config, font) as u32;
        me.logical.1 = height as i32;
        me.view.height = height as f32;
        me.window.set_min_size(Some((WIDTH as u32, height)));
        me.window.set_max_size(Some((WIDTH as u32, height)));
        me.window.commit();
        Ok(me)
    }

    /// Which apps have a key; the owner learns it from the keyring.
    pub fn set_hotkey(&mut self, state: crate::hotkey::State) {
        self.view.hotkey = state;
        self.dirty = true;
    }

    pub fn set_keys(&mut self, keys: HashSet<Target>) {
        self.view.keys = keys;
        self.dirty = true;
    }

    /// The answer to `Action::Check`.
    pub fn checked(&mut self, target: Target, result: Result<(), String>) {
        if self.view.open != Some(target) {
            return;
        }
        self.view.checking = false;
        match result {
            Ok(()) => {
                self.view.keys.insert(target);
                self.view.open = None;
                self.view.editing = None;
                self.view.problem = None;
                self.view.draft_key.clear();
            }
            Err(text) => self.view.problem = Some(text),
        }
    }

    /// Development aid: "Connect…" on `t` with address and key filled in.
    pub fn demo_connect(&mut self, t: Target, url: &str, key: &str) {
        self.view.page = Page::Apps;
        self.view.open = Some(t);
        self.view.draft_url = url.to_string();
        self.view.draft_key = key.to_string();
        self.view.editing = Some(Field::Key(t));
        self.dirty = true;
    }

    /// Development aid: presses "Check and save".
    pub fn demo_check(&mut self) -> Action {
        match self.view.open {
            Some(t) => self.check(t),
            None => Action::None,
        }
    }

    pub fn disconnected(&mut self, target: Target) {
        self.view.keys.remove(&target);
    }

    /// Text from the clipboard, into the field being typed into.
    pub fn paste(&mut self, text: &str) -> Action {
        let line = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
        match self.view.editing {
            Some(Field::Url(_)) => self.view.draft_url.push_str(line),
            Some(Field::Key(_)) => self.view.draft_key = line.chars().filter(|c| !c.is_whitespace()).collect(),
            _ => return Action::None,
        }
        self.view.problem = None;
        Action::Redraw
    }

    pub fn surface(&self) -> &WlSurface {
        self.window.wl_surface()
    }

    pub fn set_fractional(&mut self, scale120: u32) -> bool {
        let changed = self.scale120 != scale120;
        self.scale120 = scale120;
        changed
    }

    pub fn set_int_scale(&mut self, scale: i32) -> bool {
        let changed = self.int_scale != scale;
        self.int_scale = scale.max(1);
        changed && self.scale120 == 0
    }

    fn scale(&self) -> f32 {
        if self.scale120 > 0 { self.scale120 as f32 / 120.0 } else { self.int_scale as f32 }
    }

    pub fn configure(&mut self, configure: WindowConfigure) {
        self.view.own_decorations = configure.decoration_mode == DecorationMode::Client;
        if let (Some(w), Some(h)) = configure.new_size {
            self.logical = (w.get() as i32, h.get() as i32);
            self.view.height = h.get() as f32;
        }
        self.configured = true;
        self.frame_pending = false;
    }

    /// Called from the frame callback; true if it should draw now.
    pub fn frame_done(&mut self) -> bool {
        self.frame_pending = false;
        std::mem::take(&mut self.dirty) && self.configured
    }

    pub fn draw(&mut self, qh: &QueueHandle<App>, config: &Config, font: Option<&FontVec>) {
        if !self.configured {
            return;
        }
        if self.frame_pending {
            self.dirty = true;
            return;
        }
        // The window grows and shrinks with what is open in it.
        let height = self.view.needed_height(config, font);
        if height != self.logical.1 {
            self.logical.1 = height;
            self.view.height = height as f32;
            self.window.set_min_size(Some((WIDTH as u32, height as u32)));
            self.window.set_max_size(Some((WIDTH as u32, height as u32)));
        }
        let k = self.scale();
        let (bw, bh) = (((self.logical.0 as f32) * k).ceil() as i32, ((self.logical.1 as f32) * k).ceil() as i32);
        let Some(mut pool) = self.pool.take() else { return };
        let Ok((buffer, data)) = pool.create_buffer(bw, bh, bw * 4, wl_shm::Format::Argb8888) else {
            log::error!("settings: out of buffer memory");
            self.pool = Some(pool);
            return;
        };
        let bg = theme().bg;
        for px in data.chunks_exact_mut(4) {
            px.copy_from_slice(&[bg.2, bg.1, bg.0, 0xff]);
        }
        let mut c = Canvas { data, width: bw, height: bh };
        self.view.paint(Some(&mut c), k, self.view.page, config, font);
        let attached = {
            let surface = self.window.wl_surface();
            buffer.attach_to(surface).is_ok()
        };
        self.pool = Some(pool);
        if !attached {
            return;
        }
        let surface = self.window.wl_surface().clone();
        self.viewport.set_destination(self.logical.0, self.logical.1);
        surface.damage_buffer(0, 0, bw, bh);
        surface.frame(qh, smithay_client_toolkit::compositor::FrameCallbackData(surface.clone()));
        self.window.commit();
        self.frame_pending = true;
        self.dirty = false;
    }

    fn hit(&self, p: (f32, f32), config: &Config, font: Option<&FontVec>) -> Option<Hit> {
        self.view.paint(None, 1.0, self.view.page, config, font).0.into_iter().find(|(_, r)| r.contains(p)).map(|(h, _)| h)
    }

    pub fn cursor(&self) -> Cursor {
        match self.view.hover {
            Some(Hit::Name | Hit::Url(_) | Hit::Key(_)) => Cursor::Text,
            Some(_) => Cursor::Pointer,
            None => Cursor::Default,
        }
    }

    pub fn on_motion(&mut self, p: (f32, f32), config: &Config, font: Option<&FontVec>) -> Action {
        let hover = self.hit(p, config, font);
        if hover != self.view.hover {
            self.view.hover = hover;
            Action::Redraw
        } else {
            Action::None
        }
    }

    pub fn on_leave(&mut self) -> Action {
        if self.view.hover.take().is_some() { Action::Redraw } else { Action::None }
    }

    pub fn on_press(&mut self, p: (f32, f32), config: &mut Config, font: Option<&FontVec>) -> Action {
        let hit = self.hit(p, config, font);
        let editing = match hit {
            Some(Hit::Name) => Some(Field::Name),
            Some(Hit::Url(t)) => Some(Field::Url(t)),
            Some(Hit::Key(t)) => Some(Field::Key(t)),
            // Buttons of the open app keep its field.
            Some(Hit::CheckSave(_)) => self.view.editing,
            _ => None,
        };
        let was = std::mem::replace(&mut self.view.editing, editing);
        let finished = was == Some(Field::Name) && self.view.editing != Some(Field::Name);
        if finished && config.file_name.trim().is_empty() {
            config.file_name = Config::default().file_name;
        }
        let action = match hit {
            None if self.view.own_decorations && was.is_none() => Action::Move,
            Some(Hit::CloseWindow) => Action::Close,
            Some(Hit::BindHotkey) => Action::BindHotkey,
            None | Some(Hit::Name | Hit::Url(_) | Hit::Key(_)) => Action::Redraw,
            Some(Hit::Page(p)) => {
                self.view.page = p;
                Action::Redraw
            }
            Some(Hit::Connect(t)) => {
                self.view.open = Some(t);
                self.view.draft_url = config.nexapps.url(t).to_string();
                self.view.draft_key.clear();
                self.view.problem = None;
                self.view.checking = false;
                self.view.editing = Some(if self.view.draft_url.is_empty() { Field::Url(t) } else { Field::Key(t) });
                Action::Redraw
            }
            Some(Hit::Disconnect(t)) => Action::Disconnect(t),
            Some(Hit::Cancel) => {
                self.view.open = None;
                self.view.problem = None;
                self.view.checking = false;
                Action::Redraw
            }
            Some(Hit::CheckSave(t)) => self.check(t),
            Some(Hit::Days(d)) => {
                config.nexapps.nextrans_days = d;
                Action::Changed
            }
            Some(Hit::Delay(d)) => {
                config.delay_secs = d;
                Action::Changed
            }
            Some(Hit::UiLang(code)) => {
                config.language = code.to_string();
                crate::i18n::set_language(code);
                Action::Changed
            }
            Some(Hit::Folder(kind)) => Action::PickFolder(kind),
            Some(Hit::Lang(None)) => {
                config.ocr_languages.clear();
                Action::Changed
            }
            Some(Hit::Lang(Some(i))) => {
                let lang = self.view.langs[i].clone();
                // Coming from "Automatic", a click picks just this one.
                config.ocr_languages.retain(|l| self.view.langs.contains(l));
                if let Some(pos) = config.ocr_languages.iter().position(|l| *l == lang) {
                    config.ocr_languages.remove(pos);
                } else {
                    config.ocr_languages.push(lang);
                }
                Action::Changed
            }
        };
        if finished && action == Action::Redraw { Action::Changed } else { action }
    }

    /// "Check and save": hands address and key to the owner.
    fn check(&mut self, t: Target) -> Action {
        if self.view.checking {
            return Action::None;
        }
        let url = nexapps::normalize_url(&self.view.draft_url);
        let key = self.view.draft_key.trim().to_string();
        if url.is_empty() {
            self.view.editing = Some(Field::Url(t));
            return Action::Redraw;
        }
        if key.is_empty() {
            self.view.editing = Some(Field::Key(t));
            return Action::Redraw;
        }
        self.view.draft_url = url.clone();
        self.view.checking = true;
        self.view.problem = None;
        Action::Check(t, url, key)
    }

    pub fn on_key(&mut self, event: &KeyEvent, ctrl: bool, config: &mut Config) -> Action {
        match self.view.editing {
            None => {
                return match event.keysym {
                    Keysym::Escape if self.view.open.is_some() => {
                        self.view.open = None;
                        self.view.problem = None;
                        self.view.checking = false;
                        Action::Redraw
                    }
                    Keysym::Escape => Action::Close,
                    Keysym::Return | Keysym::KP_Enter if ctrl => Action::Close,
                    _ => Action::None,
                };
            }
            Some(Field::Url(t)) | Some(Field::Key(t)) => return self.draft_key_event(event, ctrl, t),
            Some(Field::Name) => {}
        }
        match event.keysym {
            Keysym::Escape | Keysym::Return | Keysym::KP_Enter | Keysym::Tab => {
                self.view.editing = None;
                if config.file_name.trim().is_empty() {
                    config.file_name = Config::default().file_name;
                }
                Action::Changed
            }
            Keysym::BackSpace if ctrl => {
                // Back to the last separator, like most text fields.
                let s = config.file_name.trim_end_matches(['_', '-', ' ', '%']);
                let cut = s.rfind(['_', '-', ' ']).map(|i| i + 1).unwrap_or(0);
                config.file_name.truncate(cut);
                Action::Redraw
            }
            Keysym::BackSpace => {
                config.file_name.pop();
                Action::Redraw
            }
            _ if ctrl => Action::None,
            _ => match &event.utf8 {
                Some(s) => {
                    // A slash would put the file into another folder.
                    config.file_name.extend(s.chars().filter(|c| !c.is_control() && *c != '/'));
                    Action::Redraw
                }
                None => Action::None,
            },
        }
    }

    /// Typing into the address or key of an app.
    fn draft_key_event(&mut self, event: &KeyEvent, ctrl: bool, t: Target) -> Action {
        let is_key = self.view.editing == Some(Field::Key(t));
        let value = if is_key { &mut self.view.draft_key } else { &mut self.view.draft_url };
        match event.keysym {
            Keysym::Escape => {
                self.view.editing = None;
                Action::Redraw
            }
            Keysym::Tab | Keysym::ISO_Left_Tab => {
                self.view.editing = Some(if is_key { Field::Url(t) } else { Field::Key(t) });
                Action::Redraw
            }
            Keysym::Return | Keysym::KP_Enter if !is_key => {
                self.view.editing = Some(Field::Key(t));
                Action::Redraw
            }
            Keysym::Return | Keysym::KP_Enter => self.check(t),
            Keysym::v | Keysym::V if ctrl => Action::Paste,
            Keysym::BackSpace if ctrl || is_key => {
                // A key is pasted whole, so it goes whole.
                value.clear();
                Action::Redraw
            }
            Keysym::BackSpace => {
                value.pop();
                Action::Redraw
            }
            _ if ctrl => Action::None,
            _ => match &event.utf8 {
                Some(s) => {
                    value.extend(s.chars().filter(|c| !c.is_control() && !c.is_whitespace()));
                    self.view.problem = None;
                    Action::Redraw
                }
                None => Action::None,
            },
        }
    }

    /// The name field loses focus when the window closes; keep what was typed.
    pub fn finish(&mut self, config: &mut Config) {
        if std::mem::take(&mut self.view.editing) == Some(Field::Name) && config.file_name.trim().is_empty() {
            config.file_name = Config::default().file_name;
        }
    }

    pub fn destroy(self) {
        if let Some(f) = self.fractional {
            f.destroy();
        }
        self.viewport.destroy();
    }
}

/// The icons of the nex apps, ready to draw; None is nexshot's own.
pub fn nex_icons() -> HashMap<Option<Target>, tiny_skia::Pixmap> {
    [
        (None, &include_bytes!("../data/icons/apps/nexshot.png")[..]),
        (Some(Target::Notes), &include_bytes!("../data/icons/apps/nexnotes.png")[..]),
        (Some(Target::Paper), &include_bytes!("../data/icons/apps/nexpaper.png")[..]),
        (Some(Target::Trans), &include_bytes!("../data/icons/apps/nextrans.png")[..]),
    ]
    .into_iter()
    .filter_map(|(t, png)| render::load_image(png).map(|img| (t, img)))
    .collect()
}

/// Opens the folder dialog of the desktop and waits for it.
pub fn pick_folder(current: std::path::PathBuf) -> Option<std::path::PathBuf> {
    let result = zbus::block_on(async {
        let mut request = ashpd::desktop::file_chooser::SelectedFiles::open_file()
            .title(tr(Text::ChooseFolder))
            .directory(true)
            .modal(true);
        if current.is_dir() {
            request = request.current_folder(&current)?;
        }
        let files = request.send().await?.response()?;
        Ok::<_, ashpd::Error>(files.uris().first().map(|u| u.as_str().to_string()))
    });
    match result {
        Ok(Some(uri)) => crate::capture::file_uri_to_path(&uri),
        Ok(None) => None,
        Err(e) => {
            if !matches!(e, ashpd::Error::Response(ashpd::desktop::ResponseError::Cancelled)) {
                log::warn!("folder dialog: {e}");
            }
            None
        }
    }
}

/// A key as shown: its kind (the prefix, `nn_api_`) and dots for the rest.
fn mask(key: &str) -> String {
    if key.is_empty() {
        return String::new();
    }
    let shown: String = key.chars().take(8).collect();
    format!("{shown}{}", "•".repeat(key.chars().count().saturating_sub(8).min(16)))
}

/// `/home/me/Pictures` → `~/Pictures`.
fn tilde(path: &std::path::Path) -> String {
    match dirs::home_dir().and_then(|h| path.strip_prefix(h).ok().map(|r| r.to_path_buf())) {
        Some(rest) if rest.as_os_str().is_empty() => "~".into(),
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

/// Cuts from the front so the end of a path, the part that matters, stays.
fn ellipsize_start(s: &str, max: f32, width: impl Fn(&str) -> f32) -> String {
    if width(s) <= max {
        return s.to_string();
    }
    let chars: Vec<char> = s.chars().collect();
    for start in 1..chars.len() {
        let candidate: String = std::iter::once('…').chain(chars[start..].iter().copied()).collect();
        if width(&candidate) <= max {
            return candidate;
        }
    }
    "…".into()
}

/// Cuts from the end, with "…", to fit `max`.
fn ellipsize_end(s: &str, max: f32, width: impl Fn(&str) -> f32) -> String {
    if width(s) <= max {
        return s.to_string();
    }
    let chars: Vec<char> = s.chars().collect();
    for end in (0..chars.len()).rev() {
        let candidate: String = chars[..end].iter().copied().chain(std::iter::once('…')).collect();
        if width(&candidate) <= max {
            return candidate;
        }
    }
    "…".into()
}

/// Word wrap at `max` width.
fn wrap(s: &str, max: f32, width: impl Fn(&str) -> f32) -> Vec<String> {
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in s.split(' ') {
        let candidate = if line.is_empty() { word.to_string() } else { format!("{line} {word}") };
        if width(&candidate) > max && !line.is_empty() {
            lines.push(std::mem::replace(&mut line, word.to_string()));
        } else {
            line = candidate;
        }
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Development aid: draws every page as the window would at scale 1.75,
    /// into PNGs in `NEXSHOT_PAGES=dir`, without opening a window.
    /// `NEXSHOT_PAGES=dir [NEXSHOT_LANG=en] cargo test pages -- --ignored`
    #[test]
    #[ignore]
    fn pages() {
        let dir = std::path::PathBuf::from(std::env::var("NEXSHOT_PAGES").expect("NEXSHOT_PAGES"));
        // NEXSHOT_LANG=en shows another language than the desktop's.
        crate::i18n::set_language(&std::env::var("NEXSHOT_LANG").unwrap_or_default());
        // NEXSHOT_LIGHT=1 draws the light look.
        crate::theme::set_light(std::env::var_os("NEXSHOT_LIGHT").is_some());
        let font = render::load_font();
        let mut config = Config::default();
        config.nexapps.set_url(Target::Trans, "https://nextrans.example.org".into());
        let mut view = View::new(ocr::installed_languages());
        // NEXSHOT_OWN_DECO=1: as on GNOME, with nexshot's own close button.
        view.own_decorations = std::env::var_os("NEXSHOT_OWN_DECO").is_some();
        // NEXSHOT_HOTKEY=ours|free|taken: who has the key on the Keys page.
        view.hotkey = match std::env::var("NEXSHOT_HOTKEY").as_deref() {
            Ok("ours") => crate::hotkey::State::Ours,
            Ok("free") => crate::hotkey::State::Free,
            Ok("taken") => crate::hotkey::State::Taken("Spectacle".into()),
            _ => crate::hotkey::State::Unknown,
        };
        let k = 1.75;
        let pages: Vec<(&str, Page, Option<Target>)> = vec![
            ("save", Page::Save, None),
            ("ocr", Page::Ocr, None),
            ("apps", Page::Apps, None),
            ("apps-open", Page::Apps, Some(Target::Trans)),
            ("apps-linked", Page::Apps, None),
            ("keys", Page::Keys, None),
            ("about", Page::About, None),
        ];
        view.height = view.needed_height(&config, font.as_ref()) as f32;
        for (name, page, open) in pages {
            view.open = open;
            view.page = page;
            view.keys = if name == "apps-linked" { HashSet::from([Target::Trans]) } else { HashSet::new() };
            view.problem = open.map(|_| "Der Schlüssel stimmt nicht.".into());
            view.draft_key = if open.is_some() { "ntr_abcdefghijklmnop".into() } else { String::new() };
            let (w, h) = ((WIDTH * k).ceil() as i32, (view.height * k).ceil() as i32);
            let mut data = vec![0u8; (w * h * 4) as usize];
            let bg = theme().bg;
            for px in data.chunks_exact_mut(4) {
                px.copy_from_slice(&[bg.2, bg.1, bg.0, 0xff]);
            }
            let mut c = Canvas { data: &mut data, width: w, height: h };
            view.paint(Some(&mut c), k, page, &config, font.as_ref());
            let png = crate::capture::encode_png(&data, w as u32, h as u32).expect("png");
            std::fs::write(dir.join(format!("{name}.png")), png).expect("write");
        }
    }

    #[test]
    fn long_paths_keep_their_end() {
        let w = |s: &str| s.chars().count() as f32;
        assert_eq!(ellipsize_start("~/Bilder", 20.0, w), "~/Bilder");
        assert_eq!(ellipsize_start("~/a/b/c/Screenshots", 12.0, w), "…Screenshots");
    }

    #[test]
    fn keys_show_only_their_kind() {
        assert_eq!(mask(""), "");
        assert_eq!(mask("nn_api_abcdefghijkl"), "nn_api_a•••••••••••");
        assert!(!mask("npk_secretsecretsecret").contains("secret"));
    }

    #[test]
    fn wrap_breaks_between_words() {
        let w = |s: &str| s.chars().count() as f32;
        assert_eq!(wrap("eins zwei drei", 9.0, w), vec!["eins zwei", "drei"]);
    }
}
