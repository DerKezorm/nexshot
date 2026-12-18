//! A screen stream through the desktop's screen-sharing dialog (the XDG
//! ScreenCast portal), for desktops without KWin's own screencast: GNOME,
//! Sway, Hyprland and others. The portal gives a whole screen; the recording
//! cuts the chosen area out of it (see `record::Crop`).
//!
//! The first time the desktop asks which screen to share. nexshot keeps the
//! portal's restore token, so later recordings start without asking, as long
//! as the desktop allows that.

use std::os::fd::OwnedFd;
use std::sync::mpsc;

use ashpd::desktop::PersistMode;
use ashpd::desktop::screencast::{CursorMode, Screencast, SelectSourcesOptions, SourceType};
use smithay_client_toolkit::reexports::calloop::channel::Sender;

use crate::ipc::Msg;

/// A screen the portal shares.
#[derive(Debug)]
pub struct Stream {
    /// The PipeWire remote the stream lives on; only reachable through it.
    pub fd: OwnedFd,
    pub node: u32,
    /// Where the screen is and how large, in logical units, if the portal says.
    pub position: Option<(i32, i32)>,
    pub size: Option<(i32, i32)>,
    /// For the next session, so the desktop need not ask again.
    pub token: Option<String>,
}

/// An open portal session; dropping it ends the stream.
pub struct Handle {
    _close: mpsc::Sender<()>,
}

/// What went wrong, or that the user closed the dialog.
#[derive(Debug)]
pub enum Failure {
    Cancelled,
    Error(String),
}

/// Asks for a screen stream. The answer arrives as [`Msg::PortalStream`];
/// the session lives until the returned handle is dropped.
pub fn open(pointer: bool, token: Option<String>, tx: Sender<Msg>) -> Handle {
    let (close_tx, close_rx) = mpsc::channel::<()>();
    std::thread::spawn(move || {
        let opened = zbus::block_on(async {
            let proxy = Screencast::new().await?;
            let session = proxy.create_session(Default::default()).await?;
            // The pointer goes into a video; a scroll capture must not see it.
            let modes = proxy.available_cursor_modes().await.unwrap_or(CursorMode::HIDDEN);
            let cursor = if pointer && modes.contains(CursorMode::EMBEDDED) {
                CursorMode::EMBEDDED
            } else {
                CursorMode::HIDDEN
            };
            proxy
                .select_sources(
                    &session,
                    SelectSourcesOptions::default()
                        .set_cursor_mode(cursor)
                        .set_sources(SourceType::MONITOR)
                        .set_multiple(false)
                        .set_restore_token(token.as_deref().filter(|t| !t.is_empty()))
                        .set_persist_mode(PersistMode::ExplicitlyRevoked),
                )
                .await?
                .response()?;
            let response = proxy.start(&session, None, Default::default()).await?.response()?;
            let first = response.streams().first().cloned();
            let token = response.restore_token().map(String::from);
            let fd = proxy.open_pipe_wire_remote(&session, Default::default()).await?;
            Ok::<_, ashpd::Error>((session, first, fd, token))
        });
        let session = match opened {
            Ok((session, Some(s), fd, token)) => {
                let stream = Stream { fd, node: s.pipe_wire_node_id(), position: s.position(), size: s.size(), token };
                log::info!(
                    "portal screencast: node {} at {:?}, size {:?}",
                    stream.node,
                    stream.position,
                    stream.size
                );
                let _ = tx.send(Msg::PortalStream(Ok(stream)));
                session
            }
            Ok((session, None, ..)) => {
                let _ = tx.send(Msg::PortalStream(Err(Failure::Error("the portal shared no screen".into()))));
                session
            }
            Err(ashpd::Error::Response(ashpd::desktop::ResponseError::Cancelled)) => {
                let _ = tx.send(Msg::PortalStream(Err(Failure::Cancelled)));
                return;
            }
            Err(e) => {
                log::error!("portal screencast: {e}");
                let _ = tx.send(Msg::PortalStream(Err(Failure::Error(e.to_string()))));
                return;
            }
        };
        // Until the handle is dropped.
        let _ = close_rx.recv();
        if let Err(e) = zbus::block_on(session.close()) {
            log::warn!("closing the portal session: {e}");
        }
    });
    Handle { _close: close_tx }
}

/// The cut that leaves the area `(x, y, w, h)` of a screen `full` pixels in
/// size; None if the area reaches past it.
pub fn crop(full: (u32, u32), area: (i32, i32, i32, i32)) -> Option<crate::record::Crop> {
    let (x, y, w, h) = area;
    if x < 0 || y < 0 || w <= 0 || h <= 0 || (x + w) as u32 > full.0 || (y + h) as u32 > full.1 {
        return None;
    }
    let (x, y, w, h) = (x as u32, y as u32, w as u32, h as u32);
    Some(crate::record::Crop { full, left: x, top: y, right: full.0 - x - w, bottom: full.1 - y - h })
}

/// Whether the shared screen is the one at `origin` sized `size` (logical);
/// a portal that does not say counts as yes.
pub fn is_screen(stream: &Stream, origin: (i32, i32), size: (i32, i32)) -> bool {
    stream.position.is_none_or(|p| p == origin)
        && stream.size.is_none_or(|s| (s.0 - size.0).abs() <= 1 && (s.1 - size.1).abs() <= 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_crop_leaves_the_area_and_knows_its_screen() {
        let c = crop((2880, 1800), (175, 88, 700, 525)).unwrap();
        assert_eq!((c.left, c.top, c.right, c.bottom), (175, 88, 2005, 1187));
        assert!(crop((2880, 1800), (0, 0, 2880, 1800)).is_some_and(|c| c.right == 0 && c.bottom == 0));
        assert!(crop((2880, 1800), (2800, 0, 100, 100)).is_none());
        assert!(crop((2880, 1800), (-1, 0, 100, 100)).is_none());

        let fd = || std::fs::File::open("/dev/null").unwrap().into();
        let s = Stream { fd: fd(), node: 1, position: Some((1646, 0)), size: Some((1920, 1080)), token: None };
        assert!(is_screen(&s, (1646, 0), (1920, 1080)));
        assert!(!is_screen(&s, (0, 0), (1646, 1029)));
        let s = Stream { fd: fd(), node: 1, position: None, size: Some((1645, 1029)), token: None };
        assert!(is_screen(&s, (0, 0), (1646, 1029)));
    }
}
