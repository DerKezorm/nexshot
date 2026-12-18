//! Annotations drawn over the frozen image: arrows, lines, boxes, ellipses,
//! pen and marker strokes, text, numbered badges, pixelated and blurred areas.
//!
//! Shapes live in the output's buffer pixels and are drawn the same way into the
//! overlay and into the exported crop (with an offset), so what you see is what
//! you get.

use ab_glyph::FontVec;
use tiny_skia::{FillRule, LineCap, LineJoin, PathBuilder, Stroke, Transform};

use crate::render::{self, Canvas, Rgba};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    Select,
    Arrow,
    Line,
    Rect,
    Ellipse,
    Pen,
    Marker,
    Text,
    Number,
    Magnify,
    Spotlight,
    Pixelate,
    Blur,
}

impl Tool {
    pub const ALL: [Tool; 13] = [
        Tool::Select,
        Tool::Arrow,
        Tool::Line,
        Tool::Rect,
        Tool::Ellipse,
        Tool::Pen,
        Tool::Marker,
        Tool::Text,
        Tool::Number,
        Tool::Magnify,
        Tool::Spotlight,
        Tool::Pixelate,
        Tool::Blur,
    ];

    pub fn draws(self) -> bool {
        self != Tool::Select
    }
}

pub const COLORS: [Rgba; 6] = [
    Rgba(0xff, 0x3b, 0x30, 0xff),
    Rgba(0xff, 0xcc, 0x00, 0xff),
    Rgba(0x34, 0xc7, 0x59, 0xff),
    Rgba(0x0a, 0x84, 0xff, 0xff),
    Rgba(0xff, 0xff, 0xff, 0xff),
    Rgba(0x1c, 0x1c, 0x1e, 0xff),
];

/// Three sizes, in logical pixels: stroke, marker, text, badge radius, pixel block.
pub const SIZES: [[f32; 5]; 3] = [[2.0, 12.0, 16.0, 11.0, 6.0], [4.0, 18.0, 22.0, 14.0, 10.0], [7.0, 28.0, 32.0, 18.0, 16.0]];

pub type P = (f32, f32);

/// How much larger the lens shows its spot.
pub const ZOOM: f32 = 2.0;
/// The lens radius in badge radii, so the three sizes fit it too.
pub const LENS: f32 = 4.5;

#[derive(Clone, Debug, PartialEq)]
pub enum Shape {
    Arrow { from: P, to: P, color: Rgba, width: f32 },
    Line { from: P, to: P, color: Rgba, width: f32 },
    /// `fill`: filled with the colour, not only outlined.
    Rect { a: P, b: P, color: Rgba, width: f32, fill: bool },
    Ellipse { a: P, b: P, color: Rgba, width: f32, fill: bool },
    Pen { points: Vec<P>, color: Rgba, width: f32 },
    Marker { points: Vec<P>, color: Rgba, width: f32 },
    /// `fill`: on a box of the colour, in black or white, whichever reads.
    Text { pos: P, text: String, color: Rgba, size: f32, fill: bool },
    Number { center: P, n: u32, color: Rgba, radius: f32 },
    Pixelate { a: P, b: P, block: f32 },
    /// Soft, for calm; to hide something for good, pixelate it.
    Blur { a: P, b: P, radius: f32 },
    /// A round lens at `at` showing the spot `src` twice as large.
    Magnify { src: P, at: P, radius: f32, color: Rgba, width: f32 },
    /// Everything else in the picture goes darker; see `draw_spotlights`.
    Spotlight { a: P, b: P },
}

impl Shape {
    /// Too small to keep, like a click with the arrow tool.
    pub fn is_empty(&self) -> bool {
        let tiny = |a: P, b: P| (a.0 - b.0).abs() < 3.0 && (a.1 - b.1).abs() < 3.0;
        match self {
            Shape::Arrow { from, to, .. } | Shape::Line { from, to, .. } => tiny(*from, *to),
            Shape::Rect { a, b, .. }
            | Shape::Ellipse { a, b, .. }
            | Shape::Pixelate { a, b, .. }
            | Shape::Blur { a, b, .. }
            | Shape::Spotlight { a, b } => tiny(*a, *b),
            Shape::Pen { points, .. } | Shape::Marker { points, .. } => points.len() < 2,
            Shape::Text { text, .. } => text.trim().is_empty(),
            // A click without dragging puts the lens on the spot itself.
            Shape::Number { .. } | Shape::Magnify { .. } => false,
        }
    }

    /// Moves the free end of the shape being drawn.
    pub fn drag_to(&mut self, p: P) {
        match self {
            Shape::Arrow { to, .. } | Shape::Line { to, .. } | Shape::Magnify { at: to, .. } => *to = p,
            Shape::Rect { b, .. }
            | Shape::Ellipse { b, .. }
            | Shape::Pixelate { b, .. }
            | Shape::Blur { b, .. }
            | Shape::Spotlight { b, .. } => *b = p,
            Shape::Pen { points, .. } | Shape::Marker { points, .. } => {
                if points.last().is_none_or(|l| (l.0 - p.0).abs() + (l.1 - p.1).abs() >= 1.5) {
                    points.push(p);
                }
            }
            Shape::Text { .. } | Shape::Number { .. } => {}
        }
    }

    /// Like `drag_to`, held with Shift: lines in steps of 45 degrees, boxes
    /// and ellipses with equal sides.
    pub fn drag_to_even(&mut self, p: P) {
        let p = match self {
            Shape::Arrow { from, .. } | Shape::Line { from, .. } => {
                let (dx, dy) = (p.0 - from.0, p.1 - from.1);
                let len = dx.hypot(dy);
                let step = std::f32::consts::FRAC_PI_4;
                let angle = (dy.atan2(dx) / step).round() * step;
                (from.0 + len * angle.cos(), from.1 + len * angle.sin())
            }
            Shape::Rect { a, .. }
            | Shape::Ellipse { a, .. }
            | Shape::Pixelate { a, .. }
            | Shape::Blur { a, .. }
            | Shape::Spotlight { a, .. } => {
                let (dx, dy) = (p.0 - a.0, p.1 - a.1);
                let side = dx.abs().max(dy.abs());
                (a.0 + side.copysign(dx), a.1 + side.copysign(dy))
            }
            _ => p,
        };
        self.drag_to(p);
    }
}

/// A point of a shape that can be dragged on its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Handle {
    /// An arrow's tail, a line's start.
    From,
    /// An arrow's head, a line's end.
    To,
    /// A corner of the box a shape fills, clockwise from the top left.
    Corner(u8),
}

fn dist_to_segment(p: P, a: P, b: P) -> f32 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len2 = dx * dx + dy * dy;
    let t = if len2 > 0.0 { (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / len2).clamp(0.0, 1.0) } else { 0.0 };
    (p.0 - (a.0 + t * dx)).hypot(p.1 - (a.1 + t * dy))
}

/// About how far `p` is from the outline of the ellipse filling the box a, b.
fn dist_to_ellipse(p: P, a: P, b: P) -> f32 {
    let (cx, cy) = ((a.0 + b.0) / 2.0, (a.1 + b.1) / 2.0);
    let (rx, ry) = (((a.0 - b.0) / 2.0).abs().max(0.5), ((a.1 - b.1) / 2.0).abs().max(0.5));
    let (dx, dy) = (p.0 - cx, p.1 - cy);
    let d = dx.hypot(dy);
    if d < 0.001 {
        return rx.min(ry);
    }
    // Along the ray from the centre through p, the outline lies at d / k.
    let k = ((dx / rx).powi(2) + (dy / ry).powi(2)).sqrt();
    (d - d / k).abs()
}

/// Whether `p` lies inside the ellipse filling the box a, b.
fn ellipse_inside(p: P, a: P, b: P) -> bool {
    let (cx, cy) = ((a.0 + b.0) / 2.0, (a.1 + b.1) / 2.0);
    let (rx, ry) = (((a.0 - b.0) / 2.0).abs().max(0.5), ((a.1 - b.1) / 2.0).abs().max(0.5));
    ((p.0 - cx) / rx).powi(2) + ((p.1 - cy) / ry).powi(2) <= 1.0
}

/// The box a, b as x0, y0, x1, y1.
fn corners_box(a: P, b: P) -> (f32, f32, f32, f32) {
    (a.0.min(b.0), a.1.min(b.1), a.0.max(b.0), a.1.max(b.1))
}

/// The space around a text on a box, in text sizes.
const TEXT_PAD: f32 = 0.3;

fn corners(a: P, b: P) -> [P; 4] {
    let (x0, y0, x1, y1) = (a.0.min(b.0), a.1.min(b.1), a.0.max(b.0), a.1.max(b.1));
    [(x0, y0), (x1, y0), (x1, y1), (x0, y1)]
}

impl Shape {
    /// The smallest box around the shape: x0, y0, x1, y1.
    pub fn bounds(&self, font: Option<&FontVec>) -> (f32, f32, f32, f32) {
        let around = |pts: &mut dyn Iterator<Item = P>, pad: f32| {
            let mut b = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
            for p in pts {
                b = (b.0.min(p.0), b.1.min(p.1), b.2.max(p.0), b.3.max(p.1));
            }
            (b.0 - pad, b.1 - pad, b.2 + pad, b.3 + pad)
        };
        match self {
            Shape::Arrow { from, to, width, .. } => around(&mut [*from, *to].into_iter(), width * 2.5),
            Shape::Line { from, to, width, .. } => around(&mut [*from, *to].into_iter(), width / 2.0),
            Shape::Rect { a, b, width, .. } | Shape::Ellipse { a, b, width, .. } => {
                around(&mut [*a, *b].into_iter(), width / 2.0)
            }
            Shape::Pixelate { a, b, .. } | Shape::Blur { a, b, .. } | Shape::Spotlight { a, b } => {
                around(&mut [*a, *b].into_iter(), 0.0)
            }
            Shape::Pen { points, width, .. } | Shape::Marker { points, width, .. } => {
                around(&mut points.iter().copied(), width / 2.0)
            }
            Shape::Number { center, radius, .. } => (center.0 - radius, center.1 - radius, center.0 + radius, center.1 + radius),
            Shape::Magnify { src, at, radius, width, .. } => {
                let (r, s) = (radius + width / 2.0, radius / ZOOM + width / 2.0);
                (
                    (at.0 - r).min(src.0 - s),
                    (at.1 - r).min(src.1 - s),
                    (at.0 + r).max(src.0 + s),
                    (at.1 + r).max(src.1 + s),
                )
            }
            Shape::Text { pos, text, size, fill, .. } => {
                let lines = text.split('\n').count().max(1) as f32;
                let w = font
                    .map(|f| text.split('\n').map(|l| render::text_width(f, *size, l)).fold(0.0, f32::max))
                    .unwrap_or(size * 0.6 * text.chars().count() as f32);
                let pad = if *fill { size * TEXT_PAD } else { 0.0 };
                (pos.0 - pad, pos.1 - pad, pos.0 + w.max(size * 0.5) + pad, pos.1 + size * 1.2 + (lines - 1.0) * size * 1.25 + pad)
            }
        }
    }

    /// Whether a click at `p` hits the shape; `slack` is how far off a line may be.
    pub fn hit(&self, p: P, slack: f32, font: Option<&FontVec>) -> bool {
        let inside = |b: (f32, f32, f32, f32)| p.0 >= b.0 && p.0 <= b.2 && p.1 >= b.1 && p.1 <= b.3;
        match self {
            // Filled shapes are hit inside too.
            Shape::Rect { a, b, fill: true, .. } if inside(corners_box(*a, *b)) => true,
            Shape::Ellipse { a, b, fill: true, .. } if ellipse_inside(p, *a, *b) => true,
            Shape::Arrow { from, to, width, .. } | Shape::Line { from, to, width, .. } => {
                dist_to_segment(p, *from, *to) <= width / 2.0 + slack
            }
            Shape::Ellipse { a, b, width, .. } => dist_to_ellipse(p, *a, *b) <= width / 2.0 + slack,
            Shape::Rect { a, b, width, .. } => {
                let c = corners(*a, *b);
                (0..4).any(|i| dist_to_segment(p, c[i], c[(i + 1) % 4]) <= width / 2.0 + slack)
            }
            Shape::Pen { points, width, .. } | Shape::Marker { points, width, .. } => {
                points.windows(2).any(|w| dist_to_segment(p, w[0], w[1]) <= width / 2.0 + slack)
                    || points.first().is_some_and(|q| (q.0 - p.0).hypot(q.1 - p.1) <= width / 2.0 + slack)
            }
            Shape::Number { center, radius, .. } => (center.0 - p.0).hypot(center.1 - p.1) <= radius + slack,
            Shape::Magnify { src, at, radius, width, .. } => {
                (at.0 - p.0).hypot(at.1 - p.1) <= radius + width / 2.0 + slack
                    || ((src.0 - p.0).hypot(src.1 - p.1) - radius / ZOOM).abs() <= width / 2.0 + slack
            }
            Shape::Text { .. } | Shape::Pixelate { .. } | Shape::Blur { .. } => inside(self.bounds(font)),
            // Inside it is the picture itself; only its edge belongs to it.
            Shape::Spotlight { a, b } => {
                let c = corners(*a, *b);
                (0..4).any(|i| dist_to_segment(p, c[i], c[(i + 1) % 4]) <= slack * 2.0)
            }
        }
    }

    /// Moves the whole shape by `d`.
    pub fn translate(&mut self, d: P) {
        let mv = |q: &mut P| *q = (q.0 + d.0, q.1 + d.1);
        match self {
            Shape::Arrow { from, to, .. } | Shape::Line { from, to, .. } => {
                mv(from);
                mv(to);
            }
            Shape::Rect { a, b, .. }
            | Shape::Ellipse { a, b, .. }
            | Shape::Pixelate { a, b, .. }
            | Shape::Blur { a, b, .. }
            | Shape::Spotlight { a, b } => {
                mv(a);
                mv(b);
            }
            Shape::Pen { points, .. } | Shape::Marker { points, .. } => points.iter_mut().for_each(mv),
            Shape::Text { pos, .. } => mv(pos),
            Shape::Magnify { src, at, .. } => {
                mv(src);
                mv(at);
            }
            Shape::Number { center, .. } => mv(center),
        }
    }

    /// The points that can be dragged on their own: an arrow's ends, a
    /// rectangle's corners. Other shapes only move as a whole.
    pub fn handles(&self) -> Vec<(Handle, P)> {
        match self {
            Shape::Arrow { from, to, .. } | Shape::Line { from, to, .. } | Shape::Magnify { src: from, at: to, .. } => {
                vec![(Handle::From, *from), (Handle::To, *to)]
            }
            Shape::Rect { a, b, .. }
            | Shape::Ellipse { a, b, .. }
            | Shape::Pixelate { a, b, .. }
            | Shape::Blur { a, b, .. }
            | Shape::Spotlight { a, b } => {
                corners(*a, *b).into_iter().enumerate().map(|(i, c)| (Handle::Corner(i as u8), c)).collect()
            }
            _ => Vec::new(),
        }
    }

    /// Drags handle `h` to `p`; a corner keeps the opposite corner in place.
    pub fn set_handle(&mut self, h: Handle, p: P) {
        match (self, h) {
            (Shape::Arrow { from, .. } | Shape::Line { from, .. } | Shape::Magnify { src: from, .. }, Handle::From) => {
                *from = p
            }
            (Shape::Arrow { to, .. } | Shape::Line { to, .. } | Shape::Magnify { at: to, .. }, Handle::To) => *to = p,
            (
                Shape::Rect { a, b, .. }
                | Shape::Ellipse { a, b, .. }
                | Shape::Pixelate { a, b, .. }
                | Shape::Blur { a, b, .. }
                | Shape::Spotlight { a, b },
                Handle::Corner(i),
            ) => {
                let opposite = corners(*a, *b)[(i as usize + 2) % 4];
                *a = opposite;
                *b = p;
            }
            _ => {}
        }
    }

    /// Fills the shape or not, if it can be filled. True if it can.
    pub fn set_fill(&mut self, on: bool) -> bool {
        match self {
            Shape::Rect { fill, .. } | Shape::Ellipse { fill, .. } | Shape::Text { fill, .. } => {
                *fill = on;
                true
            }
            _ => false,
        }
    }

    /// Takes colour `c`; pixelation and blur have none.
    pub fn set_color(&mut self, c: Rgba) {
        match self {
            Shape::Arrow { color, .. }
            | Shape::Line { color, .. }
            | Shape::Rect { color, .. }
            | Shape::Ellipse { color, .. }
            | Shape::Magnify { color, .. }
            | Shape::Pen { color, .. }
            | Shape::Marker { color, .. }
            | Shape::Text { color, .. }
            | Shape::Number { color, .. } => *color = c,
            Shape::Pixelate { .. } | Shape::Blur { .. } | Shape::Spotlight { .. } => {}
        }
    }

    /// Takes the size of its kind from `sizes` (stroke, marker, text, badge
    /// radius, pixel block, in buffer pixels; a blur's radius is the block).
    pub fn set_size(&mut self, sizes: [f32; 5]) {
        match self {
            Shape::Arrow { width, .. }
            | Shape::Line { width, .. }
            | Shape::Rect { width, .. }
            | Shape::Ellipse { width, .. }
            | Shape::Pen { width, .. } => *width = sizes[0],
            Shape::Marker { width, .. } => *width = sizes[1],
            Shape::Text { size, .. } => *size = sizes[2],
            Shape::Number { radius, .. } => *radius = sizes[3],
            Shape::Pixelate { block, .. } => *block = sizes[4],
            Shape::Blur { radius, .. } => *radius = sizes[4],
            Shape::Spotlight { .. } => {}
            Shape::Magnify { radius, width, .. } => {
                *radius = sizes[3] * LENS;
                *width = sizes[0];
            }
        }
    }
}

/// The topmost shape a click at `p` hits.
pub fn shape_at(shapes: &[Shape], p: P, slack: f32, font: Option<&FontVec>) -> Option<usize> {
    shapes.iter().rposition(|s| s.hit(p, slack, font))
}

fn stroke(width: f32) -> Stroke {
    Stroke { width, line_cap: LineCap::Round, line_join: LineJoin::Round, ..Stroke::default() }
}

/// Draws `shape` with `off` subtracted from its coordinates. `caret` shows a
/// text cursor at the end of a text shape.
pub fn draw(c: &mut Canvas, shape: &Shape, off: P, font: Option<&FontVec>, caret: bool) {
    let t = Transform::from_translate(-off.0, -off.1);
    match shape {
        Shape::Arrow { from, to, color, width } => {
            let (dx, dy) = (to.0 - from.0, to.1 - from.1);
            let len = (dx * dx + dy * dy).sqrt().max(0.001);
            let (ux, uy) = (dx / len, dy / len);
            let head = (width * 4.5).max(12.0).min(len * 0.6);
            let half = head * 0.55;
            let base = (to.0 - ux * head * 0.85, to.1 - uy * head * 0.85);
            let mut pb = PathBuilder::new();
            pb.move_to(from.0, from.1);
            pb.line_to(base.0, base.1);
            if let Some(path) = pb.finish() {
                c.pixmap().stroke_path(&path, &render::paint(*color), &stroke(*width), t, None);
            }
            let mut pb = PathBuilder::new();
            pb.move_to(to.0, to.1);
            pb.line_to(to.0 - ux * head - uy * half, to.1 - uy * head + ux * half);
            pb.line_to(to.0 - ux * head + uy * half, to.1 - uy * head - ux * half);
            pb.close();
            if let Some(path) = pb.finish() {
                let mut pm = c.pixmap();
                pm.fill_path(&path, &render::paint(*color), FillRule::Winding, t, None);
                pm.stroke_path(&path, &render::paint(*color), &stroke(width * 0.5), t, None);
            }
        }
        Shape::Line { from, to, color, width } => {
            let mut pb = PathBuilder::new();
            pb.move_to(from.0, from.1);
            pb.line_to(to.0, to.1);
            if let Some(path) = pb.finish() {
                c.pixmap().stroke_path(&path, &render::paint(*color), &stroke(*width), t, None);
            }
        }
        Shape::Rect { a, b, color, width, fill } | Shape::Ellipse { a, b, color, width, fill } => {
            let (x0, y0, x1, y1) = (a.0.min(b.0), a.1.min(b.1), a.0.max(b.0), a.1.max(b.1));
            if let Some(rect) = tiny_skia::Rect::from_ltrb(x0, y0, x1.max(x0 + 1.0), y1.max(y0 + 1.0)) {
                let path = if matches!(shape, Shape::Ellipse { .. }) {
                    PathBuilder::from_oval(rect)
                } else {
                    Some(PathBuilder::from_rect(rect))
                };
                if let Some(path) = path {
                    if *fill {
                        c.pixmap().fill_path(&path, &render::paint(*color), FillRule::Winding, t, None);
                    }
                    c.pixmap().stroke_path(&path, &render::paint(*color), &stroke(*width), t, None);
                }
            }
        }
        Shape::Pen { points, color, width } | Shape::Marker { points, color, width } => {
            let marker = matches!(shape, Shape::Marker { .. });
            let Some(path) = smooth_path(points) else { return };
            let color = if marker { Rgba(color.0, color.1, color.2, 0x66) } else { *color };
            let mut st = stroke(*width);
            if marker {
                st.line_cap = LineCap::Square;
            }
            c.pixmap().stroke_path(&path, &render::paint(color), &st, t, None);
        }
        Shape::Text { pos, text, color, size, fill } => {
            let Some(font) = font else { return };
            let lh = size * 1.25;
            let (color, shadow) = if *fill {
                // The box in the colour, the letters in whatever reads on it.
                let (x0, y0, x1, y1) = shape.bounds(Some(font));
                if let Some(p) = render::round_rect(x0 - off.0, y0 - off.1, x1 - x0, y1 - y0, size * 0.25) {
                    c.pixmap().fill_path(&p, &render::paint(*color), FillRule::Winding, Transform::identity(), None);
                }
                let ink = if luminance(*color) > 0.6 { Rgba(0x1c, 0x1c, 0x1e, 0xff) } else { Rgba(255, 255, 255, 0xff) };
                (ink, Rgba(0, 0, 0, 0))
            } else {
                let shadow = if luminance(*color) > 0.5 { Rgba(0, 0, 0, 0xb0) } else { Rgba(255, 255, 255, 0xc0) };
                (*color, shadow)
            };
            let color = &color;
            let d = (size * 0.06).max(1.0);
            let mut last_end = (pos.0, pos.1 + size * 0.95);
            for (i, line) in text.split('\n').enumerate() {
                let x = pos.0 - off.0;
                let y = pos.1 - off.1 + size * 0.95 + i as f32 * lh;
                c.text(font, *size, x + d, y + d, line, shadow);
                c.text(font, *size, x, y, line, *color);
                last_end = (pos.0 + render::text_width(font, *size, line), pos.1 + size * 0.95 + i as f32 * lh);
            }
            if caret {
                let x = last_end.0 + size * 0.08 - off.0;
                let y = last_end.1 - off.1;
                c.fill_rect_f(x, y - size * 0.85, (size * 0.07).max(1.5), size * 1.05, *color);
            }
        }
        Shape::Number { center, n, color, radius } => {
            let (cx, cy) = (center.0 - off.0, center.1 - off.1);
            c.fill_circle(cx, cy, *radius, *color);
            c.stroke_circle(cx, cy, *radius, (radius * 0.12).max(1.0), Rgba(255, 255, 255, 0xff));
            if let Some(font) = font {
                let label = n.to_string();
                let fpx = radius * 0.95;
                let w = render::text_width(font, fpx, &label);
                let ink = if luminance(*color) > 0.6 { Rgba(0x1c, 0x1c, 0x1e, 0xff) } else { Rgba(255, 255, 255, 0xff) };
                c.text(font, fpx, cx - w / 2.0, cy + fpx * 0.36, &label, ink);
            }
        }
        Shape::Pixelate { a, b, block } => {
            let x0 = (a.0.min(b.0) - off.0).round() as i32;
            let y0 = (a.1.min(b.1) - off.1).round() as i32;
            let x1 = (a.0.max(b.0) - off.0).round() as i32;
            let y1 = (a.1.max(b.1) - off.1).round() as i32;
            pixelate(c, x0, y0, x1, y1, block.round().max(2.0) as i32);
        }
        Shape::Blur { a, b, radius } => {
            let x0 = (a.0.min(b.0) - off.0).round() as i32;
            let y0 = (a.1.min(b.1) - off.1).round() as i32;
            let x1 = (a.0.max(b.0) - off.0).round() as i32;
            let y1 = (a.1.max(b.1) - off.1).round() as i32;
            blur(c, x0, y0, x1, y1, radius.round().max(1.0) as usize);
        }
        Shape::Magnify { src, at, radius, color, width } => {
            let (sx, sy) = (src.0 - off.0, src.1 - off.1);
            let (ax, ay) = (at.0 - off.0, at.1 - off.1);
            magnify(c, (sx, sy), (ax, ay), *radius);
            // Apart from its spot, a ring marks the spot and a line joins them.
            let (dx, dy) = (ax - sx, ay - sy);
            let d = dx.hypot(dy);
            let small = radius / ZOOM;
            if d > radius + small {
                let (ux, uy) = (dx / d, dy / d);
                c.stroke_circle(sx, sy, small, width * 0.6, *color);
                let mut pb = PathBuilder::new();
                pb.move_to(sx + ux * small, sy + uy * small);
                pb.line_to(ax - ux * radius, ay - uy * radius);
                if let Some(path) = pb.finish() {
                    c.pixmap().stroke_path(&path, &render::paint(*color), &stroke(width * 0.6), Transform::identity(), None);
                }
            }
            c.stroke_circle(ax, ay, *radius, *width, *color);
        }
        // Drawn for all of them at once by `draw_spotlights`.
        Shape::Spotlight { .. } => {}
    }
}

/// Fills the circle of `radius` around `at` with the pixels around `src`,
/// ZOOM times larger and kept sharp (each pixel a block, not a blur).
fn magnify(c: &mut Canvas, src: P, at: P, radius: f32) {
    let (w, h) = (c.width, c.height);
    if w < 1 || h < 1 || radius < 1.0 {
        return;
    }
    // The spot first, so a lens over its own spot reads the picture, not itself.
    let half = (radius / ZOOM).ceil() as i32 + 1;
    let (sx0, sy0) = (src.0.floor() as i32 - half, src.1.floor() as i32 - half);
    let side = 2 * half + 1;
    let mut spot = vec![0u8; (side * side * 4) as usize];
    for y in 0..side {
        for x in 0..side {
            let (px, py) = ((sx0 + x).clamp(0, w - 1), (sy0 + y).clamp(0, h - 1));
            let k = ((py * w + px) * 4) as usize;
            let j = ((y * side + x) * 4) as usize;
            spot[j..j + 4].copy_from_slice(&c.data[k..k + 4]);
        }
    }
    let r = radius.ceil() as i32;
    let (cx, cy) = (at.0.round() as i32, at.1.round() as i32);
    for y in (cy - r).max(0)..(cy + r).min(h) {
        for x in (cx - r).max(0)..(cx + r).min(w) {
            let (dx, dy) = (x as f32 + 0.5 - at.0, y as f32 + 0.5 - at.1);
            if dx.hypot(dy) > radius {
                continue;
            }
            let fx = (src.0 + dx / ZOOM).floor() as i32 - sx0;
            let fy = (src.1 + dy / ZOOM).floor() as i32 - sy0;
            let j = ((fy.clamp(0, side - 1) * side + fx.clamp(0, side - 1)) * 4) as usize;
            let k = ((y * w + x) * 4) as usize;
            c.data[k..k + 4].copy_from_slice(&spot[j..j + 4]);
        }
    }
}

/// Darkens the area `x0, y0, x1, y1` (canvas pixels) except the holes of all
/// spotlights in `shapes`, so several light up together. Call it before the
/// shapes are drawn, so they stay bright on top.
pub fn draw_spotlights(c: &mut Canvas, shapes: &[Shape], off: P, area: (i32, i32, i32, i32)) {
    // Holes in canvas pixels, with a corner radius.
    let holes: Vec<(f32, f32, f32, f32, f32)> = shapes
        .iter()
        .filter_map(|s| match s {
            Shape::Spotlight { a, b } => {
                let (x0, y0) = (a.0.min(b.0) - off.0, a.1.min(b.1) - off.1);
                let (x1, y1) = (a.0.max(b.0) - off.0, a.1.max(b.1) - off.1);
                Some((x0, y0, x1, y1, ((x1 - x0).min(y1 - y0) * 0.12).min(14.0)))
            }
            _ => None,
        })
        .collect();
    if holes.is_empty() {
        return;
    }
    let (ax0, ay0) = (area.0.clamp(0, c.width), area.1.clamp(0, c.height));
    let (ax1, ay1) = (area.2.clamp(0, c.width), area.3.clamp(0, c.height));
    let lit = |x: f32, y: f32| {
        holes.iter().any(|&(x0, y0, x1, y1, r)| {
            if x < x0 || x > x1 || y < y0 || y > y1 {
                return false;
            }
            // In a corner square only the quarter circle counts.
            let cx = if x < x0 + r { x0 + r } else if x > x1 - r { x1 - r } else { return true };
            let cy = if y < y0 + r { y0 + r } else if y > y1 - r { y1 - r } else { return true };
            (x - cx).hypot(y - cy) <= r
        })
    };
    let w = c.width as usize;
    for y in ay0..ay1 {
        let row = y as usize * w * 4;
        for x in ax0..ax1 {
            if lit(x as f32 + 0.5, y as f32 + 0.5) {
                continue;
            }
            let k = row + x as usize * 4;
            for ch in 0..3 {
                c.data[k + ch] = (c.data[k + ch] as u32 * 100 / 256) as u8;
            }
        }
    }
}

/// A soft blur of the box, about a Gaussian of `radius`: the box is shrunk by
/// a factor first, blurred there with three box blurs and stretched back
/// smoothly, so even a whole screen takes a few milliseconds. Only pixels
/// inside the box are read, so nothing from outside bleeds in.
fn blur(c: &mut Canvas, x0: i32, y0: i32, x1: i32, y1: i32, radius: usize) {
    let (x0, y0) = (x0.clamp(0, c.width) as usize, y0.clamp(0, c.height) as usize);
    let (x1, y1) = (x1.clamp(0, c.width) as usize, y1.clamp(0, c.height) as usize);
    let (w, h) = (x1.saturating_sub(x0), y1.saturating_sub(y0));
    if w < 2 || h < 2 {
        return;
    }
    let stride = c.width as usize * 4;
    let mut f = (radius / 3).clamp(1, 16);
    while f > 1 && (w / f < 2 || h / f < 2) {
        f /= 2;
    }
    let (sw, sh) = (w.div_ceil(f), h.div_ceil(f));

    // Shrink: each small pixel is the mean of its f x f block.
    let mut small = vec![[0u32; 3]; sw * sh];
    let mut count = vec![0u32; sw * sh];
    for y in 0..h {
        let row = (y0 + y) * stride + x0 * 4;
        let srow = (y / f) * sw;
        for x in 0..w {
            let k = row + x * 4;
            let cell = &mut small[srow + x / f];
            cell[0] += c.data[k] as u32;
            cell[1] += c.data[k + 1] as u32;
            cell[2] += c.data[k + 2] as u32;
            count[srow + x / f] += 1;
        }
    }
    for (cell, n) in small.iter_mut().zip(&count) {
        cell.iter_mut().for_each(|v| *v /= (*n).max(1));
    }

    // Blur the small picture: three box passes each way.
    let r = ((radius as f32 / f as f32).round() as usize).max(1);
    let mut line: Vec<[u32; 3]> = Vec::with_capacity(sw.max(sh));
    let mut pass = |buf: &mut [[u32; 3]], at: usize, step: usize, n: usize| {
        let r = r.min(n - 1);
        line.clear();
        line.extend((0..n).map(|i| buf[at + i * step]));
        let get = |i: isize| line[i.clamp(0, n as isize - 1) as usize];
        let mut sum = [0u32; 3];
        for i in -(r as isize)..=(r as isize) {
            let p = get(i);
            (0..3).for_each(|k| sum[k] += p[k]);
        }
        let size = (2 * r + 1) as u32;
        for i in 0..n {
            buf[at + i * step] = [sum[0] / size, sum[1] / size, sum[2] / size];
            let (out, inn) = (get(i as isize - r as isize), get(i as isize + r as isize + 1));
            (0..3).for_each(|k| sum[k] = sum[k] + inn[k] - out[k]);
        }
    };
    for _ in 0..3 {
        for y in 0..sh {
            pass(&mut small, y * sw, 1, sw);
        }
        for x in 0..sw {
            pass(&mut small, x, sw, sh);
        }
    }

    // Stretch back, mixing the four nearest small pixels.
    let axis = |i: usize, n: usize| {
        let pos = ((i as f32 + 0.5) / f as f32 - 0.5).clamp(0.0, (n - 1) as f32);
        let lo = pos.floor() as usize;
        (lo, (lo + 1).min(n - 1), ((pos - lo as f32) * 256.0) as u32)
    };
    let xs: Vec<(usize, usize, u32)> = (0..w).map(|x| axis(x, sw)).collect();
    for y in 0..h {
        let (ya, yb, ty) = axis(y, sh);
        let (ra, rb) = (&small[ya * sw..(ya + 1) * sw], &small[yb * sw..(yb + 1) * sw]);
        let row = (y0 + y) * stride + x0 * 4;
        for (x, &(xa, xb, tx)) in xs.iter().enumerate() {
            let k = row + x * 4;
            for ch in 0..3 {
                let top = ra[xa][ch] * (256 - tx) + ra[xb][ch] * tx;
                let bottom = rb[xa][ch] * (256 - tx) + rb[xb][ch] * tx;
                c.data[k + ch] = ((top * (256 - ty) + bottom * ty) >> 16) as u8;
            }
        }
    }
}

fn luminance(c: Rgba) -> f32 {
    (0.2126 * c.0 as f32 + 0.7152 * c.1 as f32 + 0.0722 * c.2 as f32) / 255.0
}

/// A pen stroke through the midpoints, so it looks drawn rather than plotted.
fn smooth_path(points: &[P]) -> Option<tiny_skia::Path> {
    let first = *points.first()?;
    let mut pb = PathBuilder::new();
    pb.move_to(first.0, first.1);
    if points.len() == 1 {
        pb.line_to(first.0 + 0.1, first.1);
        return pb.finish();
    }
    for w in points.windows(2) {
        let mid = ((w[0].0 + w[1].0) / 2.0, (w[0].1 + w[1].1) / 2.0);
        pb.quad_to(w[0].0, w[0].1, mid.0, mid.1);
    }
    let last = points[points.len() - 1];
    pb.line_to(last.0, last.1);
    pb.finish()
}

/// Replaces each block with its average colour. Coarse enough that text below
/// cannot be read back.
fn pixelate(c: &mut Canvas, x0: i32, y0: i32, x1: i32, y1: i32, block: i32) {
    let (x0, y0) = (x0.clamp(0, c.width), y0.clamp(0, c.height));
    let (x1, y1) = (x1.clamp(0, c.width), y1.clamp(0, c.height));
    let w = c.width;
    let mut by = y0;
    while by < y1 {
        let bh = block.min(y1 - by);
        let mut bx = x0;
        while bx < x1 {
            let bw = block.min(x1 - bx);
            let mut sum = [0u32; 3];
            for y in by..by + bh {
                for x in bx..bx + bw {
                    let i = ((y * w + x) * 4) as usize;
                    for k in 0..3 {
                        sum[k] += c.data[i + k] as u32;
                    }
                }
            }
            let n = (bw * bh).max(1) as u32;
            let avg = [(sum[0] / n) as u8, (sum[1] / n) as u8, (sum[2] / n) as u8];
            for y in by..by + bh {
                for x in bx..bx + bw {
                    let i = ((y * w + x) * 4) as usize;
                    c.data[i..i + 3].copy_from_slice(&avg);
                }
            }
            bx += block;
        }
        by += block;
    }
}

/// The topmost number badge under `p`, if any.
pub fn number_at(shapes: &[Shape], p: P) -> Option<usize> {
    shapes.iter().rposition(|s| match s {
        Shape::Number { center, radius, .. } => (center.0 - p.0).hypot(center.1 - p.1) <= radius * 1.1,
        _ => false,
    })
}

/// Takes number badge `i` away; the ones after it move down by one.
pub fn remove_number(shapes: &mut Vec<Shape>, i: usize) {
    let Some(Shape::Number { n: gone, .. }) = shapes.get(i).cloned() else { return };
    shapes.remove(i);
    for s in shapes.iter_mut() {
        if let Shape::Number { n, .. } = s {
            if *n > gone {
                *n -= 1;
            }
        }
    }
}

/// The number the next badge gets.
pub fn next_number(shapes: &[Shape]) -> u32 {
    shapes.iter().filter_map(|s| if let Shape::Number { n, .. } = s { Some(*n) } else { None }).max().unwrap_or(0) + 1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shapes_are_hit_on_their_lines_and_move_by_their_handles() {
        let red = Rgba(255, 0, 0, 255);
        let arrow = Shape::Arrow { from: (0.0, 0.0), to: (100.0, 0.0), color: red, width: 4.0 };
        let rect = Shape::Rect { a: (200.0, 200.0), b: (300.0, 260.0), color: red, width: 4.0, fill: false };
        let shapes = vec![arrow.clone(), rect.clone()];
        assert_eq!(shape_at(&shapes, (50.0, 5.0), 4.0, None), Some(0));
        assert_eq!(shape_at(&shapes, (50.0, 20.0), 4.0, None), None);
        // A rectangle is hit on its outline, not in its middle.
        assert_eq!(shape_at(&shapes, (300.0, 230.0), 4.0, None), Some(1));
        assert_eq!(shape_at(&shapes, (250.0, 230.0), 4.0, None), None);

        let mut moved = arrow.clone();
        moved.translate((10.0, 20.0));
        assert_eq!(moved, Shape::Arrow { from: (10.0, 20.0), to: (110.0, 20.0), color: red, width: 4.0 });
        moved.set_handle(Handle::To, (50.0, 80.0));
        assert_eq!(moved.handles(), vec![(Handle::From, (10.0, 20.0)), (Handle::To, (50.0, 80.0))]);

        // Dragging the bottom right corner keeps the top left one.
        let mut r = rect.clone();
        r.set_handle(Handle::Corner(2), (350.0, 300.0));
        assert_eq!(r.handles()[0].1, (200.0, 200.0));
        assert_eq!(r.handles()[2].1, (350.0, 300.0));

        r.set_color(Rgba(0, 0, 255, 255));
        r.set_size([7.0, 28.0, 32.0, 18.0, 16.0]);
        assert_eq!(r, Shape::Rect { a: (200.0, 200.0), b: (350.0, 300.0), color: Rgba(0, 0, 255, 255), width: 7.0, fill: false });
    }

    #[test]
    fn an_ellipse_is_hit_on_its_outline_and_shift_makes_it_round() {
        let red = Rgba(255, 0, 0, 255);
        let e = Shape::Ellipse { a: (0.0, 0.0), b: (200.0, 100.0), color: red, width: 4.0, fill: false };
        assert!(e.hit((100.0, 1.0), 3.0, None), "top");
        assert!(e.hit((199.0, 50.0), 3.0, None), "right");
        assert!(!e.hit((100.0, 50.0), 3.0, None), "middle");
        // The box's corner lies well outside the outline.
        assert!(!e.hit((2.0, 2.0), 3.0, None), "corner");
        // From inside, the distance along the ray to the outline.
        assert!((dist_to_ellipse((100.0, 30.0), (0.0, 0.0), (200.0, 100.0)) - 30.0).abs() < 0.01);
        assert!((dist_to_ellipse((150.0, 50.0), (0.0, 0.0), (200.0, 100.0)) - 50.0).abs() < 0.01);

        let mut round = Shape::Ellipse { a: (10.0, 10.0), b: (10.0, 10.0), color: red, width: 4.0, fill: false };
        round.drag_to_even((110.0, 40.0));
        assert_eq!(round, Shape::Ellipse { a: (10.0, 10.0), b: (110.0, 110.0), color: red, width: 4.0, fill: false });
        round.drag_to_even((-50.0, 30.0));
        assert_eq!(round, Shape::Ellipse { a: (10.0, 10.0), b: (-50.0, 70.0), color: red, width: 4.0, fill: false });

        let mut line = Shape::Line { from: (0.0, 0.0), to: (0.0, 0.0), color: red, width: 2.0 };
        line.drag_to_even((100.0, 8.0));
        let Shape::Line { to, .. } = line else { unreachable!() };
        assert!((to.1).abs() < 0.01 && (to.0 - 100.3).abs() < 0.1, "flat: {to:?}");
        line.drag_to_even((60.0, 50.0));
        let Shape::Line { to, .. } = line else { unreachable!() };
        assert!((to.0 - to.1).abs() < 0.01, "diagonal: {to:?}");
    }

    #[test]
    fn blur_softens_inside_its_box_and_leaves_the_rest() {
        // Black and white stripes, 4 pixels each, on a 40 x 20 canvas:
        // upright ones need the blur across, lying ones the blur down.
        let (w, h) = (40, 20);
        let stripes = |upright: bool| -> Vec<u8> {
            (0..w * h)
                .flat_map(|i| {
                    let along = if upright { i % w } else { i / w };
                    let v = if (along / 4) % 2 == 0 { 0 } else { 255 };
                    [v, v, v, 255]
                })
                .collect()
        };
        let mut lying = stripes(false);
        let mut c = Canvas { data: &mut lying, width: w as i32, height: h as i32 };
        draw(&mut c, &Shape::Blur { a: (8.0, 4.0), b: (32.0, 16.0), radius: 3.0 }, (0.0, 0.0), None, false);
        let column: Vec<u8> = (8..12).map(|y| lying[(y * w + 20) * 4]).collect();
        assert!(column.iter().all(|v| (60..=195).contains(v)), "lying: {column:?}");

        let mut px = stripes(true);
        let before = px.clone();
        let mut c = Canvas { data: &mut px, width: w as i32, height: h as i32 };
        let blur = Shape::Blur { a: (8.0, 4.0), b: (32.0, 16.0), radius: 3.0 };
        draw(&mut c, &blur, (0.0, 0.0), None, false);
        let at = |px: &[u8], x: usize, y: usize| px[(y * w + x) * 4];
        // Outside the box nothing changed.
        for (x, y) in [(2, 2), (36, 10), (20, 18), (5, 10)] {
            assert_eq!(at(&px, x, y), at(&before, x, y), "({x}, {y})");
        }
        // Inside, the hard stripes became greys near the middle.
        let row: Vec<u8> = (10..30).map(|x| at(&px, x, 10)).collect();
        assert!(row.iter().all(|v| (60..=195).contains(v)), "{row:?}");
        assert_eq!(px[(10 * w + 20) * 4 + 3], 255, "alpha stays");
    }

    #[test]
    fn spotlights_darken_the_rest_and_light_up_together() {
        let (w, h) = (100usize, 60usize);
        let mut px = vec![200u8; w * h * 4];
        let mut c = Canvas { data: &mut px, width: w as i32, height: h as i32 };
        // Shapes in output pixels; the canvas starts at (100, 100) like a crop.
        let shapes = vec![
            Shape::Spotlight { a: (110.0, 110.0), b: (150.0, 150.0) },
            Shape::Spotlight { a: (190.0, 155.0), b: (160.0, 120.0) },
        ];
        draw_spotlights(&mut c, &shapes, (100.0, 100.0), (0, 0, w as i32, h as i32));
        let at = |x: usize, y: usize| px[(y * w + x) * 4];
        assert_eq!(at(30, 30), 200, "inside the first");
        assert_eq!(at(75, 40), 200, "inside the second");
        assert!(at(5, 5) < 100, "outside");
        assert!(at(55, 30) < 100, "between the two");
        // The corners are round: the very corner of a hole stays dark.
        assert!(at(10, 10) < 100, "corner");
        assert_eq!(at(14, 14), 200, "just inside the corner");
        assert_eq!(px[3], 200, "alpha untouched");
    }

    #[test]
    fn the_lens_shows_its_spot_twice_as_large_and_sharp() {
        // A 2 x 2 checker of 1-pixel squares around (20, 20), grey elsewhere.
        let (w, h) = (80usize, 60usize);
        let mut px = vec![128u8; w * h * 4];
        for (x, y, v) in [(20, 20, 0u8), (21, 20, 255), (20, 21, 255), (21, 21, 0)] {
            px[(y * w + x) * 4..(y * w + x) * 4 + 3].fill(v);
        }
        let mut c = Canvas { data: &mut px, width: w as i32, height: h as i32 };
        let lens = Shape::Magnify { src: (21.0, 21.0), at: (55.0, 30.0), radius: 12.0, color: Rgba(255, 0, 0, 255), width: 0.0 };
        draw(&mut c, &lens, (0.0, 0.0), None, false);
        let at = |x: usize, y: usize| px[(y * w + x) * 4];
        // Each source pixel is a 2 x 2 block, up and left of the centre.
        assert_eq!([at(53, 28), at(54, 29), at(55, 28), at(56, 29)], [0, 0, 255, 255]);
        assert_eq!([at(53, 30), at(54, 31), at(55, 30), at(56, 31)], [255, 255, 0, 0]);
        // The spot itself is untouched, and so is everything past the lens.
        assert_eq!(at(20, 20), 0);
        assert_eq!(at(75, 30), 128);
        assert!(lens.hit((55.0, 30.0), 2.0, None) && lens.hit((21.0, 27.0), 2.0, None));
        assert!(!lens.hit((40.0, 50.0), 2.0, None));
    }

    #[test]
    fn filled_shapes_are_filled_and_hit_inside() {
        let red = Rgba(255, 0, 0, 255);
        let mut r = Shape::Rect { a: (10.0, 10.0), b: (50.0, 40.0), color: red, width: 2.0, fill: false };
        assert!(!r.hit((30.0, 25.0), 3.0, None));
        assert!(r.set_fill(true));
        assert!(r.hit((30.0, 25.0), 3.0, None));
        let e = Shape::Ellipse { a: (60.0, 10.0), b: (100.0, 40.0), color: red, width: 2.0, fill: true };
        assert!(e.hit((80.0, 25.0), 3.0, None));
        // The corner of its box is not the ellipse.
        assert!(!e.hit((62.0, 12.0), 1.0, None));
        let mut blur = Shape::Blur { a: (0.0, 0.0), b: (5.0, 5.0), radius: 3.0 };
        assert!(!blur.set_fill(true), "a blur has no fill");

        let (w, h) = (110usize, 50usize);
        let mut px = vec![255u8; w * h * 4];
        let mut c = Canvas { data: &mut px, width: w as i32, height: h as i32 };
        draw(&mut c, &r, (0.0, 0.0), None, false);
        draw(&mut c, &e, (0.0, 0.0), None, false);
        // BGRA: red is 0, 0, 255.
        let at = |x: usize, y: usize| [px[(y * w + x) * 4], px[(y * w + x) * 4 + 1], px[(y * w + x) * 4 + 2]];
        assert_eq!(at(30, 25), [0, 0, 255]);
        assert_eq!(at(80, 25), [0, 0, 255]);
        assert_eq!(at(61, 11), [255, 255, 255]);

        // A text on a box grows by the box around it.
        let plain = Shape::Text { pos: (0.0, 0.0), text: "Hi".into(), color: red, size: 20.0, fill: false };
        let mut boxed = plain.clone();
        boxed.set_fill(true);
        let (p, b) = (plain.bounds(None), boxed.bounds(None));
        assert_eq!((b.0, b.1), (p.0 - 6.0, p.1 - 6.0));
    }

    fn badge(n: u32, x: f32) -> Shape {
        Shape::Number { center: (x, 50.0), n, color: Rgba(255, 0, 0, 255), radius: 10.0 }
    }

    #[test]
    fn taking_a_badge_away_moves_the_later_ones_down() {
        let line = Shape::Arrow { from: (0.0, 0.0), to: (5.0, 5.0), color: Rgba(0, 0, 0, 255), width: 2.0 };
        let mut shapes = vec![badge(1, 10.0), line.clone(), badge(2, 50.0), badge(3, 90.0), badge(4, 130.0)];
        assert_eq!(number_at(&shapes, (52.0, 47.0)), Some(2));
        assert_eq!(number_at(&shapes, (30.0, 50.0)), None);
        remove_number(&mut shapes, 2);
        assert_eq!(shapes, vec![badge(1, 10.0), line, badge(2, 90.0), badge(3, 130.0)]);
        assert_eq!(next_number(&shapes), 4);
        remove_number(&mut shapes, 1); // not a badge: nothing happens
        assert_eq!(shapes.len(), 4);
        assert_eq!(next_number(&[]), 1);
    }

    #[test]
    fn every_shape_draws_quickly_on_a_large_canvas() {
        let (w, h) = (2880, 1800);
        let mut data = vec![0x80u8; w * h * 4];
        let font = render::load_font();
        assert!(font.is_some(), "no font");
        let mut c = Canvas { data: &mut data, width: w as i32, height: h as i32 };
        let k = 1.75;
        let (x, y) = (576.0, 270.0);
        let shapes = vec![
            Shape::Arrow { from: (x + 60.0 * k, y + 60.0 * k), to: (x + 260.0 * k, y + 160.0 * k), color: COLORS[0], width: 4.0 * k },
            Shape::Rect { a: (x + 300.0 * k, y + 40.0 * k), b: (x + 520.0 * k, y + 140.0 * k), color: COLORS[3], width: 4.0 * k, fill: false },
            Shape::Marker { points: (0..40).map(|i| (x + i as f32 * 8.0 * k, y + 220.0 * k)).collect(), color: COLORS[1], width: 18.0 * k },
            Shape::Pen { points: (0..60).map(|i| (x + i as f32 * 3.0, y + (i as f32 / 10.0).sin() * 20.0)).collect(), color: COLORS[2], width: 4.0 * k },
            Shape::Number { center: (x + 80.0 * k, y + 300.0 * k), n: 1, color: COLORS[0], radius: 14.0 * k },
            Shape::Text { pos: (x + 170.0 * k, y + 285.0 * k), text: "Hallo nexshot".into(), color: COLORS[0], size: 22.0 * k, fill: false },
            Shape::Pixelate { a: (x + 560.0 * k, y + 200.0 * k), b: (x + 780.0 * k, y + 330.0 * k), block: 10.0 * k },
            Shape::Line { from: (x, y), to: (x + 300.0 * k, y + 40.0 * k), color: COLORS[4], width: 4.0 * k },
            Shape::Ellipse { a: (x + 20.0 * k, y + 20.0 * k), b: (x + 400.0 * k, y + 260.0 * k), color: COLORS[2], width: 4.0 * k, fill: false },
            // A blur over the whole screen, the worst case.
            Shape::Blur { a: (0.0, 0.0), b: (w as f32, h as f32), radius: 16.0 * k },
        ];
        for shape in &shapes {
            let t = std::time::Instant::now();
            draw(&mut c, shape, (0.0, 0.0), font.as_ref(), true);
            eprintln!("{:?}: {:?}", std::mem::discriminant(shape), t.elapsed());
            // The release build is what people use; a debug build is many
            // times slower and shares the machine with the other tests.
            let limit = if cfg!(debug_assertions) { 2000 } else { 120 };
            assert!(t.elapsed().as_millis() < limit, "{:?}", t.elapsed());
        }
        let lights: Vec<Shape> = (0..3)
            .map(|i| Shape::Spotlight { a: (100.0 + i as f32 * 700.0, 300.0), b: (600.0 + i as f32 * 700.0, 900.0) })
            .collect();
        let t = std::time::Instant::now();
        draw_spotlights(&mut c, &lights, (0.0, 0.0), (0, 0, w as i32, h as i32));
        eprintln!("spotlights: {:?}", t.elapsed());
        let limit = if cfg!(debug_assertions) { 2000 } else { 120 };
        assert!(t.elapsed().as_millis() < limit, "{:?}", t.elapsed());
    }
}
