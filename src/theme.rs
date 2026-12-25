//! Dark or light. nexshot follows the colour scheme of the desktop, read from
//! the settings portal, also while it is running. A desktop that names no
//! preference gets the dark look.

use std::sync::atomic::{AtomicBool, Ordering};

use futures_util::StreamExt;
use smithay_client_toolkit::reexports::calloop::channel::Sender;
use zbus::{Connection, OwnedVariant, Proxy, Variant};

use crate::ipc::Msg;
use crate::render::Rgba;

/// The colours of everything nexshot draws around a capture. What ends up in
/// the picture (`annotate::COLORS`) is the same in both.
pub struct Theme {
    // Floating panels: toolbar, labels, tooltips, recording bar.
    pub panel: Rgba,
    /// The thin edge around panels, so they stand out on any screen.
    pub panel_edge: Rgba,
    pub panel_hover: Rgba,
    /// An input field on a panel.
    pub panel_field: Rgba,
    /// A tool or switch that is on.
    pub active: Rgba,
    pub text: Rgba,
    pub muted: Rgba,
    /// Something that cannot be used right now.
    pub disabled: Rgba,
    /// A switch that is off.
    pub off: Rgba,

    // The settings window.
    pub bg: Rgba,
    pub side_bg: Rgba,
    pub card: Rgba,
    pub field: Rgba,
    pub button: Rgba,
    pub button_hover: Rgba,
    pub line: Rgba,
    pub bad: Rgba,
    pub accent_hover: Rgba,
    /// Text on the accent colour.
    pub on_accent: Rgba,
}

pub static DARK: Theme = Theme {
    panel: Rgba(0x1e, 0x20, 0x24, 0xf2),
    panel_edge: Rgba(0xff, 0xff, 0xff, 0x38),
    panel_hover: Rgba(0x3a, 0x3e, 0x46, 0xff),
    panel_field: Rgba(0x10, 0x12, 0x15, 0xff),
    active: Rgba(0x4c, 0x8d, 0xff, 0x55),
    text: Rgba(0xf2, 0xf3, 0xf5, 0xff),
    muted: Rgba(0xa3, 0xa7, 0xae, 0xff),
    disabled: Rgba(0xf2, 0xf3, 0xf5, 0x55),
    off: Rgba(0xf2, 0xf3, 0xf5, 0x99),
    bg: Rgba(0x1e, 0x20, 0x24, 0xff),
    side_bg: Rgba(0x18, 0x1a, 0x1e, 0xff),
    card: Rgba(0x26, 0x29, 0x2e, 0xff),
    field: Rgba(0x2a, 0x2d, 0x33, 0xff),
    button: Rgba(0x33, 0x36, 0x3d, 0xff),
    button_hover: Rgba(0x40, 0x44, 0x4c, 0xff),
    line: Rgba(0x33, 0x36, 0x3d, 0xff),
    bad: Rgba(0xff, 0x8a, 0x80, 0xff),
    accent_hover: Rgba(0x6a, 0xa1, 0xff, 0xff),
    on_accent: Rgba(0xf2, 0xf3, 0xf5, 0xff),
};

pub static LIGHT: Theme = Theme {
    panel: Rgba(0xf4, 0xf5, 0xf8, 0xf7),
    panel_edge: Rgba(0x00, 0x00, 0x00, 0x38),
    panel_hover: Rgba(0xdf, 0xe1, 0xe7, 0xff),
    panel_field: Rgba(0xff, 0xff, 0xff, 0xff),
    active: Rgba(0x4c, 0x8d, 0xff, 0x55),
    text: Rgba(0x1c, 0x1e, 0x22, 0xff),
    muted: Rgba(0x5f, 0x64, 0x6e, 0xff),
    disabled: Rgba(0x1c, 0x1e, 0x22, 0x55),
    off: Rgba(0x1c, 0x1e, 0x22, 0x99),
    bg: Rgba(0xf3, 0xf4, 0xf7, 0xff),
    side_bg: Rgba(0xe8, 0xea, 0xef, 0xff),
    card: Rgba(0xff, 0xff, 0xff, 0xff),
    field: Rgba(0xf6, 0xf7, 0xf9, 0xff),
    button: Rgba(0xe3, 0xe5, 0xeb, 0xff),
    button_hover: Rgba(0xd5, 0xd8, 0xe0, 0xff),
    line: Rgba(0xd9, 0xdc, 0xe3, 0xff),
    bad: Rgba(0xc0, 0x28, 0x28, 0xff),
    accent_hover: Rgba(0x35, 0x78, 0xee, 0xff),
    on_accent: Rgba(0xff, 0xff, 0xff, 0xff),
};

static IS_LIGHT: AtomicBool = AtomicBool::new(false);

/// The colours to draw with now.
pub fn theme() -> &'static Theme {
    if is_light() { &LIGHT } else { &DARK }
}

pub fn is_light() -> bool {
    IS_LIGHT.load(Ordering::Relaxed)
}

/// True if that changed anything.
pub fn set_light(light: bool) -> bool {
    IS_LIGHT.swap(light, Ordering::Relaxed) != light
}

const NAMESPACE: &str = "org.freedesktop.appearance";
const KEY: &str = "color-scheme";

/// The portal's answer: 0 no preference, 1 dark, 2 light. The old `Read`
/// wraps the number in one more variant than `ReadOne`.
fn prefers_light(v: &Variant) -> bool {
    match v {
        Variant::Variant(inner) => prefers_light(inner),
        Variant::U32(n) => *n == 2,
        _ => false,
    }
}

/// Follows the desktop's colour scheme; ends only if there is no portal.
pub async fn watch(conn: &Connection, tx: Sender<Msg>) {
    let apply = |light: bool| {
        if set_light(light) {
            log::info!("colour scheme: {}", if light { "light" } else { "dark" });
            tx.send(Msg::ThemeChanged).ok();
        }
    };
    let run = async {
        let portal = Proxy::new(
            conn,
            "org.freedesktop.portal.Desktop",
            "/org/freedesktop/portal/desktop",
            "org.freedesktop.portal.Settings",
        )
        .await?;
        // Listen first, so a change during the first read is not lost.
        let mut changes = portal.receive_signal("SettingChanged").await?;
        let now: zbus::Result<OwnedVariant> = match portal.call("ReadOne", &(NAMESPACE, KEY)).await {
            Ok(v) => Ok(v),
            Err(_) => portal.call("Read", &(NAMESPACE, KEY)).await,
        };
        match now {
            Ok(v) => apply(prefers_light(&v)),
            Err(e) => log::debug!("no colour scheme from the portal: {e}"),
        }
        while let Some(change) = changes.next().await {
            let body = change.body();
            match body.deserialize::<(&str, &str, Variant)>() {
                Ok((NAMESPACE, KEY, value)) => apply(prefers_light(&value)),
                _ => continue,
            }
        }
        Ok::<_, zbus::Error>(())
    };
    if let Err(e) = run.await {
        log::debug!("no settings portal: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_wish_for_light_is_light() {
        assert!(!prefers_light(&Variant::U32(0)), "no preference");
        assert!(!prefers_light(&Variant::U32(1)), "dark");
        assert!(prefers_light(&Variant::U32(2)), "light");
        assert!(prefers_light(&Variant::Variant(Box::new(Variant::U32(2)))), "as the old Read answers");
        assert!(!prefers_light(&Variant::from("light")), "not a number");
    }

    /// WCAG contrast of `ink` on `ground`, both opaque.
    fn contrast(ink: Rgba, ground: Rgba) -> f32 {
        let lum = |c: Rgba| {
            let f = |v: u8| {
                let v = v as f32 / 255.0;
                if v <= 0.03928 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
            };
            0.2126 * f(c.0) + 0.7152 * f(c.1) + 0.0722 * f(c.2)
        };
        let (a, b) = (lum(ink), lum(ground));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[test]
    fn words_are_readable_in_both() {
        for (name, t) in [("dark", &DARK), ("light", &LIGHT)] {
            for (what, ink, ground) in [
                ("panel", t.text, t.panel),
                ("panel, hovered", t.text, t.panel_hover),
                ("panel field", t.text, t.panel_field),
                ("hint in a panel field", t.muted, t.panel_field),
                ("window", t.muted, t.bg),
                ("sidebar", t.muted, t.side_bg),
                ("card", t.muted, t.card),
                ("problem", t.bad, t.card),
                ("field", t.text, t.field),
                ("button", t.text, t.button_hover),
            ] {
                let c = contrast(ink, ground);
                assert!(c >= 4.5, "{name}, {what}: {c:.1}");
            }
        }
    }
}
