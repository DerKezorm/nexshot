//! What is on screen while a region is recorded or scrolled: a frame just
//! outside the region and a small panel below it (time, Stop and Discard for a
//! video; size, Copy, Save, Save as and Discard for a scroll capture; a button
//! for each connected nex app in both). Both stay outside the region where they
//! can, so the recording does not show them. Sending turns the panel into a
//! title field. Before a video starts, where sound can be recorded, the panel
//! waits with Record and switches for the computer's sound and the microphone.

use std::collections::HashMap;
use std::time::Duration;

use ab_glyph::FontVec;

use crate::drawers::{List, Picker};
use crate::i18n::{Text, tr};
use crate::nexapps::Target;
use crate::record::Sound;
use crate::render::{self, Canvas, Icon, RectI, Rgba};
use crate::theme::theme;

pub const RED: Rgba = Rgba(0xe5, 0x3e, 0x3e, 0xff);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecButton {
    /// Start the video (the panel waits before it).
    Record,
    SoundSystem,
    SoundMic,
    Stop,
    Discard,
    Copy,
    Save,
    SaveAs,
    /// Send to this app: asks for a title first.
    App(Target),
    /// The title field while sending.
    Field,
    /// A row of the list of drawers at the field.
    Drawer(usize),
    SendNow,
    /// Leave the title field.
    Back,
}

impl RecButton {
    fn icon(self) -> Icon {
        match self {
            RecButton::App(_) | RecButton::Field | RecButton::Drawer(_) | RecButton::SendNow => Icon::Send,
            RecButton::Back => Icon::Back,
            RecButton::Record => Icon::Video,
            RecButton::SoundSystem => Icon::Speaker,
            RecButton::SoundMic => Icon::Mic,
            RecButton::Stop => Icon::Stop,
            RecButton::Discard => Icon::Close,
            RecButton::Copy => Icon::Copy,
            RecButton::Save => Icon::Save,
            RecButton::SaveAs => Icon::SaveAs,
        }
    }

    fn label(self) -> Option<Text> {
        match self {
            RecButton::Record => Some(Text::RecStart),
            RecButton::SoundSystem => Some(Text::SoundSystem),
            RecButton::SoundMic => Some(Text::SoundMic),
            RecButton::Stop => Some(Text::RecStop),
            RecButton::Copy => Some(Text::Copy),
            RecButton::Save => Some(Text::Save),
            RecButton::SaveAs => Some(Text::SaveAs),
            RecButton::SendNow => Some(Text::Send),
            RecButton::Discard | RecButton::App(_) | RecButton::Field | RecButton::Drawer(_) | RecButton::Back => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Video,
    Scroll,
}

impl Mode {
    /// The panel's buttons: the mode's own, one per app, then Discard.
    fn buttons(self, apps: &[Target]) -> Vec<RecButton> {
        let mut b = match self {
            Mode::Video => vec![RecButton::Stop],
            Mode::Scroll => vec![RecButton::Copy, RecButton::Save, RecButton::SaveAs],
        };
        b.extend(apps.iter().map(|t| RecButton::App(*t)));
        b.push(RecButton::Discard);
        b
    }

    /// Before a video starts: Record, the two sound switches, Discard.
    fn ready_buttons() -> Vec<RecButton> {
        vec![RecButton::Record, RecButton::SoundSystem, RecButton::SoundMic, RecButton::Discard]
    }

    /// What a nex app has to take for this mode's result.
    pub fn mime(self) -> &'static str {
        match self {
            Mode::Video => "video/mp4",
            Mode::Scroll => "image/png",
        }
    }

    fn color(self) -> Rgba {
        match self {
            Mode::Video => RED,
            Mode::Scroll => render::ACCENT,
        }
    }
}

/// What the panel says on its left.
pub enum Status {
    /// Waiting for Record.
    Ready,
    /// Time since the first frame, None before it.
    Clock(Option<Duration>),
    /// Height of the joined image in pixels; nothing scrolled yet; scrolled too far.
    Scroll { rows: usize, moved: bool, lost: bool },
}

fn status_text(status: &Status) -> (String, bool) {
    match status {
        Status::Ready => (tr(Text::RecReady).into(), false),
        Status::Clock(e) => (e.map(clock).unwrap_or_else(|| "…".into()), false),
        Status::Scroll { lost: true, .. } => (tr(Text::ScrollLost).into(), true),
        Status::Scroll { moved: false, .. } => (tr(Text::ScrollHint).into(), false),
        Status::Scroll { rows, .. } => (format!("{} px", thousands(*rows)), false),
    }
}

/// 12345 → "12,345" in English, "12.345" in German.
fn thousands(n: usize) -> String {
    crate::i18n::thousands(n)
}

/// Pixels a logical length becomes at `scale`, rounded like KWin does.
fn pixels(logical: i32, scale: f64) -> i32 {
    (logical as f64 * scale).round() as i32
}

/// The region to record, in logical units of its output. It covers `sel`
/// (buffer pixels), starts and ends on whole screen pixels where it can, so
/// text stays sharp at fractional scales, and has an even size in pixels,
/// which H.264 needs. Returns (x, y, width, height).
pub fn logical_region(sel: RectI, scale: f64, out: (i32, i32)) -> (i32, i32, i32, i32) {
    let on_pixel = |v: i32| {
        let p = v as f64 * scale;
        (p - p.round()).abs() < 0.01
    };
    let axis = |start: i32, len: i32, out_len: i32| -> (i32, i32) {
        let mut a = ((start as f64 / scale).floor() as i32).clamp(0, out_len - 1);
        for _ in 0..8 {
            if a == 0 || on_pixel(a) {
                break;
            }
            a -= 1;
        }
        let b = ((start + len) as f64 / scale).ceil() as i32;
        let mut l = (b - a).clamp(1, out_len - a);
        for _ in 0..16 {
            if a + l >= out_len || (on_pixel(l) && pixels(l, scale) % 2 == 0) {
                break;
            }
            l += 1;
        }
        (a, l.min(out_len - a))
    };
    let (x, w) = axis(sel.x, sel.w, out.0);
    let (y, h) = axis(sel.y, sel.h, out.1);
    (x, y, w, h)
}

/// The size in pixels of a recorded region, even in both directions.
pub fn video_size(w: i32, h: i32, scale: f64) -> (u32, u32) {
    let even = |v: i32| (v.max(2) & !1) as u32;
    (even(pixels(w, scale)), even(pixels(h, scale)))
}

/// The title field of the panel while sending.
pub struct SendView<'a> {
    pub target: Target,
    pub text: &'a str,
    /// Sending, or waiting for the video to be written.
    pub busy: bool,
    /// The drawers to choose from, for nextrans.
    pub picker: Option<&'a Picker>,
}

/// The panel and its buttons, in buffer pixels.
pub struct Panel {
    pub rect: RectI,
    pub buttons: Vec<(RecButton, RectI)>,
    /// The drawers at the title field.
    pub list: Option<List>,
    status_x: f32,
}

/// Below the region, else above, else inside its bottom edge.
#[allow(clippy::too_many_arguments)]
pub fn panel_layout(
    mode: Mode,
    size: (i32, i32),
    region: RectI,
    scale: f32,
    font: Option<&FontVec>,
    apps: &[Target],
    send: Option<&SendView>,
    ready: Option<Sound>,
) -> Panel {
    let px = |v: f32| v * scale;
    let pad = px(6.0) as i32;
    let gap = px(2.0) as i32;
    let btn = px(36.0) as i32;
    let fpx = px(14.0);
    let text_w = |t: &str| font.map(|f| render::text_width(f, fpx, t)).unwrap_or(0.0);
    let status_w = match (send, mode) {
        // While sending: the app's icon and name.
        (Some(v), _) => text_w(v.target.id()) + px(10.0),
        (None, Mode::Video) => text_w("0:00:00").max(if ready.is_some() { text_w(tr(Text::RecReady)) } else { 0.0 }),
        (None, Mode::Scroll) => text_w(tr(Text::ScrollLost)).max(text_w(tr(Text::ScrollHint))).max(text_w("00.000 px")),
    };
    let status_w = (px(12.0 + 10.0 + 8.0 + 12.0) + status_w) as i32;
    let buttons = match (send, ready) {
        (Some(_), _) => vec![RecButton::Field, RecButton::SendNow, RecButton::Back],
        (None, Some(_)) => Mode::ready_buttons(),
        (None, None) => mode.buttons(apps),
    };
    let widths: Vec<(RecButton, i32)> = buttons
        .into_iter()
        .map(|b| {
            let w = match b {
                RecButton::Field => px(280.0) as i32,
                _ => b.label().map(|t| (px(12.0 + 20.0 + 8.0 + 14.0) + text_w(tr(t))) as i32).unwrap_or(btn),
            };
            (b, w)
        })
        .collect();
    let w = pad * 2 + status_w + widths.iter().map(|(_, w)| w + gap).sum::<i32>();
    let h = btn + 2 * pad;
    let margin = px(12.0) as i32;
    let mut y = region.y + region.h + margin;
    if y + h > size.1 {
        y = region.y - margin - h;
    }
    if y < 0 {
        y = region.y + region.h - margin - h;
    }
    let y = y.clamp(0, (size.1 - h).max(0));
    let x = (region.x + region.w / 2 - w / 2).clamp(0, (size.0 - w).max(0));
    let mut bx = x + pad + status_w + gap;
    let buttons: Vec<(RecButton, RectI)> = widths
        .into_iter()
        .map(|(b, bw)| {
            let r = RectI { x: bx, y: y + pad, w: bw, h: btn };
            bx += bw + gap;
            (b, r)
        })
        .collect();
    let rect = RectI { x, y, w, h };
    let field = buttons.iter().find(|(b, _)| *b == RecButton::Field).map(|(_, r)| *r);
    let list = match (send, field) {
        (Some(SendView { picker: Some(p), text, busy: false, .. }), Some(field)) => {
            Some(p.layout(text, field, rect, Some(region), size, scale))
        }
        _ => None,
    };
    Panel { rect, buttons, list, status_x: x as f32 + pad as f32 + px(12.0) }
}

impl Panel {
    /// The same panel `d` pixels further: a window holding only the panel
    /// draws it at its own top left corner.
    pub fn moved(&self, d: (i32, i32)) -> Panel {
        let m = |r: RectI| RectI { x: r.x + d.0, y: r.y + d.1, ..r };
        Panel {
            rect: m(self.rect),
            buttons: self.buttons.iter().map(|(b, r)| (*b, m(*r))).collect(),
            list: self.list.as_ref().map(|l| List { rect: m(l.rect), rows: l.rows.iter().map(|(n, r)| (*n, m(*r))).collect() }),
            status_x: self.status_x + d.0 as f32,
        }
    }

    /// The panel together with the list at its field.
    pub fn bounds(&self) -> RectI {
        let r = self.rect;
        self.list.as_ref().map_or(r, |l| {
            let l = l.rect;
            RectI::from_corners((r.x.min(l.x), r.y.min(l.y)), ((r.x + r.w).max(l.x + l.w), (r.y + r.h).max(l.y + l.h)))
        })
    }

    pub fn hit(&self, p: (i32, i32)) -> Option<RecButton> {
        if let Some(n) = self.list.as_ref().and_then(|l| l.hit(p)) {
            return Some(RecButton::Drawer(n));
        }
        self.buttons.iter().find(|(_, r)| r.contains(p.0, p.1)).map(|(b, _)| *b)
    }
}

pub fn clock(d: Duration) -> String {
    let s = d.as_secs();
    format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

/// Draws the frame around `region` and the panel onto a cleared canvas.
/// `busy` greys the buttons out while a result is being written.
#[allow(clippy::too_many_arguments)]
pub fn draw(
    c: &mut Canvas,
    mode: Mode,
    region: RectI,
    panel: &Panel,
    scale: f32,
    font: Option<&FontVec>,
    status: &Status,
    hover: Option<RecButton>,
    busy: bool,
    send: Option<&SendView>,
    ready: Option<Sound>,
    icons: &HashMap<Option<Target>, tiny_skia::Pixmap>,
) {
    let px = |v: f32| v * scale;
    let gap = px(3.0).ceil() as i32;
    let frame = RectI { x: region.x - gap, y: region.y - gap, w: region.w + 2 * gap, h: region.h + 2 * gap };
    c.outline(frame, px(2.0).max(1.0), mode.color());

    c.panel(panel.rect, px(10.0), px(1.0));
    let cy = (panel.rect.y + panel.rect.h / 2) as f32;
    let fpx = px(14.0);
    let (text, warn) = match send {
        Some(v) => (v.target.id().to_string(), false),
        None => status_text(status),
    };
    match status {
        _ if send.is_some() => {
            let isz = px(22.0);
            if let Some(img) = send.and_then(|v| icons.get(&Some(v.target))) {
                c.image(img, panel.status_x - px(4.0), cy - isz / 2.0, isz);
            }
        }
        Status::Ready => c.fill_circle(panel.status_x + px(5.0), cy, px(5.0), RED),
        Status::Clock(elapsed) => {
            let blink = elapsed.is_none_or(|e| e.as_secs() % 2 == 0);
            let dot = if blink { RED } else { Rgba(0xe5, 0x3e, 0x3e, 0x66) };
            c.fill_circle(panel.status_x + px(5.0), cy, px(5.0), dot);
        }
        Status::Scroll { .. } => {
            let isz = px(18.0);
            c.icon(Icon::Scroll, panel.status_x - px(4.0), cy - isz / 2.0, isz, if warn { RED } else { render::ACCENT });
        }
    }
    if let Some(font) = font {
        let tx = panel.status_x + if send.is_some() { px(26.0) } else { px(18.0) };
        c.text(font, fpx, tx, cy + fpx * 0.36, &text, if warn { RED } else { theme().text });
    }
    let isz = px(20.0);
    let dim = theme().disabled;
    for &(b, r) in &panel.buttons {
        if hover == Some(b) && !busy && b != RecButton::Field {
            c.fill_round_rect(r, px(7.0), theme().panel_hover);
        }
        let ink = if busy { dim } else if matches!(b, RecButton::Stop | RecButton::Record) { RED } else { theme().text };
        match b {
            RecButton::App(t) => {
                if let Some(img) = icons.get(&Some(t)) {
                    let isz = px(24.0);
                    c.image(img, r.x as f32 + (r.w as f32 - isz) / 2.0, cy - isz / 2.0, isz);
                }
                continue;
            }
            RecButton::Field => {
                let inset = px(3.0) as i32;
                let field = RectI { x: r.x + inset, y: r.y + inset, w: r.w - 2 * inset, h: r.h - 2 * inset };
                c.fill_round_rect(field, px(6.0), theme().panel_field);
                let (Some(v), Some(font)) = (send, font) else { continue };
                let x0 = field.x as f32 + px(10.0);
                let room = field.w as f32 - px(24.0);
                let (shown, muted) = if v.busy {
                    (tr(Text::Sending).to_string(), true)
                } else if v.text.is_empty() {
                    (tr(field_text(v.target)).to_string(), true)
                } else {
                    // Long text shows its end, where typing happens.
                    let mut s = v.text.to_string();
                    while render::text_width(font, fpx, &s) > room && !s.is_empty() {
                        s.remove(0);
                    }
                    (s, false)
                };
                // An empty field's hint starts just after the caret.
                let tx = if muted && !v.busy { x0 + px(5.0) } else { x0 };
                c.text(font, fpx, tx, cy + fpx * 0.36, &shown, if muted { dim } else { theme().text });
                if !v.busy {
                    let cx = if muted { x0 } else { x0 + render::text_width(font, fpx, &shown) + px(1.0) };
                    c.fill_rect_f(cx, cy - px(9.0), px(1.6), px(18.0), theme().text);
                }
                continue;
            }
            RecButton::SoundSystem | RecButton::SoundMic => {
                // A switch: tinted and plain when on, struck through and dim when off.
                let sound = ready.unwrap_or_default();
                let on = if b == RecButton::SoundSystem { sound.system } else { sound.mic };
                let icon = match (b, on) {
                    (RecButton::SoundSystem, true) => Icon::Speaker,
                    (RecButton::SoundSystem, false) => Icon::SpeakerOff,
                    (_, true) => Icon::Mic,
                    (_, false) => Icon::MicOff,
                };
                if on {
                    c.fill_round_rect(r, px(7.0), theme().active);
                }
                let ink = if on { theme().text } else { theme().off };
                let ix = r.x as f32 + px(12.0);
                c.icon(icon, ix, cy - isz / 2.0, isz, ink);
                if let (Some(t), Some(font)) = (b.label(), font) {
                    c.text(font, fpx, ix + isz + px(8.0), cy + fpx * 0.36, tr(t), ink);
                }
                continue;
            }
            RecButton::SendNow => {
                // The app it goes to, then "Send".
                let ix = r.x as f32 + px(12.0);
                if let Some(img) = send.and_then(|v| icons.get(&Some(v.target))) {
                    c.image(img, ix, cy - isz / 2.0, isz);
                }
                if let Some(font) = font {
                    c.text(font, fpx, ix + isz + px(8.0), cy + fpx * 0.36, tr(Text::Send), if busy { dim } else { theme().text });
                }
                continue;
            }
            _ => {}
        }
        match (b.label(), font) {
            (Some(t), Some(font)) => {
                let ix = r.x as f32 + px(12.0);
                c.icon(b.icon(), ix, cy - isz / 2.0, isz, ink);
                let label_ink = if busy { dim } else { theme().text };
                c.text(font, fpx, ix + isz + px(8.0), cy + fpx * 0.36, tr(t), label_ink);
            }
            _ => c.icon(b.icon(), r.x as f32 + (r.w as f32 - isz) / 2.0, cy - isz / 2.0, isz, ink),
        }
    }

    if let (Some(list), Some(SendView { picker: Some(p), text, .. })) = (&panel.list, send) {
        let row = match hover {
            Some(RecButton::Drawer(n)) => Some(n),
            _ => None,
        };
        p.draw(c, list, text, row, scale, font);
    }

    // The tooltip for the hovered button, above or below the panel.
    let tip = match (hover, mode) {
        (Some(RecButton::Stop), _) => Some(tr(Text::RecStopTip).to_string()),
        (Some(RecButton::Record), _) => Some(tr(Text::RecStartTip).to_string()),
        (Some(RecButton::SoundSystem), _) => Some(tr(Text::SoundSystemTip).to_string()),
        (Some(RecButton::SoundMic), _) => Some(tr(Text::SoundMicTip).to_string()),
        (Some(RecButton::Discard), Mode::Video) => Some(tr(Text::RecDiscard).to_string()),
        (Some(RecButton::Discard), Mode::Scroll) => Some(tr(Text::ScrollDiscard).to_string()),
        (Some(RecButton::App(t)), _) => Some(tr(Text::SendTo).replace("{}", t.id())),
        (Some(RecButton::Back), Mode::Video) => Some(tr(Text::RecKeep).to_string()),
        (Some(RecButton::Back), Mode::Scroll) => Some(tr(Text::Back).to_string()),
        _ => None,
    };
    if let (Some(tip), Some(b), Some(font)) = (tip, hover, font) {
        let Some(&(_, r)) = panel.buttons.iter().find(|(x, _)| *x == b) else { return };
        let text = tip.as_str();
        let fpx = px(13.0);
        let tw = render::text_width(font, fpx, text);
        let (w, h) = ((tw + px(16.0)) as i32, px(26.0) as i32);
        let mut ty = panel.rect.y - h - px(6.0) as i32;
        if ty < 0 {
            ty = panel.rect.y + panel.rect.h + px(6.0) as i32;
        }
        let tx = (r.x + r.w / 2 - w / 2).clamp(0, (c.width - w).max(0));
        c.panel(RectI { x: tx, y: ty, w, h }, px(6.0), px(1.0));
        c.text(font, fpx, tx as f32 + px(8.0), ty as f32 + h as f32 * 0.5 + fpx * 0.36, text, theme().text);
    }
}

/// What the title field asks for.
pub fn field_text(t: Target) -> Text {
    match t {
        Target::Notes => Text::FieldNotes,
        Target::Paper => Text::FieldPaper,
        Target::Trans => Text::FieldTrans,
    }
}

/// The part of the canvas that changes from second to second: the rows of
/// the panel and its tooltip, across the whole width.
pub fn panel_damage(panel: &Panel, scale: f32, size: (i32, i32)) -> RectI {
    let m = (40.0 * scale) as i32;
    RectI { x: 0, y: panel.rect.y - m, w: size.0, h: panel.rect.h + 2 * m }.clamp_to(size.0, size.1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn region_covers_the_selection_with_even_pixels() {
        for &scale in &[1.0, 1.25, 1.5, 1.75, 2.0, 2.25, 3.0] {
            let out = (1646, 1029);
            let (ow, oh) = ((out.0 as f64 * scale) as i32, (out.1 as f64 * scale) as i32);
            for (x, y, w, h) in [(0, 0, 3, 3), (101, 77, 333, 211), (37, 13, 1001, 601), (ow - 9, oh - 7, 9, 7), (0, 0, ow, oh)] {
                let sel = RectI { x, y, w, h };
                let (lx, ly, lw, lh) = logical_region(sel, scale, out);
                assert!(lx >= 0 && ly >= 0 && lx + lw <= out.0 && ly + lh <= out.1, "inside the output at {scale}");
                assert!(lx as f64 * scale <= x as f64 + 1e-6, "left edge covered at {scale}");
                assert!(ly as f64 * scale <= y as f64 + 1e-6, "top edge covered at {scale}");
                assert!((lx + lw) as f64 * scale >= (x + w) as f64 - 1e-6, "right edge covered at {scale}");
                assert!((ly + lh) as f64 * scale >= (y + h) as f64 - 1e-6, "bottom edge covered at {scale}");
                if lx + lw < out.0 {
                    assert_eq!(pixels(lw, scale) % 2, 0, "even width at {scale} for {sel:?}");
                }
                if ly + lh < out.1 {
                    assert_eq!(pixels(lh, scale) % 2, 0, "even height at {scale} for {sel:?}");
                }
                for v in [lx, ly] {
                    let p = v as f64 * scale;
                    assert!((p - p.round()).abs() < 0.01, "starts on a pixel at {scale}: {v}");
                }
            }
        }
    }

    #[test]
    fn apps_sit_before_discard_and_sending_shows_the_field() {
        let apps = [Target::Notes, Target::Trans];
        assert_eq!(
            Mode::Video.buttons(&apps),
            [RecButton::Stop, RecButton::App(Target::Notes), RecButton::App(Target::Trans), RecButton::Discard]
        );
        assert_eq!(Mode::Scroll.buttons(&[]), [RecButton::Copy, RecButton::Save, RecButton::SaveAs, RecButton::Discard]);
        let region = RectI { x: 100, y: 100, w: 400, h: 300 };
        let view = SendView { target: Target::Notes, text: "", busy: false, picker: None };
        let panel = panel_layout(Mode::Video, (1600, 1000), region, 1.0, None, &apps, Some(&view), None);
        let kinds: Vec<RecButton> = panel.buttons.iter().map(|(b, _)| *b).collect();
        assert_eq!(kinds, [RecButton::Field, RecButton::SendNow, RecButton::Back]);
    }

    #[test]
    fn a_waiting_video_offers_record_and_the_sound_switches() {
        let region = RectI { x: 100, y: 100, w: 400, h: 300 };
        let panel = panel_layout(Mode::Video, (1600, 1000), region, 1.0, None, &[Target::Notes], None, Some(Sound::default()));
        let kinds: Vec<RecButton> = panel.buttons.iter().map(|(b, _)| *b).collect();
        assert_eq!(kinds, [RecButton::Record, RecButton::SoundSystem, RecButton::SoundMic, RecButton::Discard]);
    }

    /// Development aid: draws the panel in its states to PNGs in the folder
    /// NEXSHOT_PANELS, at scale 1.75, with all three apps connected.
    #[test]
    #[ignore]
    fn panels() {
        let dir = std::path::PathBuf::from(std::env::var("NEXSHOT_PANELS").expect("NEXSHOT_PANELS"));
        // NEXSHOT_LIGHT=1 draws the light look.
        crate::theme::set_light(std::env::var_os("NEXSHOT_LIGHT").is_some());
        let font = render::load_font();
        let icons = crate::settings::nex_icons();
        let k = 1.75;
        let (w, h) = ((1000.0 * k) as i32, (420.0 * k) as i32);
        let region = RectI { x: (100.0 * k) as i32, y: (20.0 * k) as i32, w: (800.0 * k) as i32, h: (120.0 * k) as i32 };
        let all = [Target::Notes, Target::Paper, Target::Trans];
        let video = [Target::Notes, Target::Trans];
        let typed = SendView { target: Target::Trans, text: "Fehler beim Speichern", busy: false, picker: None };
        let empty = SendView { target: Target::Notes, text: "", busy: false, picker: None };
        let busy = SendView { target: Target::Notes, text: "Ablauf", busy: true, picker: None };
        let drawer = |id, name: &str, owner: Option<&str>| crate::nexapps::Drawer { id, name: name.into(), owner: owner.map(Into::into) };
        let mut drawers = Picker::new();
        let all_drawers = vec![
            drawer(1, "Bildschirmfotos", None),
            drawer(2, "Fotos vom Sommerfest mit einem wirklich langen Namen", None),
            drawer(3, "Handbuch", None),
            drawer(4, "Fotos für die Familie", Some("Sam Okafor")),
        ];
        drawers.loaded(Ok(all_drawers.clone()), "");
        let mut found = Picker::new();
        found.loaded(Ok(all_drawers), "foto");
        let waiting = Picker::new();
        let choose = SendView { target: Target::Trans, text: "", busy: false, picker: Some(&drawers) };
        let filter = SendView { target: Target::Trans, text: "foto", busy: false, picker: Some(&found) };
        let fetching = SendView { target: Target::Trans, text: "", busy: false, picker: Some(&waiting) };
        let scrolled = || Status::Scroll { rows: 4321, moved: true, lost: false };
        let cases: Vec<(&str, Mode, &[Target], Option<&SendView>, Status, Option<RecButton>)> = vec![
            ("ready", Mode::Video, &video, None, Status::Ready, Some(RecButton::SoundMic)),
            ("video", Mode::Video, &video, None, Status::Clock(Some(Duration::from_secs(42))), Some(RecButton::App(Target::Trans))),
            ("scroll", Mode::Scroll, &all, None, Status::Scroll { rows: 4321, moved: true, lost: false }, Some(RecButton::Discard)),
            ("send-typed", Mode::Scroll, &all, Some(&typed), Status::Scroll { rows: 4321, moved: true, lost: false }, None),
            ("send-empty", Mode::Video, &video, Some(&empty), Status::Clock(None), Some(RecButton::Back)),
            ("drawers", Mode::Scroll, &all, Some(&choose), scrolled(), Some(RecButton::Drawer(2))),
            ("drawers-filter", Mode::Scroll, &all, Some(&filter), scrolled(), None),
            ("drawers-loading", Mode::Scroll, &all, Some(&fetching), scrolled(), None),
            ("send-busy", Mode::Video, &video, Some(&busy), Status::Clock(None), None),
        ];
        for (name, mode, apps, send, status, hover) in cases {
            let mut data = vec![0u8; (w * h * 4) as usize];
            for px in data.chunks_exact_mut(4) {
                px.copy_from_slice(&[0x1a, 0x18, 0x16, 0xff]);
            }
            let mut c = Canvas { data: &mut data, width: w, height: h };
            let ready = matches!(status, Status::Ready).then_some(Sound { system: true, mic: false });
            let panel = panel_layout(mode, (w, h), region, k, font.as_ref(), apps, send, ready);
            let busy = send.is_some_and(|v| v.busy);
            draw(&mut c, mode, region, &panel, k, font.as_ref(), &status, hover, busy, send, ready, &icons);
            let png = crate::capture::encode_png(&data, w as u32, h as u32).expect("png");
            std::fs::write(dir.join(format!("{name}.png")), png).expect("write");
        }
    }

    #[test]
    fn big_numbers_get_separators() {
        let sep = crate::i18n::tr(crate::i18n::Text::ThousandsSep);
        assert_eq!(thousands(7), "7");
        assert_eq!(thousands(999), "999");
        assert_eq!(thousands(1000), format!("1{sep}000"));
        assert_eq!(thousands(1234567), format!("1{sep}234{sep}567"));
    }

    #[test]
    fn clock_reads_like_a_clock() {
        assert_eq!(clock(Duration::from_secs(0)), "0:00:00");
        assert_eq!(clock(Duration::from_secs(75)), "0:01:15");
        assert_eq!(clock(Duration::from_secs(3_725)), "1:02:05");
    }
}
