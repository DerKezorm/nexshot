//! Takes a still image of every output, before the overlay appears.
//!
//! Two backends:
//! - KWin's `org.kde.KWin.ScreenShot2`: one image per output in its real pixel size,
//!   no dialog, fast. KWin only answers programs whose `.desktop` file lists the
//!   interface under `X-KDE-DBUS-Restricted-Interfaces`.
//! - The XDG screenshot portal for every other desktop: one image of the whole
//!   desktop, cut into outputs here.

use std::collections::HashMap;
use std::io::Read;
use std::os::fd::AsFd;

use anyhow::{Context, Result, anyhow, bail};
use zbus::{Connection, Fd, OwnedVariant, Variant};

/// Where an output sits in the compositor's logical coordinate space.
#[derive(Debug, Clone)]
pub struct OutputGeom {
    pub name: String,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

/// One output's pixels, in the byte order of `wl_shm` ARGB8888 (B, G, R, A), opaque.
pub struct Shot {
    pub output: String,
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

pub async fn capture_all(conn: &Connection, outputs: &[OutputGeom]) -> Result<Vec<Shot>> {
    if outputs.is_empty() {
        bail!("no outputs known yet");
    }
    match capture_kwin(conn, outputs).await {
        Ok(shots) => return Ok(shots),
        Err(e) => log::info!("KWin screenshot not available ({e:#}), using the portal"),
    }
    capture_portal(outputs).await
}

async fn capture_kwin(conn: &Connection, outputs: &[OutputGeom]) -> Result<Vec<Shot>> {
    let mut shots = Vec::with_capacity(outputs.len());
    for output in outputs {
        shots.push(kwin_screen(conn, &output.name).await?);
    }
    Ok(shots)
}

async fn kwin_screen(conn: &Connection, name: &str) -> Result<Shot> {
    let (mut reader, writer) = std::io::pipe()?;
    // KWin writes the pixels after it has answered, so read on the side.
    let pixels = std::thread::spawn(move || {
        let mut buf = Vec::new();
        reader.read_to_end(&mut buf).map(|_| buf)
    });

    let mut options: HashMap<&str, Variant> = HashMap::new();
    options.insert("native-resolution", Variant::from(true));
    options.insert("include-cursor", Variant::from(false));
    let reply = conn
        .call_method(
            Some("org.kde.KWin"),
            "/org/kde/KWin/ScreenShot2",
            Some("org.kde.KWin.ScreenShot2"),
            "CaptureScreen",
            &(name, options, Fd::from(writer.as_fd())),
        )
        .await;
    drop(writer);
    let reply = reply.context("CaptureScreen")?;
    let info: HashMap<String, OwnedVariant> = reply.body().deserialize()?;
    let get = |key: &str| -> Result<u32> {
        let v = info.get(key).ok_or_else(|| anyhow!("KWin reply lacks {key}"))?;
        u32::try_from(v).map_err(|e| anyhow!("{key}: {e}"))
    };
    let (width, height, stride, format) = (get("width")?, get("height")?, get("stride")?, get("format")?);
    let raw = pixels.join().map_err(|_| anyhow!("reader thread"))??;
    if raw.len() < (stride * height) as usize {
        bail!("KWin sent {} bytes, expected {}", raw.len(), stride * height);
    }

    // QImage formats. 4, 5, 6: 0xAARRGGBB words, which on little endian is B G R A
    // in memory, the same as wl_shm ARGB8888. 16, 17, 18: R G B A bytes.
    let swap = match format {
        4..=6 => false,
        16..=18 => true,
        other => bail!("unsupported QImage format {other}"),
    };
    let row = (width * 4) as usize;
    let mut data = Vec::with_capacity(row * height as usize);
    for y in 0..height as usize {
        let start = y * stride as usize;
        data.extend_from_slice(&raw[start..start + row]);
    }
    for px in data.chunks_exact_mut(4) {
        if swap {
            px.swap(0, 2);
        }
        px[3] = 255;
    }
    Ok(Shot { output: name.to_string(), width, height, data })
}

/// Removes a stored "no" to screenshots for programs outside Flatpak (they
/// share the empty app id). True if there was one.
async fn forget_refusal() -> bool {
    const STORE: &str = "org.freedesktop.impl.portal.PermissionStore";
    let Ok(bus) = zbus::Connection::session().await else { return false };
    let path = "/org/freedesktop/impl/portal/PermissionStore";
    let Ok(reply) = bus.call_method(Some(STORE), path, Some(STORE), "Lookup", &("screenshot", "screenshot")).await else {
        return false;
    };
    let Ok((apps, _)) = reply.body().deserialize::<(std::collections::HashMap<String, Vec<String>>, zbus::OwnedVariant)>() else {
        return false;
    };
    if apps.get("").is_none_or(|v| v.first().map(String::as_str) != Some("no")) {
        return false;
    }
    let delete = bus
        .call_method(Some(STORE), path, Some(STORE), "DeletePermission", &("screenshot", "screenshot", ""))
        .await;
    log::info!("forgot the desktop's stored refusal of screenshots: {}", delete.is_ok());
    delete.is_ok()
}

async fn capture_portal(outputs: &[OutputGeom]) -> Result<Vec<Shot>> {
    use ashpd::desktop::screenshot::Screenshot;
    let response = match Screenshot::request().interactive(false).modal(false).send().await?.response() {
        Ok(response) => response,
        Err(ashpd::Error::Response(why)) => {
            // GNOME asks once whether programs outside Flatpak may take
            // screenshots, and keeps a "no" for all of them, with no switch
            // in its settings. The nexshot key is a clear wish for a
            // screenshot: forget the "no", so the next press asks again.
            if forget_refusal().await {
                bail!("{}", crate::i18n::tr(crate::i18n::Text::PortalRefused));
            }
            bail!("the desktop refused the screenshot ({why:?})");
        }
        Err(e) => return Err(e.into()),
    };
    let uri = response.uri().to_string();
    let path = uri
        .strip_prefix("file://")
        .map(percent_decode)
        .ok_or_else(|| anyhow!("portal gave no file: {uri}"))?;
    let bytes = std::fs::read(&path).with_context(|| format!("reading {path}"))?;
    // The file was made for us; nexshot decides itself whether anything is kept.
    std::fs::remove_file(&path).ok();
    let (rgba, img_w, img_h) = decode_png(&bytes)?;

    // The portal shows the whole desktop. Scale logical coordinates to its pixels.
    let min_x = outputs.iter().map(|o| o.x).min().unwrap_or(0);
    let min_y = outputs.iter().map(|o| o.y).min().unwrap_or(0);
    let max_x = outputs.iter().map(|o| o.x + o.width).max().unwrap_or(1);
    let scale = img_w as f64 / (max_x - min_x).max(1) as f64;

    let mut shots = Vec::new();
    for o in outputs {
        let x0 = (((o.x - min_x) as f64) * scale).round() as u32;
        let y0 = (((o.y - min_y) as f64) * scale).round() as u32;
        let w = ((o.width as f64 * scale).round() as u32).min(img_w.saturating_sub(x0));
        let h = ((o.height as f64 * scale).round() as u32).min(img_h.saturating_sub(y0));
        let mut data = Vec::with_capacity((w * h * 4) as usize);
        for y in y0..y0 + h {
            let start = ((y * img_w + x0) * 4) as usize;
            for px in rgba[start..start + (w * 4) as usize].chunks_exact(4) {
                data.extend_from_slice(&[px[2], px[1], px[0], 255]);
            }
        }
        shots.push(Shot { output: o.name.clone(), width: w, height: h, data });
    }
    Ok(shots)
}

fn decode_png(bytes: &[u8]) -> Result<(Vec<u8>, u32, u32)> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::normalize_to_color8() | png::Transformations::ALPHA);
    let mut reader = decoder.read_info()?;
    let mut buf = vec![0; reader.output_buffer_size().ok_or_else(|| anyhow!("image too large"))?];
    let info = reader.next_frame(&mut buf)?;
    buf.truncate(info.buffer_size());
    match info.color_type {
        png::ColorType::Rgba => Ok((buf, info.width, info.height)),
        png::ColorType::GrayscaleAlpha => {
            let rgba = buf.chunks_exact(2).flat_map(|p| [p[0], p[0], p[0], p[1]]).collect();
            Ok((rgba, info.width, info.height))
        }
        other => bail!("unexpected PNG colour type {other:?}"),
    }
}

/// `file:///home/me/Bilder%20neu` → `/home/me/Bilder neu`.
pub fn file_uri_to_path(uri: &str) -> Option<std::path::PathBuf> {
    uri.strip_prefix("file://").map(|p| std::path::PathBuf::from(percent_decode(p)))
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(b) = std::str::from_utf8(&bytes[i + 1..i + 3]).map_err(|_| ()).and_then(|h| u8::from_str_radix(h, 16).map_err(|_| ())) {
                out.push(b);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Encodes a B G R A region as an RGB PNG.
pub fn encode_png(bgra: &[u8], width: u32, height: u32) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fast);
        let mut writer = encoder.write_header()?;
        let rgb: Vec<u8> = bgra.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0]]).collect();
        writer.write_image_data(&rgb)?;
    }
    Ok(out)
}
