//! Text recognition through the `tesseract` program, if it is installed.

use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::OnceLock;

use anyhow::{Context, Result, bail};

/// The languages tesseract knows here, or None without tesseract.
fn installed() -> Option<&'static Vec<String>> {
    static LANGS: OnceLock<Option<Vec<String>>> = OnceLock::new();
    LANGS
        .get_or_init(|| {
            let out = Command::new("tesseract").arg("--list-langs").output().ok()?;
            let text = String::from_utf8_lossy(&out.stdout);
            let langs: Vec<String> = text.lines().skip(1).map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
            (!langs.is_empty()).then_some(langs)
        })
        .as_ref()
}

pub fn available() -> bool {
    installed().is_some()
}

/// One recognized word and where it sits, in pixels of the image given to
/// [`recognize`].
#[derive(Clone, Debug, PartialEq)]
pub struct Word {
    pub text: String,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    /// Block, paragraph and line, for putting the text back together.
    pub block: u32,
    pub par: u32,
    pub line: u32,
}

impl Word {
    pub fn same_line(&self, other: &Word) -> bool {
        (self.block, self.par, self.line) == (other.block, other.par, other.line)
    }
}

/// Tesseract's language codes that are installed, without the script detector.
pub fn installed_languages() -> Vec<String> {
    installed().map(|v| v.iter().filter(|l| *l != "osd").cloned().collect()).unwrap_or_default()
}

/// A name people know for a tesseract language code.
pub fn language_name(code: &str) -> String {
    use crate::i18n::{Text, tr};
    let text = match code {
        "deu" => Text::LangDeu,
        "eng" => Text::LangEng,
        "fra" => Text::LangFra,
        "spa" => Text::LangSpa,
        "ita" => Text::LangIta,
        "nld" => Text::LangNld,
        "pol" => Text::LangPol,
        "por" => Text::LangPor,
        "tur" => Text::LangTur,
        "ces" => Text::LangCes,
        "swe" => Text::LangSwe,
        "dan" => Text::LangDan,
        "rus" => Text::LangRus,
        "ukr" => Text::LangUkr,
        "chi_sim" => Text::LangChiSim,
        "jpn" => Text::LangJpn,
        _ => return code.to_string(),
    };
    tr(text).to_string()
}

/// The languages to read with: the chosen ones that are installed, or else the
/// desktop's language and English.
fn languages(chosen: &[String]) -> String {
    let langs = installed().map(|v| v.as_slice()).unwrap_or(&[]);
    let picked: Vec<&str> =
        chosen.iter().filter(|c| langs.contains(c)).map(|c| c.as_str()).collect();
    if !picked.is_empty() {
        return picked.join("+");
    }
    // The language nexshot speaks, chosen or the desktop's.
    let desktop = match crate::i18n::language().get(..2).unwrap_or("") {
        "de" => "deu",
        "fr" => "fra",
        "es" => "spa",
        "it" => "ita",
        "nl" => "nld",
        "pl" => "pol",
        "pt" => "por",
        "tr" => "tur",
        "cs" => "ces",
        "sv" => "swe",
        "da" => "dan",
        "ru" => "rus",
        "uk" => "ukr",
        _ => "",
    };
    let mut out: Vec<&str> = Vec::new();
    for want in [desktop, "eng"] {
        if !want.is_empty() && langs.iter().any(|l| l == want) && !out.contains(&want) {
            out.push(want);
        }
    }
    if out.is_empty() {
        if let Some(first) = langs.iter().find(|l| *l != "osd") {
            out.push(first);
        }
    }
    out.join("+")
}

/// Finds the words in a B G R A image. `scale` is buffer pixels per logical
/// pixel: small text gets enlarged first, which tesseract reads far better.
pub fn recognize(bgra: &[u8], width: u32, height: u32, scale: f64, chosen: &[String]) -> Result<Vec<Word>> {
    if !available() {
        bail!("tesseract missing");
    }
    let factor = (2.5 / scale.max(0.5)).ceil().clamp(1.0, 3.0) as u32;
    let gray: Vec<u8> = bgra
        .chunks_exact(4)
        .map(|p| ((p[2] as u32 * 54 + p[1] as u32 * 183 + p[0] as u32 * 19) >> 8) as u8)
        .collect();
    let (img, w, h) = if factor > 1 { upscale(&gray, width, height, factor) } else { (gray, width, height) };

    let mut png = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut png, w, h);
        enc.set_color(png::ColorType::Grayscale);
        enc.set_depth(png::BitDepth::Eight);
        enc.set_compression(png::Compression::Fast);
        enc.write_header()?.write_image_data(&img)?;
    }

    let mut child = Command::new("tesseract")
        .args(["stdin", "stdout", "-l", &languages(chosen), "--psm", "3", "tsv"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("starting tesseract")?;
    let mut stdin = child.stdin.take().context("tesseract stdin")?;
    let writer = std::thread::spawn(move || stdin.write_all(&png));
    let out = child.wait_with_output()?;
    let _ = writer.join();
    if !out.status.success() {
        bail!("tesseract failed");
    }
    Ok(parse_tsv(&String::from_utf8_lossy(&out.stdout), factor as f32))
}

/// Reads tesseract's TSV: level page block par line word left top width height conf text.
fn parse_tsv(tsv: &str, factor: f32) -> Vec<Word> {
    tsv.lines()
        .skip(1)
        .filter_map(|line| {
            let f: Vec<&str> = line.splitn(12, '\t').collect();
            if f.len() < 12 || f[0] != "5" {
                return None;
            }
            let text = f[11].trim();
            if text.is_empty() {
                return None;
            }
            let n = |i: usize| f[i].parse::<f32>().ok();
            Some(Word {
                text: text.to_string(),
                x: n(6)? / factor,
                y: n(7)? / factor,
                w: n(8)? / factor,
                h: n(9)? / factor,
                block: n(2)? as u32,
                par: n(3)? as u32,
                line: n(4)? as u32,
            })
        })
        .collect()
}

/// Puts words back together: spaces within a line, line breaks between lines
/// and a blank line between paragraphs.
pub fn join<'a>(words: impl IntoIterator<Item = &'a Word>) -> String {
    let mut out = String::new();
    let mut prev: Option<&Word> = None;
    for w in words {
        if let Some(p) = prev {
            out.push_str(if p.same_line(w) {
                " "
            } else if (p.block, p.par) == (w.block, w.par) {
                "\n"
            } else {
                "\n\n"
            });
        }
        out.push_str(&w.text);
        prev = Some(w);
    }
    out
}

/// Bilinear enlargement of a grayscale image.
fn upscale(src: &[u8], w: u32, h: u32, f: u32) -> (Vec<u8>, u32, u32) {
    let (nw, nh) = (w * f, h * f);
    let mut out = vec![0u8; (nw * nh) as usize];
    for y in 0..nh {
        let sy = ((y as f32 + 0.5) / f as f32 - 0.5).clamp(0.0, (h - 1) as f32);
        let (y0, fy) = (sy.floor() as u32, sy.fract());
        let y1 = (y0 + 1).min(h - 1);
        for x in 0..nw {
            let sx = ((x as f32 + 0.5) / f as f32 - 0.5).clamp(0.0, (w - 1) as f32);
            let (x0, fx) = (sx.floor() as u32, sx.fract());
            let x1 = (x0 + 1).min(w - 1);
            let px = |xx: u32, yy: u32| src[(yy * w + xx) as usize] as f32;
            let top = px(x0, y0) * (1.0 - fx) + px(x1, y0) * fx;
            let bottom = px(x0, y1) * (1.0 - fx) + px(x1, y1) * fx;
            out[(y * nw + x) as usize] = (top * (1.0 - fy) + bottom * fy).round() as u8;
        }
    }
    (out, nw, nh)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::{self, Canvas, Rgba};

    /// Renders a line of text at screen size and reads it back.
    #[test]
    fn reads_rendered_text() {
        if !available() {
            eprintln!("tesseract missing, skipped");
            return;
        }
        let Some(font) = render::load_font() else { return };
        for scale in [1.0f32, 1.75] {
            let (w, h) = ((520.0 * scale) as usize, (50.0 * scale) as usize);
            let mut data = vec![0x28u8; w * h * 4];
            let mut c = Canvas { data: &mut data, width: w as i32, height: h as i32 };
            c.text(&font, 15.0 * scale, 10.0 * scale, 30.0 * scale, "Screenshot gespeichert in Bilder", Rgba(230, 230, 230, 255));
            let words = recognize(&data, w as u32, h as u32, scale as f64, &[]).unwrap();
            assert_eq!(join(&words), "Screenshot gespeichert in Bilder", "at scale {scale}");
            // Boxes come back in the image's own pixels, left to right.
            let first = &words[0];
            assert!(first.x >= 5.0 * scale && first.x <= 16.0 * scale, "x {} at scale {scale}", first.x);
            assert!(first.y + first.h <= 34.0 * scale && first.y >= 12.0 * scale, "y {} at scale {scale}", first.y);
            assert!(words.windows(2).all(|p| p[0].x < p[1].x));
        }
    }

    #[test]
    fn tsv_becomes_words_and_text() {
        let tsv = "level\tpage_num\tblock_num\tpar_num\tline_num\tword_num\tleft\ttop\twidth\theight\tconf\ttext
1\t1\t0\t0\t0\t0\t0\t0\t600\t300\t-1\t
5\t1\t1\t1\t1\t1\t20\t40\t60\t20\t96\tHallo
5\t1\t1\t1\t1\t2\t90\t40\t60\t20\t95\tWelt
5\t1\t1\t1\t2\t1\t20\t70\t60\t20\t95\tzwei
5\t1\t1\t1\t2\t2\t90\t70\t60\t20\t95\t 
5\t1\t2\t1\t1\t1\t20\t130\t60\t20\t95\tneu
";
        let words = parse_tsv(tsv, 2.0);
        assert_eq!(words.len(), 4);
        assert_eq!((words[0].x, words[0].y, words[0].w, words[0].h), (10.0, 20.0, 30.0, 10.0));
        assert_eq!(join(&words), "Hallo Welt\nzwei\n\nneu");
    }

    #[test]
    fn upscale_keeps_flat_areas_flat() {
        let (img, w, h) = upscale(&[200; 4], 2, 2, 3);
        assert_eq!((w, h), (6, 6));
        assert!(img.iter().all(|&v| v == 200));
    }
}
