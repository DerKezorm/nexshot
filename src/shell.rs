//! nexshot's surfaces above the desktop: layer surfaces where the desktop
//! offers wlr-layer-shell (KDE Plasma, Sway, Hyprland, niri), plain windows
//! where it does not (GNOME). A window cannot stay above everything or place
//! itself, so there the overlay is a full-screen window, a pin a small
//! window the desktop places, and the recording panel a window of its own.

use smithay_client_toolkit::reexports::client::protocol::wl_surface::WlSurface;
use smithay_client_toolkit::shell::WaylandSurface;
use smithay_client_toolkit::shell::wlr_layer::{Anchor, KeyboardInteractivity, LayerSurface};
use smithay_client_toolkit::shell::xdg::window::Window;

pub enum Shell {
    Layer(LayerSurface),
    Window(Window),
}

/// What a surface is for, which decides how it is made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// Covers a whole output and takes the keyboard.
    Overlay,
    /// A small picture that stays on the screen.
    Pin,
    /// The countdown badge; layer surfaces only.
    Countdown,
    /// The frame and panel of a recording.
    Recording,
}

impl Role {
    pub fn namespace(self) -> &'static str {
        match self {
            Role::Overlay => "nexshot",
            Role::Pin => "nexshot-pin",
            Role::Countdown => "nexshot-timer",
            Role::Recording => "nexshot-recording",
        }
    }
}

impl Shell {
    pub fn wl_surface(&self) -> &WlSurface {
        match self {
            Shell::Layer(l) => l.wl_surface(),
            Shell::Window(w) => w.wl_surface(),
        }
    }

    pub fn commit(&self) {
        match self {
            Shell::Layer(l) => l.commit(),
            Shell::Window(w) => w.commit(),
        }
    }

    pub fn window(&self) -> Option<&Window> {
        match self {
            Shell::Window(w) => Some(w),
            Shell::Layer(_) => None,
        }
    }

    pub fn is_window(&self) -> bool {
        matches!(self, Shell::Window(_))
    }

    // A window takes the keyboard when it is focused and is placed by the
    // desktop; these only matter for layer surfaces.

    pub fn set_keyboard_interactivity(&self, k: KeyboardInteractivity) {
        if let Shell::Layer(l) = self {
            l.set_keyboard_interactivity(k);
        }
    }

    pub fn set_anchor(&self, a: Anchor) {
        if let Shell::Layer(l) = self {
            l.set_anchor(a);
        }
    }

    pub fn set_exclusive_zone(&self, z: i32) {
        if let Shell::Layer(l) = self {
            l.set_exclusive_zone(z);
        }
    }

    pub fn set_margin(&self, top: i32, right: i32, bottom: i32, left: i32) {
        if let Shell::Layer(l) = self {
            l.set_margin(top, right, bottom, left);
        }
    }

    /// The size in logical units; a window is held to it.
    pub fn set_size(&self, w: u32, h: u32) {
        match self {
            Shell::Layer(l) => l.set_size(w, h),
            Shell::Window(win) if w > 0 && h > 0 => {
                win.set_min_size(Some((w, h)));
                win.set_max_size(Some((w, h)));
            }
            Shell::Window(_) => {}
        }
    }
}
