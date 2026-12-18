//! Reads QR codes in a capture. It runs on its own thread whenever the
//! selection settles; a code found shows up as a button in the bar.

/// Wider pictures are halved first: a code on screen has big modules, and the
/// search on a whole 3K screen would take a noticeable moment.
const MAX_SIDE: u32 = 1600;

/// The text of every QR code in the BGRA picture, top to bottom.
pub fn read(px: &[u8], w: u32, h: u32) -> Vec<String> {
    let mut found = scan(px, w, h, 1);
    if found.is_empty() && w.max(h) > MAX_SIDE {
        // Halving can blur a small code: look once more at full size.
        found = scan(px, w, h, 0);
    }
    found
}

/// `shrink` 1 halves the picture when it is large, 0 keeps it whole.
fn scan(px: &[u8], w: u32, h: u32, shrink: u32) -> Vec<String> {
    let step = if shrink > 0 && w.max(h) > MAX_SIDE { 2 } else { 1 };
    let (gw, gh) = ((w / step) as usize, (h / step) as usize);
    if gw < 21 || gh < 21 {
        return Vec::new();
    }
    let luma = |x: usize, y: usize| {
        let i = ((y * step as usize) * w as usize + x * step as usize) * 4;
        let (b, g, r) = (px[i] as u32, px[i + 1] as u32, px[i + 2] as u32);
        ((r * 77 + g * 150 + b * 29) >> 8) as u8
    };
    let mut img = rqrr::PreparedImage::prepare_from_greyscale(gw, gh, luma);
    let mut found: Vec<(i32, String)> = img
        .detect_grids()
        .iter()
        .filter_map(|g| g.decode().ok().map(|(_, text)| (g.bounds[0].y, text)))
        .filter(|(_, text)| !text.is_empty())
        .collect();
    found.sort_by_key(|(y, _)| *y);
    found.dedup_by(|a, b| a.1 == b.1);
    found.into_iter().map(|(_, t)| t).collect()
}

/// True for a web link, the only kind nexshot opens by itself: whatever else
/// a code says is copied, never run.
pub fn is_link(text: &str) -> bool {
    let t = text.trim();
    let lower = t.to_ascii_lowercase();
    (lower.starts_with("https://") || lower.starts_with("http://")) && !t.chars().any(|c| c.is_whitespace() || c.is_control())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A white BGRA picture of `w` x `h` with the code for `text` at `at`,
    /// `module` pixels per module.
    fn picture(w: u32, h: u32, codes: &[(&str, (u32, u32), u32)]) -> Vec<u8> {
        let mut px = vec![255u8; (w * h * 4) as usize];
        for (text, at, module) in codes {
            let code = qrcode::QrCode::new(text.as_bytes()).unwrap();
            let n = code.width() as u32;
            for (i, c) in code.to_colors().iter().enumerate() {
                if *c != qrcode::Color::Dark {
                    continue;
                }
                let (mx, my) = (i as u32 % n, i as u32 / n);
                for y in 0..*module {
                    for x in 0..*module {
                        let (px_x, px_y) = (at.0 + mx * module + x, at.1 + my * module + y);
                        let k = ((px_y * w + px_x) * 4) as usize;
                        px[k..k + 3].fill(30);
                    }
                }
            }
        }
        px
    }

    #[test]
    fn codes_are_read_top_to_bottom_and_a_large_screen_too() {
        let px = picture(400, 500, &[("second", (40, 300), 4), ("https://example.org/a", (60, 40), 5)]);
        assert_eq!(read(&px, 400, 500), ["https://example.org/a", "second"]);
        let screen = picture(2880, 1800, &[("on a whole screen", (2000, 1200), 6)]);
        assert_eq!(read(&screen, 2880, 1800), ["on a whole screen"]);
        // A small code on a large screen is lost when halved and found whole.
        let small = picture(2880, 1800, &[("tiny", (101, 101), 1)]);
        assert_eq!(read(&small, 2880, 1800), ["tiny"]);
        assert!(read(&vec![255u8; 400 * 300 * 4], 400, 300).is_empty());
    }

    #[test]
    fn only_web_links_count_as_links() {
        assert!(is_link("https://example.org/x?y=1"));
        assert!(is_link("HTTP://example.org"));
        assert!(!is_link("file:///etc/passwd"));
        assert!(!is_link("javascript:alert(1)"));
        assert!(!is_link("https://example.org/a b"));
        assert!(!is_link("WIFI:S:home;T:WPA;P:secret;;"));
    }
}
