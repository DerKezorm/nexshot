//! The words nexshot shows. English is written here, next to the name of
//! each text; every other language is a file in `i18n/` (`de.toml` and so
//! on), built into the program. A new language: copy `i18n/de.toml` to
//! `i18n/<code>.toml` (the code of the locale, like `fr` or `pt_BR`),
//! translate the right-hand sides and build. A word a file lacks shows in
//! English; the tests name every gap.
//!
//! The language is the one chosen in the settings, else the desktop's
//! (`LC_ALL`, `LC_MESSAGES`, `LANG`), else English.

use std::collections::HashMap;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

macro_rules! texts {
    ($($name:ident => $en:expr,)*) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum Text {
            $($name,)*
        }

        impl Text {
            #[cfg(test)]
            pub const ALL: &[Text] = &[$(Text::$name,)*];

            /// The name of the text in the language files.
            pub fn key(self) -> &'static str {
                match self {
                    $(Text::$name => stringify!($name),)*
                }
            }

            pub fn english(self) -> &'static str {
                match self {
                    $(Text::$name => $en,)*
                }
            }
        }
    };
}

texts! {
    Hint => "Drag to select an area, or click a window  ·  Esc cancels",
    Copy => "Copy",
    Save => "Save",
    Close => "Cancel (Esc)",
    Saved => "Screenshot saved",
    CaptureFailed => "Screenshot failed",
    ActionFailed => "That did not work",
    Select => "Select: move the area, or click something drawn to move, recolour or delete it",
    Arrow => "Arrow",
    Rect => "Box; Shift for a square",
    Line => "Line; Shift for steps of 45°",
    Ellipse => "Ellipse; Shift for a circle",
    Blur => "Blur, soft; to hide something for good, pixelate it",
    Spotlight => "Spotlight: everything else goes darker; several light up together",
    Magnify => "Magnifier: press on a spot and drag the lens where it should sit",
    Pen => "Pen",
    Marker => "Highlighter",
    TextTool => "Text",
    Number => "Numbered marker, counts up; click one to take it away",
    Pixelate => "Pixelate",
    Size => "Size (mouse wheel)",
    Undo => "Undo (Ctrl+Z)",
    Redo => "Redo (Ctrl+Shift+Z)",
    Ocr => "Find text to select and copy (OCR)",
    Recognizing => "Reading text…",
    TextCopied => "Text copied",
    NoText => "No text found in the area",
    NoTesseract => "Text recognition needs tesseract (and its language data) installed",
    SaveAs => "Save as…",
    SaveAsTitle => "Save screenshot",
    Settings => "Settings",
    TextMode => "Text",
    Back => "Back to drawing (Esc)",
    SelectAll => "Select all (Ctrl+A)",
    CopyAll => "Copy all text",
    CopySelection => "Copy text",
    SettingsTitle => "nexshot settings",
    Folders => "Folders",
    Screenshots => "Screenshots",
    Videos => "Recordings",
    Change => "Change…",
    ChooseFolder => "Choose a folder",
    FileName => "File name",
    Example => "Example",
    Placeholders => "%Y year  %m month  %d day  %H hour  %M minute  %S second",
    Automatic => "Automatic",
    Hotkey => "Bind the command nexshot to a key in your system settings (Keyboard › Shortcuts), for example Meta+Shift+S.",
    HotkeyKeys => "Meta+Shift+S",
    HotkeyOurs => "{} starts nexshot.",
    HotkeyTaken => "{} belongs to {} now.",
    HotkeyTake => "Use for nexshot",
    HotkeyFree => "No key starts nexshot yet.",
    HotkeyUse => "Use {}",
    HotkeyConfig => "Add this line to your desktop's configuration:",
    HotkeyNotice => "Choose the key for nexshot under Settings › Shortcuts.",
    Video => "Video",
    VideoTip => "Record the area as a video (Ctrl+R)",
    RecStop => "Stop",
    RecStopTip => "Stop and save (or press the nexshot key again)",
    RecDiscard => "Discard the recording",
    RecSaved => "Recording saved",
    RecFailed => "Recording failed",
    RecMissing => "Video recording needs",
    PortalOtherScreen => "Share the screen the area is on.",
    RecRunning => "Recording",
    RecStopWithKey => "Press the nexshot key again to stop.",
    PortalRefused => "The desktop did not allow the screenshot. Press the nexshot key again and choose Allow.",
    Scroll => "Scroll",
    ScrollTip => "Capture more than the screen: scroll inside the area, then copy or save (Ctrl+L)",
    ScrollHint => "Scroll now",
    ScrollLost => "Too fast, scroll back a bit",
    ScrollDiscard => "Discard",
    ScrollCopied => "Long screenshot copied",
    ScrollFull => "The image has reached its maximum height.",
    NexappsIntro => "Optional: send captures to your own nex apps. Keys stay in the keyring.",
    NotLinked => "Not connected",
    LinkedAs => "Connected · {}",
    Connect => "Connect…",
    Disconnect => "Disconnect",
    Address => "Address",
    ApiKey => "API key",
    PasteKey => "Paste with Ctrl+V",
    CheckSave => "Check and save",
    Cancel => "Cancel",
    Checking => "Checking…",
    NotesKey => "Make an API key in nexnotes that may write.",
    PaperKey => "Make an API key in nexpaper with the right “upload”.",
    TransKey => "Make an API key in nextrans with “read and write”.",
    TransDays => "Drawers run out after",
    Days => "{} days",
    Day1 => "1 day",
    ProblemUnreachable => "Not reachable: {}",
    ProblemNotTheApp => "No {} answers at this address.",
    ProblemBadKey => "The key is wrong, revoked or ran out.",
    ProblemRight => "The key lacks the right it needs.",
    ProblemNotAllowed => "The app refused it ({}).",
    ProblemTooLarge => "The file is too large for the app.",
    ProblemFull => "The storage in the app is full.",
    ProblemNoGuestLinks => "nextrans gives no guest links (switched off, or no https address).",
    ProblemDrawerGone => "This drawer is no longer there.",
    ProblemTooMany => "Too many files in a short time; try again later.",
    ProblemOther => "Error: {}",
    Send => "Send",
    SendTip => "Send to a nex app (Ctrl+E)",
    FieldNotes => "Title of the note",
    FieldPaper => "Title (empty: nexpaper suggests one)",
    FieldTrans => "Find or name a drawer",
    DrawersLoading => "Fetching the drawers…",
    DrawersNone => "No drawer yet: type a name for one",
    DrawerNew => "New drawer “{}”",
    Sending => "Sending…",
    SentNotes => "Saved in nexnotes",
    SentPaper => "Sent to nexpaper",
    SentDrawer => "Put into the drawer “{}”",
    SentTrans => "Link copied, runs out in {} days",
    SendFailed => "Sending to {} failed",
    PageSave => "General",
    PageOcr => "Text recognition",
    PageApps => "nex apps",
    PageKeys => "Shortcuts",
    PageAbout => "About nexshot",
    PinTip => "Pin: stays on top as a picture to move and zoom; Esc or right click closes it (Ctrl+P)",
    FillTip => "Fill: boxes and ellipses filled, text on a box of the colour (F)",
    QrLabel => "QR code",
    QrOpenTip => "Open the link of the QR code and copy it: {}",
    QrCopyTip => "Copy what the QR code says: {}",
    QrOpened => "Link from the QR code opened and copied",
    QrCopied => "QR code copied",
    DelayTip => "Timer: takes the picture in {} seconds, time to open a menu",
    DelayTitle => "Timer",
    DelayIntro => "Wait before the picture",
    Seconds => "{} s",
    RecReady => "Ready",
    RecStart => "Record",
    RecStartTip => "Start recording (Enter)",
    SoundSystem => "System sound",
    SoundMic => "Microphone",
    SoundSystemTip => "Record what the computer plays: on or off",
    SoundMicTip => "Record the microphone: on or off",
    AboutWhat => "Screenshots and recordings for Linux",
    AboutLicence => "Licence: {}",
    AboutFree => "Free software: you may use, change and pass it on under this licence.",
    AboutLibs => "Libraries in nexshot",
    AboutMore => "These bring further libraries along, under {}.",
    AboutPrograms => "Programs nexshot calls (not included)",
    ProgOcr => "text recognition",
    ProgVideo => "video recording",
    ProgFont => "finds the desktop's font",
    OcrIntro => "The languages the text button looks for. Automatic takes your desktop's language and English.",
    HotkeyTitle => "Key for nexshot",
    InOverlay => "While selecting",
    SendTo => "Send to {}",
    RecKeep => "Don't send, keep the video in the folder",
    FullScreen => "Whole screen",
    ShortcutCopy => "Enter, Ctrl+C",
    ShortcutCopyDo => "Copy to the clipboard",
    ShortcutSave => "Ctrl+S",
    ShortcutSaveDo => "Save to the screenshot folder",
    ShortcutSaveAs => "Ctrl+Shift+S",
    ShortcutSaveAsDo => "Save as…",
    ShortcutVideo => "Ctrl+R",
    ShortcutVideoDo => "Record the area as a video",
    ShortcutScroll => "Ctrl+L",
    ShortcutScrollDo => "Scrolling capture",
    ShortcutSend => "Ctrl+E",
    ShortcutSendDo => "Send to a nex app",
    ShortcutPin => "Ctrl+P",
    ShortcutPinDo => "Pin on screen",
    ShortcutUndo => "Ctrl+Z, Ctrl+Y",
    ShortcutUndoDo => "Undo, redo",
    ShortcutDelete => "Del",
    ShortcutDeleteDo => "Delete what is chosen with V",
    ShortcutTools => "V A L R E P M T N Z H X B",
    ShortcutToolsDo => "The bar's tools, left to right",
    ShortcutFill => "F",
    ShortcutFillDo => "Fill on or off: boxes, ellipses, text",
    ShortcutWheel => "Mouse wheel",
    ShortcutWheelDo => "Line size while drawing",
    ShortcutShift => "Shift",
    ShortcutShiftDo => "Square, circle, 45° lines",
    ShortcutNewLine => "Shift+Enter",
    ShortcutNewLineDo => "New line in a text",
    ShortcutCancel => "Esc, right click",
    ShortcutCancelDo => "Cancel",
    LangDeu => "German",
    LangEng => "English",
    LangFra => "French",
    LangSpa => "Spanish",
    LangIta => "Italian",
    LangNld => "Dutch",
    LangPol => "Polish",
    LangPor => "Portuguese",
    LangTur => "Turkish",
    LangCes => "Czech",
    LangSwe => "Swedish",
    LangDan => "Danish",
    LangRus => "Russian",
    LangUkr => "Ukrainian",
    LangChiSim => "Chinese",
    LangJpn => "Japanese",
    LanguageName => "English",
    LanguageSystem => "As the system",
    LanguageTitle => "Language",
    ThousandsSep => ",",
}

// `FILES`: (code, contents) of every file in i18n/, from build.rs.
include!(concat!(env!("OUT_DIR"), "/languages.rs"));

/// A language from a file: its code and its words by key.
struct Lang {
    code: &'static str,
    words: HashMap<String, &'static str>,
}

fn table() -> &'static [Lang] {
    static TABLE: OnceLock<Vec<Lang>> = OnceLock::new();
    TABLE.get_or_init(|| {
        FILES
            .iter()
            .filter_map(|(code, text)| match text.parse::<toml::Table>() {
                Ok(t) => Some(Lang {
                    code,
                    words: t
                        .into_iter()
                        .filter_map(|(k, v)| {
                            let s: &'static str = Box::leak(v.as_str()?.to_string().into_boxed_str());
                            Some((k, s))
                        })
                        .collect(),
                }),
                Err(e) => {
                    log::error!("i18n/{code}.toml: {e}");
                    None
                }
            })
            .collect()
    })
}

/// Index into `table()`, or `ENGLISH`.
static CURRENT: AtomicUsize = AtomicUsize::new(UNSET);
const ENGLISH: usize = usize::MAX;
const UNSET: usize = usize::MAX - 1;

/// The language for `choice`: a code from `languages()`, or "" for the desktop's.
fn pick(choice: &str) -> usize {
    let wanted = if choice.is_empty() {
        ["LC_ALL", "LC_MESSAGES", "LANG"]
            .iter()
            .find_map(|k| std::env::var(k).ok().filter(|v| !v.is_empty()))
            .unwrap_or_default()
    } else {
        choice.to_string()
    };
    // "de_DE.UTF-8" tries "de_DE", then "de".
    let full = wanted.split(['.', '@']).next().unwrap_or("");
    let short = full.split('_').next().unwrap_or("");
    let t = table();
    t.iter().position(|l| l.code == full).or_else(|| t.iter().position(|l| l.code == short)).unwrap_or(ENGLISH)
}

/// Switches the language: a code from `languages()`, or "" for the desktop's.
pub fn set_language(choice: &str) {
    CURRENT.store(pick(choice), Ordering::SeqCst);
}

fn current() -> Option<&'static Lang> {
    let mut i = CURRENT.load(Ordering::SeqCst);
    if i == UNSET {
        i = pick("");
        CURRENT.store(i, Ordering::SeqCst);
    }
    table().get(i)
}

/// The code of the language in use, like "de"; "en" for English.
pub fn language() -> &'static str {
    current().map(|l| l.code).unwrap_or("en")
}

/// Every language there is: (code, its own name), English first.
pub fn languages() -> Vec<(&'static str, &'static str)> {
    let mut all = vec![("en", Text::LanguageName.english())];
    all.extend(table().iter().map(|l| (l.code, l.words.get("LanguageName").copied().unwrap_or(l.code))));
    all
}

pub fn tr(t: Text) -> &'static str {
    current().and_then(|l| l.words.get(t.key()).copied()).unwrap_or_else(|| t.english())
}

/// The keys of the overlay, for the settings window: (keys, what they do).
pub fn shortcuts() -> Vec<(&'static str, &'static str)> {
    SHORTCUTS.iter().map(|(k, d)| (tr(*k), tr(*d))).collect()
}

const SHORTCUTS: [(Text, Text); 15] = [
    (Text::ShortcutCopy, Text::ShortcutCopyDo),
    (Text::ShortcutSave, Text::ShortcutSaveDo),
    (Text::ShortcutSaveAs, Text::ShortcutSaveAsDo),
    (Text::ShortcutVideo, Text::ShortcutVideoDo),
    (Text::ShortcutScroll, Text::ShortcutScrollDo),
    (Text::ShortcutSend, Text::ShortcutSendDo),
    (Text::ShortcutPin, Text::ShortcutPinDo),
    (Text::ShortcutUndo, Text::ShortcutUndoDo),
    (Text::ShortcutDelete, Text::ShortcutDeleteDo),
    (Text::ShortcutTools, Text::ShortcutToolsDo),
    (Text::ShortcutFill, Text::ShortcutFillDo),
    (Text::ShortcutWheel, Text::ShortcutWheelDo),
    (Text::ShortcutShift, Text::ShortcutShiftDo),
    (Text::ShortcutNewLine, Text::ShortcutNewLineDo),
    (Text::ShortcutCancel, Text::ShortcutCancelDo),
];

/// 12345 as "12,345", with the language's separator.
pub fn thousands(n: usize) -> String {
    let sep = tr(Text::ThousandsSep);
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push_str(sep);
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_language_file_has_every_text_and_nothing_else() {
        assert!(!FILES.is_empty(), "no files in i18n/");
        let keys: std::collections::BTreeSet<&str> = Text::ALL.iter().map(|t| t.key()).collect();
        for (code, text) in FILES {
            let t: toml::Table = text.parse().unwrap_or_else(|e| panic!("i18n/{code}.toml: {e}"));
            let have: std::collections::BTreeSet<&str> = t.keys().map(|k| k.as_str()).collect();
            let missing: Vec<_> = keys.difference(&have).collect();
            let unknown: Vec<_> = have.difference(&keys).collect();
            assert!(missing.is_empty(), "i18n/{code}.toml lacks {missing:?}");
            assert!(unknown.is_empty(), "i18n/{code}.toml has unknown {unknown:?}");
            for k in Text::ALL {
                let words = t[k.key()].as_str().unwrap_or_else(|| panic!("i18n/{code}.toml: {} is not text", k.key()));
                assert!(!words.is_empty(), "i18n/{code}.toml: {} is empty", k.key());
                assert_eq!(
                    words.matches("{}").count(),
                    k.english().matches("{}").count(),
                    "i18n/{code}.toml: {} must keep its {{}}",
                    k.key()
                );
            }
        }
    }

    #[test]
    fn the_language_follows_the_choice_then_the_desktop() {
        assert_eq!(pick("de"), table().iter().position(|l| l.code == "de").unwrap());
        assert_eq!(table()[pick("de_AT.UTF-8")].code, "de");
        assert_eq!(pick("en"), ENGLISH);
        assert_eq!(pick("xx"), ENGLISH);
        assert!(languages().iter().any(|(c, n)| *c == "de" && *n == "Deutsch"));
        assert_eq!(languages()[0], ("en", "English"));
    }
}
