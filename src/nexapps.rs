//! Sending a capture to a self-hosted nex app: nexnotes, nexpaper, nextrans.
//!
//! Each app is reached with an API key that its owner made in the app and
//! pasted into the settings. Everything here blocks; callers run it on the side.

use std::time::Duration;

use serde_json::{Value, json};

use crate::drawers::Place;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Target {
    Notes,
    Paper,
    Trans,
}

impl Target {
    pub const ALL: [Target; 3] = [Target::Notes, Target::Paper, Target::Trans];

    /// The app's name, also its key's name in the keyring.
    pub fn id(self) -> &'static str {
        match self {
            Target::Notes => "nexnotes",
            Target::Paper => "nexpaper",
            Target::Trans => "nextrans",
        }
    }

    /// Whether the app takes this kind of file.
    pub fn takes(self, mime: &str) -> bool {
        match self {
            Target::Paper => mime.starts_with("image/"),
            Target::Notes | Target::Trans => true,
        }
    }
}

/// A file to send.
pub struct Payload {
    pub bytes: Vec<u8>,
    /// The file name, with its extension.
    pub name: String,
    pub mime: &'static str,
}

/// A nextrans drawer the key's account may put files into.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Drawer {
    pub id: i64,
    pub name: String,
    /// Whose it is, for one shared with the account.
    pub owner: Option<String>,
}

/// Why something did not work, in words people can act on (see `i18n`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Problem {
    /// No connection at all: wrong address, server down, no network.
    Unreachable(String),
    /// The answer was no app of this kind (a wrong address, a login page).
    NotTheApp,
    /// The key is wrong, revoked or ran out.
    BadKey,
    /// The key may not do this (only reads, the API is switched off, …).
    NotAllowed(String),
    TooLarge,
    Full,
    /// The app gives no links for guests (switched off, or no https address).
    NoGuestLinks,
    /// The drawer was deleted or ran out in the meantime.
    DrawerGone,
    /// Too many files in a short time (nexpaper: 50 an hour per key).
    TooMany,
    Other(String),
}

impl Problem {
    /// The problem in words, for `target`.
    pub fn text(&self, target: Target) -> String {
        use crate::i18n::{Text, tr};
        let with = |t: Text, x: &str| tr(t).replace("{}", x);
        match self {
            Problem::Unreachable(e) => with(Text::ProblemUnreachable, e),
            Problem::NotTheApp => with(Text::ProblemNotTheApp, target.id()),
            Problem::BadKey => tr(Text::ProblemBadKey).into(),
            Problem::NotAllowed(c) if c == "key_right" => tr(Text::ProblemRight).into(),
            Problem::NotAllowed(c) => with(Text::ProblemNotAllowed, c),
            Problem::TooLarge => tr(Text::ProblemTooLarge).into(),
            Problem::Full => tr(Text::ProblemFull).into(),
            Problem::NoGuestLinks => tr(Text::ProblemNoGuestLinks).into(),
            Problem::DrawerGone => tr(Text::ProblemDrawerGone).into(),
            Problem::TooMany => tr(Text::ProblemTooMany).into(),
            Problem::Other(e) => with(Text::ProblemOther, e),
        }
    }
}

/// The host of an address, to show: `https://notes.example.org:8443/x` → `notes.example.org:8443`.
pub fn host_of(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    rest.split('/').next().unwrap_or(rest)
}

/// `nexnotes.example.org/` → `https://nexnotes.example.org`.
pub fn normalize_url(url: &str) -> String {
    let url = url.trim().trim_end_matches('/');
    if url.is_empty() || url.contains("://") { url.to_string() } else { format!("https://{url}") }
}

fn agent() -> ureq::Agent {
    use ureq::tls::{RootCerts, TlsConfig};
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_global(Some(Duration::from_secs(300)))
        .user_agent(concat!("nexshot/", env!("CARGO_PKG_VERSION")))
        .tls_config(TlsConfig::builder().root_certs(RootCerts::PlatformVerifier).build())
        .build()
        .new_agent()
}

struct Answer {
    status: u16,
    location: Option<String>,
    json: Value,
}

fn answer(result: Result<ureq::http::Response<ureq::Body>, ureq::Error>) -> Result<Answer, Problem> {
    let mut resp = result.map_err(|e| Problem::Unreachable(e.to_string()))?;
    let status = resp.status().as_u16();
    let location = resp.headers().get("location").and_then(|v| v.to_str().ok()).map(str::to_string);
    let text = resp.body_mut().read_to_string().unwrap_or_default();
    let json = serde_json::from_str(&text).unwrap_or(Value::Null);
    Ok(Answer { status, location, json })
}

/// The error code of an answer, in the shapes the apps use.
fn code(json: &Value) -> String {
    for path in [&["code"][..], &["detail", "code"], &["error", "code"], &["detail"]] {
        let mut v = json;
        for p in path {
            v = &v[*p];
        }
        if let Some(s) = v.as_str() {
            return s.to_string();
        }
    }
    String::new()
}

/// Turns a refusal into a problem; `Ok` for any 2xx.
fn ok(a: Answer) -> Result<Answer, Problem> {
    let c = code(&a.json);
    match a.status {
        200..=299 => Ok(a),
        401 => Err(Problem::BadKey),
        403 | 409 if c.contains("guest") => Err(Problem::NoGuestLinks),
        429 => Err(Problem::TooMany),
        403 if c == "invalid_token" || c == "token_invalid" || c == "key_invalid" => Err(Problem::BadKey),
        403 => Err(Problem::NotAllowed(c)),
        404 if c == "drawer_gone" => Err(Problem::DrawerGone),
        404 if c.is_empty() => Err(Problem::NotTheApp),
        413 => Err(Problem::TooLarge),
        507 => Err(Problem::Full),
        s => Err(Problem::Other(if c.is_empty() { format!("HTTP {s}") } else { c })),
    }
}

/// Checks address and key; on success the name of the account the key acts for.
pub fn check(target: Target, url: &str, key: &str) -> Result<String, Problem> {
    let url = normalize_url(url);
    let path = match target {
        Target::Notes | Target::Paper => "/api/v1/me",
        Target::Trans => "/api/auth/me",
    };
    let a = ok(answer(agent().get(format!("{url}{path}")).header("Authorization", bearer(key)).call())?)?;
    let j = &a.json;
    if !j.is_object() {
        return Err(Problem::NotTheApp);
    }
    // The key must be able to do what sending needs.
    let can = match target {
        Target::Notes => j["app"] == "nexnotes" && j["level"] != "read",
        Target::Paper => j["scope"] == "upload",
        Target::Trans => j["right"] == "write",
    };
    if !can {
        return Err(Problem::NotAllowed("key_right".into()));
    }
    let name = j["display_name"].as_str().filter(|s| !s.is_empty()).or_else(|| j["name"].as_str());
    Ok(name.unwrap_or_default().to_string())
}

fn bearer(key: &str) -> String {
    format!("Bearer {}", key.trim())
}

/// What came of sending.
#[derive(Debug, Default)]
pub struct Sent {
    /// A link to hand on (nextrans's guest link).
    pub link: Option<String>,
    /// The nextrans drawer that got the file, if there is no link to it.
    pub drawer: Option<String>,
}

/// The drawers the account may put files into: its own, then those shared
/// with it for editing, each in the order of the app's sidebar.
pub fn drawers(url: &str, key: &str) -> Result<Vec<Drawer>, Problem> {
    let url = normalize_url(url);
    let a = ok(answer(
        agent().get(format!("{url}/api/drawers")).header("Authorization", bearer(key))
            .config().timeout_global(Some(Duration::from_secs(20))).build().call(),
    )?)?;
    writable(&a.json).ok_or(Problem::NotTheApp)
}

/// The drawers of nextrans's list that take files; None if it is no such list.
fn writable(list: &Value) -> Option<Vec<Drawer>> {
    let own = list["own"].as_array()?.iter().map(|d| (d, false));
    let shared = list["shared"].as_array()?.iter().filter(|d| d["level"] == "edit").map(|d| (d, true));
    let drawer = |(d, shared): (&Value, bool)| {
        let owner = d["owner"]["name"].as_str().filter(|_| shared).map(str::to_string);
        Some(Drawer { id: d["id"].as_i64()?, name: d["name"].as_str()?.to_string(), owner })
    };
    Some(own.chain(shared).filter_map(drawer).collect())
}

/// Sends `file` to the app. `label` is the title the person typed; nextrans
/// takes a `place` instead, and `days` is how long a new drawer stays.
pub fn send(
    target: Target,
    url: &str,
    key: &str,
    file: &Payload,
    label: &str,
    place: Option<&Place>,
    days: u32,
) -> Result<Sent, Problem> {
    let url = normalize_url(url);
    let agent = agent();
    let auth = bearer(key);
    let label = label.trim();
    match target {
        Target::Notes => {
            let title = if label.is_empty() { file.name.rsplit_once('.').map_or(&*file.name, |(s, _)| s) } else { label };
            let note = ok(answer(
                agent.post(format!("{url}/api/v1/notes")).header("Authorization", &auth)
                    .send_json(json!({"title": title, "markdown": ""})),
            )?)?;
            let id = note.json["id"].as_str().ok_or_else(|| Problem::Other("no note id".into()))?;
            ok(answer(
                agent.post(format!("{url}/api/v1/notes/{id}/attachments")).header("Authorization", &auth)
                    .query("name", &file.name).header("Content-Type", file.mime).send(&file.bytes[..]),
            )?)?;
            Ok(Sent::default())
        }
        Target::Paper => {
            // nexpaper takes the title from the file name.
            let name = if label.is_empty() { file.name.clone() } else { with_extension(label, &file.name) };
            let (body, boundary) = multipart(&name, file);
            ok(answer(
                agent.post(format!("{url}/api/v1/documents")).header("Authorization", &auth)
                    .header("Content-Type", format!("multipart/form-data; boundary={boundary}")).send(&body[..]),
            )?)?;
            Ok(Sent::default())
        }
        Target::Trans => {
            let name = match place {
                // The drawer keeps the guest link it has, or has none: sending
                // must not open everything in it to guests.
                Some(Place::Existing(d)) => {
                    tus_upload(&agent, &url, &auth, d.id, file)?;
                    return Ok(Sent { link: None, drawer: Some(d.name.clone()) });
                }
                Some(Place::New(name)) => name,
                None => return Err(Problem::Other("no drawer".into())),
            };
            let until = chrono::Utc::now() + chrono::Duration::days(days.clamp(1, 365) as i64);
            let drawer = ok(answer(
                agent.post(format!("{url}/api/drawers")).header("Authorization", &auth)
                    .send_json(json!({"name": name, "expires_at": until.to_rfc3339()})),
            )?)?;
            let id = drawer.json["id"].as_i64().ok_or_else(|| Problem::Other("no drawer id".into()))?;
            tus_upload(&agent, &url, &auth, id, file)?;
            let link = ok(answer(
                agent.post(format!("{url}/api/drawers/{id}/guest-link/ensure")).header("Authorization", &auth).send_empty(),
            )?)?;
            let shown = link.json["link"]["url"].as_str().map(|u| absolute(&url, u));
            if shown.is_none() && link.json["allowed"] == false {
                return Err(Problem::NoGuestLinks);
            }
            let drawer = shown.is_none().then(|| name.clone());
            Ok(Sent { link: shown, drawer })
        }
    }
}

/// One file through nextrans's tus server, in pieces.
fn tus_upload(agent: &ureq::Agent, url: &str, auth: &str, drawer: i64, file: &Payload) -> Result<(), Problem> {
    let meta = format!("drawer {},name {}", base64_lite(&drawer.to_string()), base64_lite(&file.name));
    let start = ok(answer(
        agent.post(format!("{url}/api/uploads")).header("Authorization", auth).header("Tus-Resumable", "1.0.0")
            .header("Upload-Length", file.bytes.len().to_string()).header("Upload-Metadata", meta).send_empty(),
    )?)?;
    let location = start.location.ok_or_else(|| Problem::Other("no upload address".into()))?;
    if location.ends_with("/done") {
        return Ok(());
    }
    let target = absolute(url, &location);
    const PIECE: usize = 8 * 1024 * 1024;
    let mut offset = 0;
    while offset < file.bytes.len() {
        let end = (offset + PIECE).min(file.bytes.len());
        ok(answer(
            agent.patch(&target).header("Authorization", auth).header("Tus-Resumable", "1.0.0")
                .header("Upload-Offset", offset.to_string())
                .header("Content-Type", "application/offset+octet-stream").send(&file.bytes[offset..end]),
        )?)?;
        offset = end;
    }
    Ok(())
}

/// `/x` against `https://host` → `https://host/x`; absolute links stay.
fn absolute(base: &str, link: &str) -> String {
    if link.contains("://") { link.to_string() } else { format!("{base}/{}", link.trim_start_matches('/')) }
}

/// "Rechnung März" with "Screenshot.png" → "Rechnung März.png"; no slashes.
fn with_extension(label: &str, file: &str) -> String {
    let ext = file.rsplit_once('.').map(|(_, e)| e).unwrap_or("png");
    format!("{}.{ext}", label.replace(['/', '\\'], "-"))
}

/// A multipart/form-data body with the one field `file`.
fn multipart(name: &str, file: &Payload) -> (Vec<u8>, String) {
    let boundary = format!("nexshot{:016x}", rand_u64());
    let quoted = name.replace(['"', '\r', '\n'], "_");
    let mut body = Vec::with_capacity(file.bytes.len() + 300);
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{quoted}\"\r\nContent-Type: {}\r\n\r\n",
            file.mime
        )
        .as_bytes(),
    );
    body.extend_from_slice(&file.bytes);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    (body, boundary)
}

fn rand_u64() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
    h.finish()
}

/// Standard base64 of a short text, for tus metadata.
fn base64_lite(s: &str) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let b = s.as_bytes();
    let mut out = String::with_capacity(b.len().div_ceil(3) * 4);
    for chunk in b.chunks(3) {
        let n = (chunk[0] as u32) << 16 | (*chunk.get(1).unwrap_or(&0) as u32) << 8 | *chunk.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Against running apps: `NEXSHOT_TEST_APPS=file cargo test live -- --ignored --nocapture`,
    /// the file holding lines `app url key`.
    #[test]
    #[ignore]
    fn live() {
        let list = std::fs::read_to_string(std::env::var("NEXSHOT_TEST_APPS").unwrap()).unwrap();
        let png = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/data/test.png")).unwrap_or_else(|_| tiny_png());
        for line in list.lines().filter(|l| !l.trim().is_empty()) {
            let mut parts = line.split_whitespace();
            let (app, url, key) = (parts.next().unwrap(), parts.next().unwrap(), parts.next().unwrap());
            let t = Target::ALL.into_iter().find(|t| t.id() == app).unwrap();
            println!("{app} check: {:?}", check(t, url, key));
            println!("{app} bad key: {:?}", check(t, url, "nope"));
            let file = Payload { bytes: png.clone(), name: "Screenshot_test.png".into(), mime: "image/png" };
            let new = Place::New("Rechnung März".into());
            println!("{app} send: {:?}", send(t, url, key, &file, "Rechnung März", Some(&new), 7));
            if t == Target::Trans {
                let list = drawers(url, key).unwrap();
                println!("{app} drawers: {list:?}");
                for d in list {
                    println!("{app} into {}: {:?}", d.name, send(t, url, key, &file, "", Some(&Place::Existing(d.clone())), 7));
                }
                let gone = Drawer { id: 999_999, name: "gone".into(), owner: None };
                println!("{app} gone: {:?}", send(t, url, key, &file, "", Some(&Place::Existing(gone)), 7));
            }
            // NEXSHOT_TEST_VIDEO=file.mp4 (or .ts) sends a video too, where the app takes one.
            if let (Ok(video), true) = (std::env::var("NEXSHOT_TEST_VIDEO"), t.takes("video/mp4")) {
                let mime = if video.ends_with(".ts") { "video/mp2t" } else { "video/mp4" };
                let name = if mime == "video/mp2t" { "Recording_test.ts" } else { "Recording_test.mp4" };
                let file = Payload { bytes: std::fs::read(&video).unwrap(), name: name.into(), mime };
                println!("{app} video: {:?}", send(t, url, key, &file, "Video aus nexshot", Some(&new), 7));
            }
        }
    }

    fn tiny_png() -> Vec<u8> {
        let mut out = Vec::new();
        let mut e = png::Encoder::new(&mut out, 2, 2);
        e.set_color(png::ColorType::Rgba);
        e.write_header().unwrap().write_image_data(&[200u8; 16]).unwrap();
        out
    }

    #[test]
    fn base64_matches_the_standard() {
        assert_eq!(base64_lite(""), "");
        assert_eq!(base64_lite("f"), "Zg==");
        assert_eq!(base64_lite("fo"), "Zm8=");
        assert_eq!(base64_lite("foo"), "Zm9v");
        assert_eq!(base64_lite("Bild März.png"), "QmlsZCBNw6Ryei5wbmc=");
    }

    #[test]
    fn addresses_are_tidied() {
        assert_eq!(normalize_url(" notes.example.org/ "), "https://notes.example.org");
        assert_eq!(normalize_url("http://10.0.0.5:8570"), "http://10.0.0.5:8570");
        assert_eq!(absolute("https://h", "/s/abc"), "https://h/s/abc");
        assert_eq!(absolute("https://h", "https://x/s"), "https://x/s");
    }

    #[test]
    fn only_drawers_that_take_files_are_offered() {
        let list = json!({
            "own": [{"id": 3, "name": "Fotos", "level": "owner", "owner": {"name": "Alex"}}],
            "shared": [
                {"id": 5, "name": "Haus", "level": "edit", "owner": {"name": "Sam"}},
                {"id": 6, "name": "Nur lesen", "level": "read", "owner": {"name": "Sam"}},
            ],
        });
        assert_eq!(
            writable(&list),
            Some(vec![
                Drawer { id: 3, name: "Fotos".into(), owner: None },
                Drawer { id: 5, name: "Haus".into(), owner: Some("Sam".into()) },
            ])
        );
        assert_eq!(writable(&json!({"detail": "x"})), None);
        assert_eq!(writable(&Value::Null), None);
    }

    #[test]
    fn a_title_keeps_the_file_kind() {
        assert_eq!(with_extension("Rechnung 3/2026", "Screenshot_1.png"), "Rechnung 3-2026.png");
    }
}
