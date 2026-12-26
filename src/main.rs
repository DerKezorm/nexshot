//! nexshot: select a region of the screen, then copy or save it.
//!
//! Bind `nexshot` to a hotkey. The first call starts the background instance and
//! captures; later calls only ask that instance, which answers at once.

mod about;
mod annotate;
mod capture;
mod config;
mod check;
mod drawers;
mod hotkey;
mod i18n;
mod portal_cast;
mod shell;
mod ipc;
mod nexapps;
mod ocr;
mod overlay;
mod qr;
mod record;
mod recording;
mod render;
mod secrets;
mod settings;
mod stitch;
mod theme;
mod windows;

use std::process::ExitCode;

const HELP: &str = "\
nexshot - region screenshots for Wayland

Usage:
  nexshot            capture a region (starts nexshot in the background if needed)
  nexshot --daemon   start in the background without capturing (for autostart)
  nexshot --settings open the settings window
  nexshot --check    show what works here and what is missing
  nexshot --help     show this help
  nexshot --version  show the version

In the overlay: drag to select, drag the edges to resize, drag inside to move.
  Enter, Ctrl+C      copy to the clipboard (nothing is written to disk)
  Ctrl+S             save to the screenshot folder
  Ctrl+Shift+S       save as (choose folder and name)
  Ctrl+R             record the area as a video; press the nexshot key again
                     (or Stop) to end it, it lands in the recordings folder
  Ctrl+L             scrolling capture: scroll through the content yourself,
                     then copy, save or save as
  Ctrl+E             send to a connected nex app (nexnotes, nexpaper, nextrans):
                     type a title or pick a drawer, Enter sends
  Ctrl+P             pin the capture on the screen
  Ctrl+Z, Ctrl+Y     undo, redo
  Del                delete the shape chosen with V
  V A L R E P M T N Z H X B
                     the bar's tools, left to right: select, arrow, line,
                     rectangle, ellipse, pen, marker, text, number, magnifier,
                     spotlight, pixelate, blur
  F                  fill on or off for boxes, ellipses and text
  Shift              squares, circles and lines in steps of 45°
  mouse wheel        line size while drawing
  Esc, right click   cancel
The text button finds the text in the selection (needs tesseract); then drag
over words to mark them, Ctrl+A marks all, Enter or Ctrl+C copies.

Settings: ~/.config/nexshot/config.toml";

fn main() -> ExitCode {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("nexshot=info,warn")).init();

    let arg = std::env::args().nth(1);
    let start = match arg.as_deref() {
        None => ipc::Start::Capture,
        Some("--daemon") => ipc::Start::Nothing,
        Some("--settings") => ipc::Start::Settings,
        Some("--dump") => {
            let dir = std::env::args().nth(2).unwrap_or_else(|| ".".into());
            return match overlay::dump(std::path::Path::new(&dir)) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("{e:#}");
                    ExitCode::FAILURE
                }
            };
        }
        Some("--check") => {
            return if check::run() { ExitCode::SUCCESS } else { ExitCode::FAILURE };
        }
        Some("-h" | "--help") => {
            println!("{HELP}");
            return ExitCode::SUCCESS;
        }
        Some("-V" | "--version") => {
            println!("nexshot {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        Some(other) => {
            eprintln!("unknown argument {other}\n\n{HELP}");
            return ExitCode::FAILURE;
        }
    };

    match ipc::ask_running_instance(start) {
        Ok(true) => {
            if start == ipc::Start::Nothing {
                log::info!("nexshot is already running");
            }
            return ExitCode::SUCCESS;
        }
        Ok(false) => {}
        Err(e) => log::warn!("session bus: {e:#}"),
    }

    let config = match config::Config::load() {
        Ok(c) => c,
        Err(e) => {
            log::error!("{e:#}, using defaults");
            config::Config::default()
        }
    };
    i18n::set_language(&config.language);
    if let Err(e) = overlay::run(config, start) {
        log::error!("{e:#}");
        notify("nexshot", &format!("{e:#}"));
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

/// A desktop notification, sent on the side so nothing waits for it.
pub fn notify(summary: &str, body: &str) {
    let (summary, body) = (summary.to_string(), body.to_string());
    std::thread::spawn(move || {
        let result: zbus::Result<()> = zbus::block_on(async {
            let conn = zbus::Connection::session().await?;
            let hints: std::collections::HashMap<&str, zbus::Variant> = Default::default();
            conn.call_method(
                Some("org.freedesktop.Notifications"),
                "/org/freedesktop/Notifications",
                Some("org.freedesktop.Notifications"),
                "Notify",
                &("nexshot", 0u32, "io.github.derkezorm.nexshot", summary.as_str(), body.as_str(), Vec::<&str>::new(), hints, 4000i32),
            )
            .await?;
            Ok(())
        });
        if let Err(e) = result {
            log::debug!("notification: {e}");
        }
    });
}
