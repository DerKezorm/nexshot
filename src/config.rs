//! User settings, stored as TOML in `$XDG_CONFIG_HOME/nexshot/config.toml`.

use std::path::PathBuf;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Folder that "Save" writes screenshots to.
    pub screenshot_dir: PathBuf,
    /// Folder that "Save" writes recordings to.
    pub video_dir: PathBuf,
    /// File name pattern, in strftime syntax, without extension.
    pub file_name: String,
    /// The same for recordings.
    pub video_file_name: String,
    /// Tesseract languages for text recognition; empty means the desktop's
    /// language and English.
    pub ocr_languages: Vec<String>,
    /// The nex apps captures can be sent to. Their keys are in the keyring.
    pub nexapps: NexApps,
    /// Videos take what the computer plays; switched in the recording panel.
    pub record_system_sound: bool,
    /// Videos take the default microphone; switched in the recording panel.
    pub record_microphone: bool,
    /// Seconds the timer button waits before it takes the picture.
    pub delay_secs: u32,
    /// The language of nexshot: a code like "de", or empty for the desktop's.
    pub language: String,
    /// The screen-sharing portal's token, so it need not ask every time.
    pub screencast_token: String,
    /// The first start has looked after the key.
    pub hotkey_checked: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct NexApps {
    /// Addresses; empty means not connected.
    pub nexnotes: String,
    pub nexpaper: String,
    pub nextrans: String,
    /// How many days a nextrans drawer stays.
    pub nextrans_days: u32,
}

impl Default for NexApps {
    fn default() -> Self {
        Self { nexnotes: String::new(), nexpaper: String::new(), nextrans: String::new(), nextrans_days: 7 }
    }
}

impl NexApps {
    pub fn url(&self, t: crate::nexapps::Target) -> &str {
        use crate::nexapps::Target;
        match t {
            Target::Notes => &self.nexnotes,
            Target::Paper => &self.nexpaper,
            Target::Trans => &self.nextrans,
        }
    }

    pub fn set_url(&mut self, t: crate::nexapps::Target, url: String) {
        use crate::nexapps::Target;
        match t {
            Target::Notes => self.nexnotes = url,
            Target::Paper => self.nexpaper = url,
            Target::Trans => self.nextrans = url,
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
        let pictures = dirs::picture_dir().unwrap_or_else(|| home.join("Pictures"));
        let videos = dirs::video_dir().unwrap_or_else(|| home.join("Videos"));
        Self {
            screenshot_dir: pictures.join("Screenshots"),
            video_dir: videos.join("Screencasts"),
            file_name: "Screenshot_%Y-%m-%d_%H-%M-%S".into(),
            video_file_name: "Screencast_%Y-%m-%d_%H-%M-%S".into(),
            ocr_languages: Vec::new(),
            nexapps: NexApps::default(),
            record_system_sound: false,
            record_microphone: false,
            delay_secs: 3,
            language: String::new(),
            screencast_token: String::new(),
            hotkey_checked: false,
        }
    }
}

impl Config {
    pub fn path() -> PathBuf {
        dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("nexshot")
            .join("config.toml")
    }

    /// Reads the settings; writes the defaults first if there is no file yet, so
    /// people find a file to edit.
    pub fn load() -> Result<Self> {
        let path = Self::path();
        match std::fs::read_to_string(&path) {
            Ok(text) => toml::from_str(&text).with_context(|| format!("reading {}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let config = Self::default();
                if let Some(dir) = path.parent() {
                    std::fs::create_dir_all(dir).ok();
                }
                if let Ok(text) = toml::to_string_pretty(&config) {
                    std::fs::write(&path, text).ok();
                }
                Ok(config)
            }
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    pub fn save(&self) -> Result<()> {
        let path = Self::path();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let text = toml::to_string_pretty(self)?;
        // Write next to it, then rename, so a crash never leaves half a file.
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, text).with_context(|| format!("writing {}", tmp.display()))?;
        std::fs::rename(&tmp, &path).with_context(|| format!("writing {}", path.display()))?;
        Ok(())
    }

    /// The file name for a screenshot taken now, with extension. A broken
    /// pattern falls back to the default instead of failing.
    pub fn file_name_now(&self) -> String {
        format!("{}.png", format_name(&self.file_name))
    }

    pub fn screenshot_dir(&self) -> PathBuf {
        expand_home(&self.screenshot_dir)
    }

    pub fn video_dir(&self) -> PathBuf {
        expand_home(&self.video_dir)
    }

    /// A path in the screenshot folder that does not exist yet.
    pub fn new_screenshot_path(&self) -> PathBuf {
        unused_path(&expand_home(&self.screenshot_dir), &format_name(&self.file_name), "png")
    }

    /// A path in the recordings folder that does not exist yet.
    pub fn new_video_path(&self) -> PathBuf {
        unused_path(&expand_home(&self.video_dir), &format_name(&self.video_file_name), "mp4")
    }
}

fn unused_path(dir: &std::path::Path, stem: &str, ext: &str) -> PathBuf {
    let mut path = dir.join(format!("{stem}.{ext}"));
    let mut n = 2;
    while path.exists() {
        path = dir.join(format!("{stem}_{n}.{ext}"));
        n += 1;
    }
    path
}

/// Formats a strftime pattern; an invalid one or one that would leave the
/// folder (a slash) uses the default pattern.
pub fn format_name(pattern: &str) -> String {
    use std::fmt::Write;
    let now = chrono::Local::now();
    let mut out = String::new();
    if pattern.trim().is_empty() || write!(out, "{}", now.format(pattern)).is_err() || out.contains('/') {
        out = now.format("Screenshot_%Y-%m-%d_%H-%M-%S").to_string();
    }
    out
}

/// Lets people write `~/Pictures` in the config file.
fn expand_home(path: &std::path::Path) -> PathBuf {
    match path.strip_prefix("~") {
        Ok(rest) => dirs::home_dir().map(|h| h.join(rest)).unwrap_or_else(|| path.to_path_buf()),
        Err(_) => path.to_path_buf(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bad_file_name_patterns_fall_back() {
        assert!(format_name("Bild_%Y").starts_with("Bild_20"));
        assert!(format_name("%Q kaputt").starts_with("Screenshot_"));
        assert!(format_name("a/b").starts_with("Screenshot_"));
        assert!(format_name("  ").starts_with("Screenshot_"));
    }

    #[test]
    fn older_files_without_new_keys_still_load() {
        let c: Config = toml::from_str("file_name = \"x\"").unwrap();
        assert_eq!(c.file_name, "x");
        assert!(c.ocr_languages.is_empty());
        assert_eq!(c.nexapps.nextrans_days, 7);
        let c: Config = toml::from_str("[nexapps]\nnexnotes = \"https://n\"").unwrap();
        assert_eq!(c.nexapps.nexnotes, "https://n");
        assert_eq!(c.nexapps.nextrans_days, 7);
    }
}
