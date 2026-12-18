//! `nexshot --check`: what works here and what is missing, for people and for
//! the package tests. Needs no Wayland session.

use crate::hotkey::Desktop;

/// One line per part; true if everything nexshot needs is there.
pub fn run() -> bool {
    let mut ok = true;
    let mut line = |part: &str, result: Result<String, String>, needed: bool| {
        match &result {
            Ok(what) => println!("  ok       {part}: {what}"),
            Err(why) => {
                println!("  {}  {part}: {why}", if needed { "MISSING" } else { "missing" });
                ok &= !needed;
            }
        }
    };
    let desktop = Desktop::current();
    println!("nexshot {} on {}", env!("CARGO_PKG_VERSION"), desktop.name());

    let langs = crate::ocr::installed_languages();
    line(
        "text recognition",
        if langs.is_empty() { Err("tesseract with a language".into()) } else { Ok(langs.join(", ")) },
        true,
    );
    line("video", crate::record::plan().map(|p| p.describe()), true);
    line(
        "sound in videos",
        crate::record::aac_encoder().map(String::from).ok_or_else(|| "an AAC encoder (gst-libav)".into()),
        false,
    );
    line(
        "area of a shared screen",
        if crate::record::has_element("videocrop") { Ok("videocrop".into()) } else { Err("gst-plugins-good (videocrop)".into()) },
        // KDE Plasma records the area itself.
        desktop != Desktop::Kde,
    );
    line(
        "font",
        crate::render::load_font().map(|_| "found".to_string()).ok_or_else(|| "no font (fontconfig)".into()),
        false,
    );
    line("opening links", program("xdg-open").map(|_| "xdg-open".into()), false);
    ok
}

fn program(name: &str) -> Result<(), String> {
    let found = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).any(|d| d.join(name).is_file()))
        .unwrap_or(false);
    if found { Ok(()) } else { Err(name.into()) }
}
