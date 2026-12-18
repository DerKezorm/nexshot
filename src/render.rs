//! Software drawing into `wl_shm` ARGB8888 buffers (bytes B, G, R, A).
//!
//! tiny-skia thinks in R, G, B, A. Shapes are drawn with red and blue swapped in
//! the colour, which lands them in the right channels; blending does not care.

use ab_glyph::{Font, FontVec, PxScale, ScaleFont};
use tiny_skia::{FillRule, Paint, PathBuilder, PixmapMut, Rect, Stroke, Transform};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RectI {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl RectI {
    pub fn from_corners(a: (i32, i32), b: (i32, i32)) -> Self {
        let (x0, x1) = (a.0.min(b.0), a.0.max(b.0));
        let (y0, y1) = (a.1.min(b.1), a.1.max(b.1));
        Self { x: x0, y: y0, w: x1 - x0, h: y1 - y0 }
    }
    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x && y >= self.y && x < self.x + self.w && y < self.y + self.h
    }
    pub fn clamp_to(&self, w: i32, h: i32) -> Self {
        let x0 = self.x.clamp(0, w);
        let y0 = self.y.clamp(0, h);
        let x1 = (self.x + self.w).clamp(0, w);
        let y1 = (self.y + self.h).clamp(0, h);
        Self { x: x0, y: y0, w: x1 - x0, h: y1 - y0 }
    }
}

/// An sRGB colour with straight alpha.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rgba(pub u8, pub u8, pub u8, pub u8);

pub const ACCENT: Rgba = Rgba(0x4c, 0x8d, 0xff, 0xff);
pub const PANEL: Rgba = Rgba(0x1e, 0x20, 0x24, 0xf2);
/// The thin light edge around panels, so they stand out on dark screens too.
pub const PANEL_EDGE: Rgba = Rgba(0xff, 0xff, 0xff, 0x38);
pub const PANEL_HOVER: Rgba = Rgba(0x3a, 0x3e, 0x46, 0xff);
pub const TEXT: Rgba = Rgba(0xf2, 0xf3, 0xf5, 0xff);
pub const WHITE: Rgba = Rgba(0xff, 0xff, 0xff, 0xff);

pub fn paint(c: Rgba) -> Paint<'static> {
    let mut p = Paint::default();
    p.set_color_rgba8(c.2, c.1, c.0, c.3);
    p.anti_alias = true;
    p
}

pub struct Canvas<'a> {
    pub data: &'a mut [u8],
    pub width: i32,
    pub height: i32,
}

impl<'a> Canvas<'a> {
    pub fn pixmap(&mut self) -> PixmapMut<'_> {
        PixmapMut::from_bytes(self.data, self.width as u32, self.height as u32).expect("canvas size")
    }

    /// Copies the rows of `r` from `src`, an image of the same size.
    pub fn copy_from(&mut self, src: &[u8], r: RectI) {
        let r = r.clamp_to(self.width, self.height);
        for y in r.y..r.y + r.h {
            let start = ((y * self.width + r.x) * 4) as usize;
            let end = start + (r.w * 4) as usize;
            self.data[start..end].copy_from_slice(&src[start..end]);
        }
    }

    /// A floating panel: dark, with a thin light edge `line` wide.
    pub fn panel(&mut self, r: RectI, radius: f32, line: f32) {
        self.fill_round_rect(r, radius, PANEL);
        let h = line / 2.0;
        if let Some(path) = round_rect(r.x as f32 + h, r.y as f32 + h, r.w as f32 - line, r.h as f32 - line, radius - h) {
            let stroke = Stroke { width: line, ..Stroke::default() };
            self.pixmap().stroke_path(&path, &paint(PANEL_EDGE), &stroke, Transform::identity(), None);
        }
    }

    pub fn fill_round_rect(&mut self, r: RectI, radius: f32, c: Rgba) {
        if let Some(path) = round_rect(r.x as f32, r.y as f32, r.w as f32, r.h as f32, radius) {
            self.pixmap().fill_path(&path, &paint(c), FillRule::Winding, Transform::identity(), None);
        }
    }

    /// A border drawn just outside `r`, `width` pixels thick.
    pub fn outline(&mut self, r: RectI, width: f32, c: Rgba) {
        let half = width / 2.0;
        if let Some(rect) = Rect::from_xywh(r.x as f32 - half, r.y as f32 - half, r.w as f32 + width, r.h as f32 + width) {
            let path = PathBuilder::from_rect(rect);
            let stroke = Stroke { width, ..Stroke::default() };
            self.pixmap().stroke_path(&path, &paint(c), &stroke, Transform::identity(), None);
        }
    }

    pub fn fill_rect_f(&mut self, x: f32, y: f32, w: f32, h: f32, c: Rgba) {
        if let Some(rect) = Rect::from_xywh(x, y, w, h) {
            self.pixmap().fill_rect(rect, &paint(c), Transform::identity(), None);
        }
    }

    pub fn fill_circle(&mut self, cx: f32, cy: f32, radius: f32, c: Rgba) {
        if let Some(path) = PathBuilder::from_circle(cx, cy, radius) {
            self.pixmap().fill_path(&path, &paint(c), FillRule::Winding, Transform::identity(), None);
        }
    }

    pub fn stroke_circle(&mut self, cx: f32, cy: f32, radius: f32, width: f32, c: Rgba) {
        if let Some(path) = PathBuilder::from_circle(cx, cy, radius) {
            let stroke = Stroke { width, ..Stroke::default() };
            self.pixmap().stroke_path(&path, &paint(c), &stroke, Transform::identity(), None);
        }
    }

    /// Draws a picture made by `load_image`, scaled to `size` × `size`.
    pub fn image(&mut self, img: &tiny_skia::Pixmap, x: f32, y: f32, size: f32) {
        let s = size / img.width().max(1) as f32;
        let paint = tiny_skia::PixmapPaint { quality: tiny_skia::FilterQuality::Bicubic, ..Default::default() };
        self.pixmap().draw_pixmap(0, 0, img.as_ref(), &paint, Transform::from_row(s, 0.0, 0.0, s, x, y), None);
    }

    /// Draws an icon given as line segments in a 24 × 24 box.
    pub fn icon(&mut self, icon: Icon, x: f32, y: f32, size: f32, c: Rgba) {
        let s = size / 24.0;
        let mut pb = PathBuilder::new();
        let add_rrect = |pb: &mut PathBuilder, x0: f32, y0: f32, w: f32, h: f32, r: f32| {
            if let Some(p) = round_rect(x + x0 * s, y + y0 * s, w * s, h * s, r * s) {
                pb.push_path(&p);
            }
        };
        let line = |pb: &mut PathBuilder, pts: &[(f32, f32)]| {
            pb.move_to(x + pts[0].0 * s, y + pts[0].1 * s);
            for p in &pts[1..] {
                pb.line_to(x + p.0 * s, y + p.1 * s);
            }
        };
        let mut fill: Option<PathBuilder> = None;
        match icon {
            Icon::Copy => {
                add_rrect(&mut pb, 8.0, 8.0, 12.0, 12.0, 2.0);
                line(&mut pb, &[(16.0, 8.0), (16.0, 6.0), (14.0, 4.0), (6.0, 4.0), (4.0, 6.0), (4.0, 14.0), (6.0, 16.0), (8.0, 16.0)]);
            }
            Icon::Save => {
                line(&mut pb, &[(12.0, 4.0), (12.0, 15.0)]);
                line(&mut pb, &[(7.5, 10.5), (12.0, 15.0), (16.5, 10.5)]);
                line(&mut pb, &[(4.0, 15.0), (4.0, 19.0), (5.0, 20.0), (19.0, 20.0), (20.0, 19.0), (20.0, 15.0)]);
            }
            Icon::Close => {
                line(&mut pb, &[(6.0, 6.0), (18.0, 18.0)]);
                line(&mut pb, &[(18.0, 6.0), (6.0, 18.0)]);
            }
            Icon::Select => {
                line(&mut pb, &[(6.0, 4.0), (6.0, 18.5), (10.0, 14.5), (13.0, 20.5), (15.5, 19.3), (12.5, 13.5), (18.0, 13.0), (6.0, 4.0)]);
            }
            Icon::Arrow => {
                line(&mut pb, &[(5.0, 19.0), (18.0, 6.0)]);
                line(&mut pb, &[(10.0, 5.5), (18.5, 5.5), (18.5, 14.0)]);
            }
            Icon::Rect => add_rrect(&mut pb, 4.5, 6.0, 15.0, 12.0, 1.5),
            Icon::Line => line(&mut pb, &[(5.0, 19.0), (19.0, 5.0)]),
            Icon::Magnify => {
                if let Some(p) = PathBuilder::from_circle(x + 10.0 * s, y + 10.0 * s, 6.5 * s) {
                    pb.push_path(&p);
                }
                line(&mut pb, &[(14.8, 14.8), (20.5, 20.5)]);
                line(&mut pb, &[(7.0, 10.0), (13.0, 10.0)]);
                line(&mut pb, &[(10.0, 7.0), (10.0, 13.0)]);
            }
            Icon::Spotlight => {
                // A frame with a lit window: the dark part is hatched.
                add_rrect(&mut pb, 3.0, 4.5, 18.0, 15.0, 2.0);
                add_rrect(&mut pb, 9.5, 9.0, 8.0, 6.5, 1.0);
                line(&mut pb, &[(3.5, 9.0), (7.5, 5.0)]);
                line(&mut pb, &[(3.5, 14.0), (9.5, 8.0)]);
                line(&mut pb, &[(4.5, 18.0), (9.5, 13.0)]);
            }
            Icon::Ellipse => {
                if let Some(p) = Rect::from_xywh(x + 3.5 * s, y + 6.0 * s, 17.0 * s, 12.0 * s).and_then(PathBuilder::from_oval) {
                    pb.push_path(&p);
                }
            }
            Icon::Blur => {
                // A drop, soft like the blur.
                pb.move_to(x + 12.0 * s, y + 3.5 * s);
                pb.line_to(x + 17.0 * s, y + 11.0 * s);
                pb.cubic_to(x + 19.5 * s, y + 15.0 * s, x + 16.5 * s, y + 20.5 * s, x + 12.0 * s, y + 20.5 * s);
                pb.cubic_to(x + 7.5 * s, y + 20.5 * s, x + 4.5 * s, y + 15.0 * s, x + 7.0 * s, y + 11.0 * s);
                pb.close();
                line(&mut pb, &[(9.5, 15.5), (10.5, 17.5)]);
            }
            Icon::Pen => {
                line(&mut pb, &[(4.0, 20.0), (5.0, 15.5), (15.5, 5.0), (19.0, 8.5), (8.5, 19.0), (4.0, 20.0)]);
                line(&mut pb, &[(13.0, 7.5), (16.5, 11.0)]);
            }
            Icon::Marker => {
                line(&mut pb, &[(9.0, 15.0), (16.5, 4.5), (20.0, 7.5), (12.0, 17.5), (9.0, 15.0)]);
                line(&mut pb, &[(9.0, 15.0), (7.0, 19.0), (10.0, 19.0), (12.0, 17.5)]);
                line(&mut pb, &[(3.0, 21.0), (21.0, 21.0)]);
            }
            Icon::Text => {
                line(&mut pb, &[(5.0, 7.0), (5.0, 5.0), (19.0, 5.0), (19.0, 7.0)]);
                line(&mut pb, &[(12.0, 5.0), (12.0, 19.0)]);
                line(&mut pb, &[(9.0, 19.0), (15.0, 19.0)]);
            }
            Icon::Number => {
                if let Some(p) = PathBuilder::from_circle(x + 12.0 * s, y + 12.0 * s, 8.0 * s) {
                    pb.push_path(&p);
                }
                line(&mut pb, &[(10.5, 9.5), (12.5, 8.0), (12.5, 16.0)]);
            }
            Icon::Pixelate => {
                add_rrect(&mut pb, 4.0, 4.0, 16.0, 16.0, 2.0);
                let mut f = PathBuilder::new();
                for (cx, cy) in [(4.0, 4.0), (12.0, 4.0), (8.0, 8.0), (16.0, 8.0), (4.0, 12.0), (12.0, 12.0), (8.0, 16.0), (16.0, 16.0)] {
                    if let Some(r) = Rect::from_xywh(x + cx * s, y + cy * s, 4.0 * s, 4.0 * s) {
                        f.push_rect(r);
                    }
                }
                fill = Some(f);
            }
            Icon::Undo | Icon::Redo => {
                let m = |px: f32| if icon == Icon::Redo { 24.0 - px } else { px };
                pb.move_to(x + m(6.0) * s, y + 10.0 * s);
                pb.line_to(x + m(15.0) * s, y + 10.0 * s);
                pb.cubic_to(x + m(22.0) * s, y + 10.0 * s, x + m(22.0) * s, y + 19.0 * s, x + m(15.0) * s, y + 19.0 * s);
                pb.line_to(x + m(10.0) * s, y + 19.0 * s);
                line(&mut pb, &[(m(10.0), 5.5), (m(5.5), 10.0), (m(10.0), 14.5)]);
            }
            Icon::Ocr => {
                line(&mut pb, &[(4.0, 8.0), (4.0, 4.0), (8.0, 4.0)]);
                line(&mut pb, &[(16.0, 4.0), (20.0, 4.0), (20.0, 8.0)]);
                line(&mut pb, &[(20.0, 16.0), (20.0, 20.0), (16.0, 20.0)]);
                line(&mut pb, &[(8.0, 20.0), (4.0, 20.0), (4.0, 16.0)]);
                line(&mut pb, &[(8.0, 9.0), (16.0, 9.0)]);
                line(&mut pb, &[(8.0, 12.0), (16.0, 12.0)]);
                line(&mut pb, &[(8.0, 15.0), (13.0, 15.0)]);
            }
            Icon::Video => {
                add_rrect(&mut pb, 3.0, 6.5, 13.0, 11.0, 2.5);
                line(&mut pb, &[(16.0, 10.5), (21.0, 7.5), (21.0, 16.5), (16.0, 13.5)]);
            }
            Icon::SaveAs => {
                // A folder with an arrow into it.
                line(&mut pb, &[(3.5, 7.0), (3.5, 18.5), (4.5, 19.5), (19.5, 19.5), (20.5, 18.5), (20.5, 9.5), (19.5, 8.5), (11.5, 8.5), (9.5, 6.0), (4.5, 6.0), (3.5, 7.0)]);
                line(&mut pb, &[(12.0, 10.5), (12.0, 16.5)]);
                line(&mut pb, &[(9.5, 14.0), (12.0, 16.5), (14.5, 14.0)]);
            }
            Icon::Settings => {
                if let Some(p) = PathBuilder::from_circle(x + 12.0 * s, y + 12.0 * s, 3.0 * s) {
                    pb.push_path(&p);
                }
                if let Some(p) = PathBuilder::from_circle(x + 12.0 * s, y + 12.0 * s, 6.5 * s) {
                    pb.push_path(&p);
                }
                for k in 0..8 {
                    let a = k as f32 * std::f32::consts::FRAC_PI_4;
                    let (dx, dy) = (a.cos(), a.sin());
                    line(&mut pb, &[(12.0 + dx * 6.5, 12.0 + dy * 6.5), (12.0 + dx * 9.0, 12.0 + dy * 9.0)]);
                }
            }
            Icon::Back => {
                line(&mut pb, &[(19.0, 12.0), (5.5, 12.0)]);
                line(&mut pb, &[(11.0, 6.5), (5.5, 12.0), (11.0, 17.5)]);
            }
            Icon::SelectAll => {
                add_rrect(&mut pb, 3.5, 3.5, 17.0, 17.0, 2.5);
                let mut f = PathBuilder::new();
                for (lx, ly, lw) in [(7.0, 7.5, 10.0), (7.0, 11.0, 10.0), (7.0, 14.5, 6.5)] {
                    if let Some(r) = Rect::from_xywh(x + lx * s, y + ly * s, lw * s, 2.2 * s) {
                        f.push_rect(r);
                    }
                }
                fill = Some(f);
            }
            Icon::Stop => {
                let mut f = PathBuilder::new();
                if let Some(p) = round_rect(x + 6.0 * s, y + 6.0 * s, 12.0 * s, 12.0 * s, 2.0 * s) {
                    f.push_path(&p);
                }
                fill = Some(f);
            }
            Icon::Keys => {
                add_rrect(&mut pb, 2.5, 6.0, 19.0, 12.0, 2.5);
                for x in [6.0, 10.0, 14.0, 18.0] {
                    line(&mut pb, &[(x - 0.4, 10.0), (x + 0.4, 10.0)]);
                }
                line(&mut pb, &[(8.0, 14.2), (16.0, 14.2)]);
            }
            Icon::Speaker | Icon::SpeakerOff => {
                // A loudspeaker; on: two sound waves, off: struck through.
                line(&mut pb, &[(3.5, 9.5), (7.0, 9.5), (12.0, 5.0), (12.0, 19.0), (7.0, 14.5), (3.5, 14.5), (3.5, 9.5)]);
                if icon == Icon::Speaker {
                    pb.move_to(x + 15.5 * s, y + 9.0 * s);
                    pb.quad_to(x + 17.5 * s, y + 12.0 * s, x + 15.5 * s, y + 15.0 * s);
                    pb.move_to(x + 18.0 * s, y + 6.5 * s);
                    pb.quad_to(x + 21.5 * s, y + 12.0 * s, x + 18.0 * s, y + 17.5 * s);
                } else {
                    line(&mut pb, &[(3.0, 3.0), (21.0, 21.0)]);
                }
            }
            Icon::Mic | Icon::MicOff => {
                // A microphone on its stand; off: struck through.
                add_rrect(&mut pb, 9.0, 3.0, 6.0, 11.0, 3.0);
                pb.move_to(x + 5.5 * s, y + 11.0 * s);
                pb.quad_to(x + 5.5 * s, y + 17.5 * s, x + 12.0 * s, y + 17.5 * s);
                pb.quad_to(x + 18.5 * s, y + 17.5 * s, x + 18.5 * s, y + 11.0 * s);
                line(&mut pb, &[(12.0, 17.5), (12.0, 21.0)]);
                if icon == Icon::MicOff {
                    line(&mut pb, &[(3.0, 3.0), (21.0, 21.0)]);
                }
            }
            Icon::Qr => {
                // Three finder squares and a few modules.
                add_rrect(&mut pb, 3.5, 3.5, 7.0, 7.0, 1.5);
                add_rrect(&mut pb, 13.5, 3.5, 7.0, 7.0, 1.5);
                add_rrect(&mut pb, 3.5, 13.5, 7.0, 7.0, 1.5);
                line(&mut pb, &[(14.0, 14.0), (14.0, 17.0)]);
                line(&mut pb, &[(17.0, 14.0), (20.5, 14.0)]);
                line(&mut pb, &[(17.5, 17.5), (17.5, 20.5), (20.5, 20.5)]);
            }
            Icon::Fill => {
                // A box, its lower half filled.
                add_rrect(&mut pb, 4.5, 4.5, 15.0, 15.0, 2.0);
                let mut f = PathBuilder::new();
                if let Some(p) = round_rect(x + 4.5 * s, y + 12.0 * s, 15.0 * s, 7.5 * s, 2.0 * s) {
                    f.push_path(&p);
                }
                fill = Some(f);
            }
            Icon::Pin => {
                // A push pin: head, body, point.
                line(&mut pb, &[(9.0, 3.5), (15.0, 3.5)]);
                line(&mut pb, &[(10.0, 3.5), (10.0, 9.0), (6.5, 13.5), (17.5, 13.5), (14.0, 9.0), (14.0, 3.5)]);
                line(&mut pb, &[(12.0, 13.5), (12.0, 20.5)]);
            }
            Icon::Timer => {
                // A stopwatch: dial, crown, hand.
                if let Some(p) = PathBuilder::from_circle(x + 12.0 * s, y + 13.5 * s, 7.5 * s) {
                    pb.push_path(&p);
                }
                line(&mut pb, &[(10.0, 3.0), (14.0, 3.0)]);
                line(&mut pb, &[(12.0, 3.0), (12.0, 6.0)]);
                line(&mut pb, &[(12.0, 13.5), (12.0, 9.5)]);
                line(&mut pb, &[(18.0, 6.5), (19.5, 5.0)]);
            }
            Icon::Info => {
                // An i in a circle.
                if let Some(p) = PathBuilder::from_circle(x + 12.0 * s, y + 12.0 * s, 9.0 * s) {
                    pb.push_path(&p);
                }
                line(&mut pb, &[(12.0, 11.0), (12.0, 16.5)]);
                line(&mut pb, &[(12.0, 7.6), (12.0, 7.7)]);
            }
            Icon::Screen => {
                // A monitor on its stand.
                add_rrect(&mut pb, 2.5, 4.0, 19.0, 12.5, 2.0);
                line(&mut pb, &[(12.0, 16.5), (12.0, 19.5)]);
                line(&mut pb, &[(8.0, 19.5), (16.0, 19.5)]);
            }
            Icon::Send => {
                // A paper plane.
                line(&mut pb, &[(3.5, 11.0), (20.5, 3.5), (14.0, 20.5), (11.0, 13.0), (3.5, 11.0)]);
                line(&mut pb, &[(11.0, 13.0), (20.5, 3.5)]);
            }
            Icon::Scroll => {
                add_rrect(&mut pb, 6.0, 3.0, 12.0, 18.0, 2.0);
                line(&mut pb, &[(12.0, 7.0), (12.0, 17.0)]);
                line(&mut pb, &[(9.5, 14.5), (12.0, 17.0), (14.5, 14.5)]);
            }
        }
        if let Some(f) = fill.and_then(|f| f.finish()) {
            self.pixmap().fill_path(&f, &paint(c), FillRule::Winding, Transform::identity(), None);
        }
        if let Some(path) = pb.finish() {
            let stroke = Stroke {
                width: 1.8 * s,
                line_cap: tiny_skia::LineCap::Round,
                line_join: tiny_skia::LineJoin::Round,
                ..Stroke::default()
            };
            self.pixmap().stroke_path(&path, &paint(c), &stroke, Transform::identity(), None);
        }
    }

    /// Draws `text` with its baseline at `y`.
    pub fn text(&mut self, font: &FontVec, px: f32, x: f32, y: f32, text: &str, c: Rgba) {
        let scaled = font.as_scaled(em(font, px));
        let mut pen = x;
        let mut prev = None;
        for ch in text.chars() {
            let id = scaled.glyph_id(ch);
            if let Some(p) = prev {
                pen += scaled.kern(p, id);
            }
            let glyph = id.with_scale_and_position(scaled.scale(), ab_glyph::point(pen, y));
            pen += scaled.h_advance(id);
            prev = Some(id);
            let Some(outlined) = font.outline_glyph(glyph) else { continue };
            let b = outlined.px_bounds();
            let (w, h) = (self.width, self.height);
            let data = &mut *self.data;
            outlined.draw(|gx, gy, cov| {
                let px_x = b.min.x as i32 + gx as i32;
                let px_y = b.min.y as i32 + gy as i32;
                if px_x < 0 || px_y < 0 || px_x >= w || px_y >= h {
                    return;
                }
                let a = cov.clamp(0.0, 1.0) * c.3 as f32 / 255.0;
                let i = ((px_y * w + px_x) * 4) as usize;
                for (k, v) in [c.2, c.1, c.0].into_iter().enumerate() {
                    data[i + k] = (v as f32 * a + data[i + k] as f32 * (1.0 - a)).round() as u8;
                }
            });
        }
    }
}

pub fn text_width(font: &FontVec, px: f32, text: &str) -> f32 {
    let scaled = font.as_scaled(em(font, px));
    let mut w = 0.0;
    let mut prev = None;
    for ch in text.chars() {
        let id = scaled.glyph_id(ch);
        if let Some(p) = prev {
            w += scaled.kern(p, id);
        }
        w += scaled.h_advance(id);
        prev = Some(id);
    }
    w
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    Copy,
    Save,
    Close,
    Select,
    Arrow,
    Rect,
    Line,
    Ellipse,
    Blur,
    Spotlight,
    Magnify,
    Pen,
    Marker,
    Text,
    Number,
    Pixelate,
    Undo,
    Redo,
    Ocr,
    Video,
    Scroll,
    Stop,
    SaveAs,
    Settings,
    Back,
    SelectAll,
    Send,
    Keys,
    Screen,
    Info,
    Speaker,
    SpeakerOff,
    Mic,
    MicOff,
    Timer,
    Pin,
    Fill,
    Qr,
}

pub fn round_rect(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<tiny_skia::Path> {
    let r = r.min(w / 2.0).min(h / 2.0).max(0.0);
    let k = 0.552_284_8 * r;
    let mut pb = PathBuilder::new();
    pb.move_to(x + r, y);
    pb.line_to(x + w - r, y);
    pb.cubic_to(x + w - r + k, y, x + w, y + r - k, x + w, y + r);
    pb.line_to(x + w, y + h - r);
    pb.cubic_to(x + w, y + h - r + k, x + w - r + k, y + h, x + w - r, y + h);
    pb.line_to(x + r, y + h);
    pb.cubic_to(x + r - k, y + h, x, y + h - r + k, x, y + h - r);
    pb.line_to(x, y + r);
    pb.cubic_to(x, y + r - k, x + r - k, y, x + r, y);
    pb.close();
    pb.finish()
}

/// Darkens an image for the area outside the selection.
pub fn dimmed(src: &[u8]) -> Vec<u8> {
    src.iter()
        .enumerate()
        .map(|(i, &v)| if i % 4 == 3 { 255 } else { ((v as u16 * 115) / 255) as u8 })
        .collect()
}

/// Text sizes here are font sizes in pixels, like CSS: the em, not the line
/// height ab_glyph's `PxScale` means. Noto Sans' line is 1.36 em, so without
/// this every text came out about a quarter too small.
fn em(font: &FontVec, px: f32) -> PxScale {
    match font.units_per_em() {
        Some(upem) if upem > 0.0 => PxScale::from(px * font.height_unscaled() / upem),
        _ => PxScale::from(px),
    }
}

/// The family of the desktop's general font, when the desktop says (KDE).
fn desktop_family() -> Option<String> {
    let path = dirs::config_dir()?.join("kdeglobals");
    let text = std::fs::read_to_string(path).ok()?;
    let mut general = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            general = line == "[General]";
        } else if general {
            if let Some(value) = line.strip_prefix("font=") {
                return value.split(',').next().map(str::trim).filter(|f| !f.is_empty()).map(String::from);
            }
        }
    }
    None
}

/// Asks fontconfig for a font; with `family`, only if it has that family.
fn fc_font(pattern: &str, family: Option<&str>) -> Option<FontVec> {
    let out = std::process::Command::new("fc-match").args(["-f", "%{file}\n%{index}\n%{family}", pattern]).output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let mut lines = text.lines();
    let file = lines.next()?;
    let index = lines.next().and_then(|i| i.parse().ok()).unwrap_or(0);
    let found = lines.next().unwrap_or("");
    // fontconfig always answers; a stand-in for a missing family does not count.
    if family.is_some_and(|f| !found.split(',').any(|n| n.trim().eq_ignore_ascii_case(f))) {
        return None;
    }
    FontVec::try_from_vec_and_index(std::fs::read(file).ok()?, index).ok()
}

/// The desktop's font for labels: KDE's general font, else what fontconfig
/// calls sans-serif, else a known sans.
pub fn load_font() -> Option<FontVec> {
    if let Some(family) = desktop_family() {
        if let Some(font) = fc_font(&format!("{family}:weight=medium"), Some(&family)) {
            return Some(font);
        }
    }
    if let Some(font) = fc_font("sans-serif:weight=medium", None) {
        return Some(font);
    }
    let mut db = fontdb::Database::new();
    db.load_system_fonts();
    let names = ["Noto Sans", "Inter", "Cantarell", "DejaVu Sans", "Liberation Sans", "Ubuntu"];
    let families: Vec<_> = names.iter().map(|n| fontdb::Family::Name(n)).chain([fontdb::Family::SansSerif]).collect();
    let query = fontdb::Query { families: &families, weight: fontdb::Weight::MEDIUM, ..Default::default() };
    let id = db.query(&query)?;
    db.with_face_data(id, |data, index| FontVec::try_from_vec_and_index(data.to_vec(), index).ok())?
}

/// A PNG as a picture `Canvas::image` can draw: red and blue swapped, because
/// the canvas holds the bytes in the order of the Wayland buffer.
pub fn load_image(png: &[u8]) -> Option<tiny_skia::Pixmap> {
    let mut img = tiny_skia::Pixmap::decode_png(png).ok()?;
    for px in img.data_mut().chunks_exact_mut(4) {
        px.swap(0, 2);
    }
    Some(img)
}
