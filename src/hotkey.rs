//! The key that starts nexshot: Meta+Shift+S. On KDE Plasma and GNOME nexshot
//! binds it itself, through KDE's global shortcuts service or GNOME's custom
//! keybindings; on other desktops the key lives in the desktop's own
//! configuration file, and nexshot names the line to add.

use std::process::Command;

use anyhow::{Context, Result, anyhow, bail};
use zbus::Connection;

/// Meta+Shift+S as Qt writes it: META | SHIFT | Key_S.
const KDE_KEY: i32 = 0x1000_0000 | 0x0200_0000 | 0x53;
const KDE_COMPONENT: &str = "io.github.derkezorm.nexshot.desktop";
const GNOME_KEYS: &str = "org.gnome.settings-daemon.plugins.media-keys";
const GNOME_PATH: &str = "/org/gnome/settings-daemon/plugins/media-keys/custom-keybindings/nexshot/";
const GNOME_BINDING: &str = "<Shift><Super>s";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Desktop {
    Kde,
    Gnome,
    Sway,
    Hyprland,
    Niri,
    Other,
}

impl Desktop {
    pub fn current() -> Desktop {
        let names = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default().to_lowercase();
        Desktop::from_names(&names)
    }

    fn from_names(names: &str) -> Desktop {
        // A colon-separated list, like "ubuntu:GNOME".
        for name in names.split(':') {
            match name {
                "kde" => return Desktop::Kde,
                "gnome" | "gnome-classic" | "gnome-flashback" => return Desktop::Gnome,
                "sway" => return Desktop::Sway,
                "hyprland" => return Desktop::Hyprland,
                "niri" => return Desktop::Niri,
                _ => {}
            }
        }
        Desktop::Other
    }

    pub fn name(self) -> &'static str {
        match self {
            Desktop::Kde => "KDE Plasma",
            Desktop::Gnome => "GNOME",
            Desktop::Sway => "Sway",
            Desktop::Hyprland => "Hyprland",
            Desktop::Niri => "niri",
            Desktop::Other => "another desktop",
        }
    }

    /// The line for the desktop's configuration file, where nexshot cannot bind the key.
    pub fn config_line(self) -> Option<&'static str> {
        match self {
            Desktop::Sway => Some("bindsym Mod4+Shift+s exec nexshot"),
            Desktop::Hyprland => Some("bind = SUPER SHIFT, S, exec, nexshot"),
            Desktop::Niri => Some("Mod+Shift+S { spawn \"nexshot\"; }"),
            _ => None,
        }
    }
}

/// Who has the key now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    /// nexshot starts with it.
    Ours,
    /// Another program has it; its name.
    Taken(String),
    Free,
    /// nexshot cannot tell or bind it here.
    Unknown,
}

pub fn state() -> State {
    let result = match Desktop::current() {
        Desktop::Kde => zbus::block_on(kde_state()),
        Desktop::Gnome => gnome_state(),
        _ => return State::Unknown,
    };
    result.unwrap_or_else(|e| {
        log::warn!("reading the key: {e:#}");
        State::Unknown
    })
}

/// Binds Meta+Shift+S to nexshot, taking it from whoever had it.
pub fn bind() -> Result<()> {
    match Desktop::current() {
        Desktop::Kde => zbus::block_on(kde_bind()),
        Desktop::Gnome => gnome_bind(),
        _ => bail!("this desktop keeps its keys in its own configuration"),
    }
}

// KDE: org.kde.KGlobalAccel. A shortcut is named by four strings: component,
// action, and their names for people; keys are lists of up to four ints.

/// Component, action and their names for people (D-Bus `as`).
type ActionId = Vec<String>;
/// Key lists as D-Bus `a(ai)`: each a struct around up to four ints.
type Keys = Vec<(Vec<i32>,)>;
/// actionUnique, actionFriendly, componentUnique, componentFriendly,
/// contextUnique, contextFriendly, keys, defaultKeys (as Plasma 6 sends it).
type ShortcutInfo = (String, String, String, String, String, String, Vec<i32>, Vec<i32>);

async fn kglobalaccel(conn: &Connection, method: &str, body: &(impl serde::Serialize + zbus::zvariant::DynamicType)) -> Result<zbus::Message> {
    conn.call_method(Some("org.kde.kglobalaccel"), "/kglobalaccel", Some("org.kde.KGlobalAccel"), method, body)
        .await
        .with_context(|| format!("kglobalaccel {method}"))
}

async fn kde_holders(conn: &Connection) -> Result<Vec<ShortcutInfo>> {
    let reply = kglobalaccel(conn, "getGlobalShortcutsByKey", &(KDE_KEY,)).await?;
    Ok(reply.body().deserialize()?)
}

async fn kde_state() -> Result<State> {
    let conn = Connection::session().await?;
    let holders = kde_holders(&conn).await?;
    Ok(match holders.iter().find(|h| h.2 != KDE_COMPONENT) {
        _ if holders.iter().any(|h| h.2 == KDE_COMPONENT) => State::Ours,
        Some(h) => State::Taken(if h.3.is_empty() { h.2.clone() } else { h.3.clone() }),
        None => State::Free,
    })
}

async fn kde_bind() -> Result<()> {
    let conn = Connection::session().await?;
    // The key leaves every action that has it.
    for h in kde_holders(&conn).await?.into_iter().filter(|h| h.2 != KDE_COMPONENT) {
        let id: ActionId = vec![h.2.clone(), h.0.clone(), h.3.clone(), h.1.clone()];
        let keys: Keys = kglobalaccel(&conn, "shortcutKeys", &(&id,)).await?.body().deserialize::<Keys>()?;
        let keys: Keys = keys.into_iter().filter(|k| k.0.first() != Some(&KDE_KEY)).collect();
        log::info!("taking Meta+Shift+S from {} / {}", h.2, h.0);
        // 2 = set present, 4 = do not load the saved keys over these.
        kglobalaccel(&conn, "setShortcutKeys", &(&id, keys, 6u32)).await?;
    }
    let id: ActionId = [KDE_COMPONENT, "_launch", "nexshot", "nexshot"].map(String::from).to_vec();
    kglobalaccel(&conn, "doRegister", &(&id,)).await?;
    let keys: Keys = vec![(vec![KDE_KEY, 0, 0, 0],)];
    kglobalaccel(&conn, "setShortcutKeys", &(&id, keys, 6u32)).await?;
    match kde_state().await? {
        State::Ours => Ok(()),
        other => Err(anyhow!("the key did not stick: {other:?}")),
    }
}

// GNOME: custom keybindings in GSettings, through the gsettings program.

fn gsettings(args: &[&str]) -> Result<String> {
    let out = Command::new("gsettings").args(args).output().context("gsettings")?;
    if !out.status.success() {
        bail!("gsettings {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// The paths in a GVariant string array as gsettings prints it: "@as []" or "['/a/', '/b/']".
fn parse_paths(s: &str) -> Vec<String> {
    s.trim_start_matches("@as")
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .split(',')
        .map(|p| p.trim().trim_matches('\'').to_string())
        .filter(|p| !p.is_empty())
        .collect()
}

fn gnome_binding(path: &str, key: &str) -> Result<String> {
    let v = gsettings(&["get", &format!("{GNOME_KEYS}.custom-keybinding:{path}"), key])?;
    Ok(v.trim_matches('\'').to_string())
}

fn gnome_state() -> Result<State> {
    let paths = parse_paths(&gsettings(&["get", GNOME_KEYS, "custom-keybindings"])?);
    for path in &paths {
        let binding = gnome_binding(path, "binding")?;
        if binding.eq_ignore_ascii_case(GNOME_BINDING) {
            let command = gnome_binding(path, "command")?;
            return Ok(if command.split_whitespace().next().is_some_and(|c| c.ends_with("nexshot")) {
                State::Ours
            } else {
                State::Taken(gnome_binding(path, "name")?)
            });
        }
    }
    Ok(State::Free)
}

fn gnome_bind() -> Result<()> {
    let mut paths = parse_paths(&gsettings(&["get", GNOME_KEYS, "custom-keybindings"])?);
    // Another custom binding on the key gives it up.
    for path in paths.clone() {
        if path != GNOME_PATH && gnome_binding(&path, "binding")?.eq_ignore_ascii_case(GNOME_BINDING) {
            gsettings(&["set", &format!("{GNOME_KEYS}.custom-keybinding:{path}"), "binding", "''"])?;
        }
    }
    let schema = format!("{GNOME_KEYS}.custom-keybinding:{GNOME_PATH}");
    gsettings(&["set", &schema, "name", "nexshot"])?;
    gsettings(&["set", &schema, "command", "nexshot"])?;
    gsettings(&["set", &schema, "binding", GNOME_BINDING])?;
    if !paths.iter().any(|p| p == GNOME_PATH) {
        paths.push(GNOME_PATH.into());
        let list: Vec<String> = paths.iter().map(|p| format!("'{p}'")).collect();
        gsettings(&["set", GNOME_KEYS, "custom-keybindings", &format!("[{}]", list.join(", "))])?;
    }
    Ok(())
}

/// On the first start: binds the key if it is free, else says where to take it.
pub fn first_start() {
    match state() {
        State::Free => match bind() {
            Ok(()) => log::info!("Meta+Shift+S now starts nexshot"),
            Err(e) => log::warn!("binding the key: {e:#}"),
        },
        State::Ours => {}
        State::Taken(_) | State::Unknown => {
            crate::notify("nexshot", crate::i18n::tr(crate::i18n::Text::HotkeyNotice));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_desktop_is_read_from_its_names() {
        assert_eq!(Desktop::from_names("kde"), Desktop::Kde);
        assert_eq!(Desktop::from_names("ubuntu:gnome"), Desktop::Gnome);
        assert_eq!(Desktop::from_names("hyprland"), Desktop::Hyprland);
        assert_eq!(Desktop::from_names("sway"), Desktop::Sway);
        assert_eq!(Desktop::from_names("xfce"), Desktop::Other);
        assert!(Desktop::Sway.config_line().is_some_and(|l| l.contains("exec nexshot")));
        assert!(Desktop::Kde.config_line().is_none());
    }

    #[test]
    fn gnome_lists_are_read_as_gsettings_prints_them() {
        assert!(parse_paths("@as []").is_empty());
        assert_eq!(
            parse_paths("['/org/a/custom0/', '/org/a/nexshot/']"),
            vec!["/org/a/custom0/".to_string(), "/org/a/nexshot/".to_string()]
        );
    }

    /// Reads the key on this desktop and binds it again (no change where
    /// nexshot has it already): `cargo test live_key -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn live_key() {
        println!("before: {:?}", state());
        // Reading another program's keys, as taking the key does.
        let spectacle: ActionId = ["org.kde.spectacle.desktop", "RectangularRegionScreenShot", "Spectacle", "x"].map(String::from).to_vec();
        let keys = zbus::block_on(async {
            let conn = Connection::session().await.unwrap();
            kglobalaccel(&conn, "shortcutKeys", &(&spectacle,)).await.unwrap().body().deserialize::<Keys>().unwrap()
        });
        println!("Spectacle's region keys: {keys:?}");
        bind().unwrap();
        assert_eq!(state(), State::Ours);
    }

    #[test]
    fn the_kde_key_is_meta_shift_s() {
        assert_eq!(KDE_KEY, 301989971);
    }
}
