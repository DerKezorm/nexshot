//! Joins the frames of a region that is scrolled by hand into one tall image.
//!
//! Each frame is compared with the last one used: the vertical shift at which
//! both agree tells how far the content moved, and the rows that came into view
//! at the bottom are added. Rows that never move (a sticky header or footer,
//! found at the first movement) take no part in the comparison; the header
//! stays at the top of the image, the footer is added once at the end.
//!
//! The comparison works on row profiles: each row reduced to a few hundred
//! grey values. That is fast, and it forgives the small differences in
//! anti-aliasing that fractional scales bring. Each row adds at most a fixed
//! amount, so content that changes in place does not throw it off.

/// Grey values per row profile: fine enough that lines of text with the same
/// layout (a file listing, a table) still differ.
const COLS: usize = 240;
/// A tall image stops growing here (rows), to keep memory in bounds.
pub const MAX_ROWS: usize = 40_000;
/// Mean profile difference (0..255) up to which two rows count as equal.
const SAME_ROW: f32 = 1.5;
/// The most one row adds to the difference of a shift.
const ROW_CAP: f32 = 12.0;
/// Mean difference up to which a shift can count as a match at all.
const MATCH: f32 = 10.0;
/// The best shift must beat every clearly different one by this factor plus
/// a little: what counts is the lead, since dense text costs more everywhere.
const LEAD: f32 = 1.25;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Nothing moved.
    Same,
    /// The content moved; the image may have grown.
    Moved,
    /// The frame matches nowhere: scrolled further than one screen at once.
    Lost,
}

pub struct Stitcher {
    w: usize,
    h: usize,
    /// The image so far, 4 bytes per pixel, without the footer.
    image: Vec<u8>,
    /// The last frame used, and its profiles.
    last: Vec<u8>,
    last_prof: Vec<u8>,
    /// Static rows at the top and bottom, known after the first movement.
    fixed: Option<(usize, usize)>,
    /// Where the image ends, as a row of the last frame. It is below the
    /// moving area after scrolling back up.
    tail: usize,
    pub lost: bool,
    pub full: bool,
}

fn profile(frame: &[u8], w: usize, h: usize) -> Vec<u8> {
    let cols = COLS.min(w.max(1));
    let mut out = vec![0u8; h * COLS];
    for y in 0..h {
        let row = &frame[y * w * 4..(y + 1) * w * 4];
        for c in 0..cols {
            let (x0, x1) = (c * w / cols, ((c + 1) * w / cols).max(c * w / cols + 1));
            let mut sum = 0u32;
            for x in x0..x1 {
                let p = &row[x * 4..x * 4 + 3];
                sum += (p[0] as u32 + 2 * p[1] as u32 + p[2] as u32) / 4;
            }
            out[y * COLS + c] = (sum / (x1 - x0) as u32) as u8;
        }
    }
    out
}

fn row_diff(a: &[u8], ra: usize, b: &[u8], rb: usize) -> u32 {
    let (a, b) = (&a[ra * COLS..(ra + 1) * COLS], &b[rb * COLS..(rb + 1) * COLS]);
    a.iter().zip(b).map(|(x, y)| x.abs_diff(*y) as u32).sum()
}

fn same_row(a: &[u8], ra: usize, b: &[u8], rb: usize) -> bool {
    (row_diff(a, ra, b, rb) as f32 / COLS as f32) <= SAME_ROW
}

impl Stitcher {
    pub fn new(first: &[u8], w: usize, h: usize) -> Self {
        Stitcher {
            w,
            h,
            image: first.to_vec(),
            last: first.to_vec(),
            last_prof: profile(first, w, h),
            fixed: None,
            tail: h,
            lost: false,
            full: false,
        }
    }

    /// Rows in the finished image.
    pub fn height(&self) -> usize {
        self.image.len() / (self.w * 4) + self.footer()
    }

    fn footer(&self) -> usize {
        self.fixed.map(|(_, f)| f).unwrap_or(0)
    }

    /// Mean difference for content that moved up by `dy` rows between the
    /// last frame and `prof`, over the moving rows `top..end`.
    fn cost(&self, prof: &[u8], top: usize, end: usize, dy: isize) -> Option<f32> {
        let zone = (end - top) as isize;
        let overlap = zone - dy.abs();
        if overlap < (zone / 8).max(8) {
            return None;
        }
        let first = top as isize + dy.max(0);
        let step = (overlap / 240).max(1);
        let (mut sum, mut n) = (0f32, 0u32);
        let mut r = first;
        while r < first + overlap {
            let d = row_diff(&self.last_prof, r as usize, prof, (r - dy) as usize) as f32 / COLS as f32;
            // One row counts at most ROW_CAP: content that changed in place
            // (a line printed, a picture loaded) must not outweigh where the
            // rest moved.
            sum += d.min(ROW_CAP);
            n += 1;
            r += step;
        }
        Some(sum / n as f32)
    }

    pub fn push(&mut self, frame: &[u8]) -> Step {
        let (w, h) = (self.w, self.h);
        if frame.len() != w * h * 4 {
            return Step::Same;
        }
        let prof = profile(frame, w, h);
        let (top, bottom) = match self.fixed {
            Some(f) => f,
            None => {
                let cap = h / 3;
                let top = (0..h).take_while(|&y| same_row(&self.last_prof, y, &prof, y)).count();
                if top == h {
                    return Step::Same;
                }
                let bottom = (0..h).rev().take_while(|&y| same_row(&self.last_prof, y, &prof, y)).count();
                (top.min(cap), bottom.min(cap))
            }
        };
        let end = h - bottom;
        if end <= top + 16 {
            return Step::Same;
        }
        let zone = (end - top) as isize;
        let costs: Vec<(isize, f32)> =
            (-zone..=zone).filter_map(|dy| self.cost(&prof, top, end, dy).map(|c| (dy, c))).collect();
        let Some(&(dy, best)) = costs.iter().min_by(|a, b| a.1.total_cmp(&b.1)) else { return Step::Same };
        let rival = costs.iter().filter(|(d, _)| (d - dy).abs() > 3).map(|(_, c)| *c).fold(f32::MAX, f32::min);
        if best > MATCH || rival < best * LEAD + 0.25 {
            if self.fixed.is_none() {
                // Nothing scrolled yet, the content just changed (a page that
                // finished loading, a terminal filling up): start from here.
                *self = Stitcher::new(frame, w, h);
                return Step::Same;
            }
            self.lost = true;
            return Step::Lost;
        }
        self.lost = false;
        if dy == 0 {
            // Something changed in place (a line printed, a picture loaded):
            // the image takes the new state.
            if self.fixed.is_none() {
                self.image = frame.to_vec();
            } else if !self.full {
                self.refresh(frame, top, end);
            }
            self.last = frame.to_vec();
            self.last_prof = prof;
            return Step::Same;
        }
        if self.fixed.is_none() {
            self.fixed = Some((top, bottom));
            // The footer of the first frame belongs at the very end.
            self.image.truncate(end * w * 4);
            self.tail = end;
        }
        let t = self.tail as isize - dy;
        if t < end as isize {
            let from = (t.max(top as isize)) as usize;
            let room = MAX_ROWS.saturating_sub(self.image.len() / (w * 4) + bottom);
            let rows = (end - from).min(room);
            self.full = rows < end - from;
            self.image.extend_from_slice(&frame[from * w * 4..(from + rows) * w * 4]);
            self.tail = end;
        } else {
            self.tail = t as usize;
        }
        if !self.full {
            self.refresh(frame, top, end);
        }
        self.last = frame.to_vec();
        self.last_prof = prof;
        Step::Moved
    }

    /// Overwrites the part of the image that `frame` shows (its moving rows
    /// `top..end`) with the frame's pixels, so the image ends with what is on
    /// screen now. Never touches the header at the top of the image.
    fn refresh(&mut self, frame: &[u8], top: usize, end: usize) {
        let w4 = self.w * 4;
        let len = (self.image.len() / w4) as isize;
        // Image row that shows the frame's row `top`.
        let first = len - (self.tail as isize - top as isize);
        let skip = (top as isize - first).max(0) as usize;
        let from = top + skip;
        let to = end.min(self.tail);
        if from >= to {
            return;
        }
        let at = (first + skip as isize) as usize;
        self.image[at * w4..(at + to - from) * w4].copy_from_slice(&frame[from * w4..to * w4]);
    }

    /// The tall image: what was gathered plus the footer of the last frame.
    pub fn finish(&self) -> (Vec<u8>, u32, u32) {
        let mut out = self.image.clone();
        let footer = self.footer();
        out.extend_from_slice(&self.last[(self.h - footer) * self.w * 4..]);
        let rows = out.len() / (self.w * 4);
        (out, self.w as u32, rows as u32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tall page with text-like marks that never repeat.
    fn page(w: usize, h: usize) -> Vec<u8> {
        let mut seed = 0x2545_f491_u32;
        let mut rnd = move || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        let mut img = vec![0xf0u8; w * h * 4];
        let mut y = 4;
        while y + 14 < h {
            // A line of "words": dark blocks of random width.
            let mut x = 6 + (rnd() % 20) as usize;
            while x + 10 < w {
                let len = 8 + (rnd() % 60) as usize;
                let shade = (rnd() % 120) as u8;
                for yy in y..y + 10 {
                    for xx in x..(x + len).min(w) {
                        let p = (yy * w + xx) * 4;
                        img[p..p + 4].copy_from_slice(&[shade, shade / 2 + 20, 255 - shade, 255]);
                    }
                }
                x += len + 6 + (rnd() % 10) as usize;
            }
            y += 14 + (rnd() % 12) as usize;
        }
        img
    }

    /// The screen: a fixed header and footer around a window onto the page.
    fn screen(pg: &[u8], w: usize, h: usize, header: usize, footer: usize, scroll: usize) -> Vec<u8> {
        let mut s = vec![0u8; w * h * 4];
        for y in 0..h {
            let row = &mut s[y * w * 4..(y + 1) * w * 4];
            if y < header {
                row.iter_mut().enumerate().for_each(|(i, v)| *v = if i % 4 == 0 { 200 } else { 40 + (y % 7) as u8 });
            } else if y >= h - footer {
                row.iter_mut().enumerate().for_each(|(i, v)| *v = if i % 4 == 2 { 180 } else { 30 + (y % 5) as u8 });
            } else {
                let py = scroll + y - header;
                row.copy_from_slice(&pg[py * w * 4..(py + 1) * w * 4]);
            }
        }
        s
    }

    fn expected(pg: &[u8], w: usize, h: usize, header: usize, footer: usize, last_scroll: usize) -> Vec<u8> {
        let view = h - header - footer;
        let first = screen(pg, w, h, header, footer, 0);
        let mut out = first[..header * w * 4].to_vec();
        out.extend_from_slice(&pg[..(last_scroll + view) * w * 4]);
        let last = screen(pg, w, h, header, footer, last_scroll);
        out.extend_from_slice(&last[(h - footer) * w * 4..]);
        out
    }

    #[test]
    fn scrolling_down_builds_the_whole_page() {
        let (w, h, header, footer) = (300, 240, 30, 20);
        let pg = page(w, 2000);
        let mut st = Stitcher::new(&screen(&pg, w, h, header, footer, 0), w, h);
        let mut scroll = 0;
        for step in [3, 40, 0, 17, 120, 1, 90, 150, 33, 2, 160, 75] {
            scroll += step;
            let r = st.push(&screen(&pg, w, h, header, footer, scroll));
            assert_ne!(r, Step::Lost, "lost after a step of {step}");
        }
        let (img, iw, ih) = st.finish();
        let want = expected(&pg, w, h, header, footer, scroll);
        assert_eq!((iw as usize, ih as usize), (w, want.len() / (w * 4)));
        assert!(img == want, "the joined image differs from the page");
    }

    #[test]
    fn scrolling_back_up_adds_nothing_twice() {
        let (w, h) = (260, 200);
        let pg = page(w, 1200);
        let mut st = Stitcher::new(&screen(&pg, w, h, 0, 0, 0), w, h);
        for scroll in [60, 120, 70, 20, 90, 160, 260, 200, 300] {
            assert_ne!(st.push(&screen(&pg, w, h, 0, 0, scroll)), Step::Lost, "at {scroll}");
        }
        let (img, _, ih) = st.finish();
        assert_eq!(ih as usize, 300 + h);
        assert!(img == pg[..(300 + h) * w * 4], "rows were added twice or lost");
    }

    #[test]
    fn a_jump_past_the_screen_is_reported() {
        let (w, h) = (260, 200);
        let pg = page(w, 1200);
        let mut st = Stitcher::new(&screen(&pg, w, h, 0, 0, 0), w, h);
        assert_eq!(st.push(&screen(&pg, w, h, 0, 0, 40)), Step::Moved);
        assert_eq!(st.push(&screen(&pg, w, h, 0, 0, 540)), Step::Lost);
        assert!(st.lost);
        // Scrolling back into reach picks it up again.
        assert_eq!(st.push(&screen(&pg, w, h, 0, 0, 190)), Step::Moved);
        assert!(!st.lost);
        assert_eq!(st.height(), 390);
        let (img, _, _) = st.finish();
        assert!(img == pg[..390 * w * 4]);
    }

    /// The screen with its last `hidden` rows of the view still empty, like a
    /// terminal that has not printed them yet or a page still loading.
    fn partly(pg: &[u8], w: usize, h: usize, scroll: usize, hidden: usize) -> Vec<u8> {
        let mut s = screen(pg, w, h, 0, 0, scroll);
        s[(h - hidden) * w * 4..].fill(0xf0);
        s
    }

    #[test]
    fn content_that_appears_in_place_is_kept() {
        let (w, h) = (260, 200);
        let pg = page(w, 1200);
        let mut st = Stitcher::new(&partly(&pg, w, h, 0, 150), w, h);
        // Filling up before any scrolling.
        for hidden in [120, 80, 30, 0] {
            st.push(&partly(&pg, w, h, 0, hidden));
        }
        // Then scrolling, each time with the newest rows arriving a moment later.
        for scroll in [60, 130, 210, 260] {
            assert_ne!(st.push(&partly(&pg, w, h, scroll, 40)), Step::Lost, "at {scroll}");
            assert_ne!(st.push(&partly(&pg, w, h, scroll, 0)), Step::Lost, "at {scroll}, filled");
        }
        // Scrolling while rows keep arriving: each frame shows a little more
        // of what the one before still lacked, but never all of it.
        for scroll in [300, 340, 380] {
            assert_ne!(st.push(&partly(&pg, w, h, scroll, 60)), Step::Lost, "at {scroll}, while printing");
        }
        assert_ne!(st.push(&partly(&pg, w, h, 400, 0)), Step::Lost);
        let (img, _, ih) = st.finish();
        assert_eq!(ih as usize, 400 + h);
        assert!(img == pg[..(400 + h) * w * 4], "rows that appeared in place are missing");
    }

    #[test]
    fn a_change_before_any_scrolling_becomes_the_start() {
        let (w, h) = (260, 200);
        let pg = page(w, 1200);
        let blank = vec![0x20u8; w * h * 4];
        let mut st = Stitcher::new(&blank, w, h);
        assert_eq!(st.push(&screen(&pg, w, h, 0, 0, 300)), Step::Same);
        assert!(!st.lost);
        assert_eq!(st.push(&screen(&pg, w, h, 0, 0, 380)), Step::Moved);
        let (img, _, ih) = st.finish();
        assert_eq!(ih as usize, 280);
        assert!(img == pg[300 * w * 4..580 * w * 4], "the blank start must be gone");
    }

    /// Development aid: `NEXSHOT_FRAMES=dir cargo test replay -- --ignored --nocapture`
    /// replays frames kept with NEXSHOT_DUMP_FRAMES and shows each decision.
    #[test]
    #[ignore]
    fn replay() {
        let dir = std::env::var("NEXSHOT_FRAMES").expect("NEXSHOT_FRAMES");
        let mut files: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().path()).collect();
        files.sort();
        let size = |p: &std::path::Path| {
            let stem = p.file_stem().unwrap().to_string_lossy().to_string();
            let (w, h) = stem.split('_').nth(1).unwrap().split_once('x').unwrap();
            (w.parse::<usize>().unwrap(), h.parse::<usize>().unwrap())
        };
        let (w, h) = size(&files[0]);
        let mut st = Stitcher::new(&std::fs::read(&files[0]).unwrap(), w, h);
        for f in &files[1..] {
            let frame = std::fs::read(f).unwrap();
            let prof = profile(&frame, w, h);
            let (top, bottom) = st.fixed.unwrap_or((0, 0));
            let end = h - bottom;
            let zone = (end - top) as isize;
            let mut costs: Vec<(isize, f32)> =
                (-zone..=zone).filter_map(|dy| st.cost(&prof, top, end, dy).map(|c| (dy, c))).collect();
            costs.sort_by(|a, b| a.1.total_cmp(&b.1));
            let best: Vec<String> = costs.iter().take(4).map(|(d, c)| format!("{d}:{c:.2}")).collect();
            let t = std::time::Instant::now();
            let step = st.push(&frame);
            let took = t.elapsed();
            println!("{} {took:?} {step:?} rows {} fixed {:?} best {}", f.file_name().unwrap().to_string_lossy(), st.height(), st.fixed, best.join(" "));
        }
    }

    #[test]
    fn a_pattern_that_repeats_is_not_guessed() {
        // Stripes every 20 rows: a shift of 7 looks like 27 or -13 as well.
        let (w, h) = (200, 160);
        let stripes = |off: usize| {
            let mut s = vec![0xf0u8; w * h * 4];
            for y in 0..h {
                if (y + off) % 20 < 6 {
                    s[y * w * 4..(y + 1) * w * 4].fill(0x30);
                }
            }
            s
        };
        let mut st = Stitcher::new(&page(w, h), w, h);
        st.push(&stripes(0));
        assert_ne!(st.push(&stripes(7)), Step::Moved);
        assert_eq!(st.height(), h);
    }

    #[test]
    fn an_unchanged_screen_changes_nothing() {
        let (w, h) = (200, 150);
        let pg = page(w, 600);
        let first = screen(&pg, w, h, 0, 0, 0);
        let mut st = Stitcher::new(&first, w, h);
        assert_eq!(st.push(&first), Step::Same);
        assert_eq!(st.height(), h);
    }
}
