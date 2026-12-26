//! The running instance owns a name on the session bus. Starting `nexshot` again
//! (from a hotkey) only asks that instance to capture, which is what keeps the
//! hotkey fast and the clipboard alive.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{Result, anyhow};
use smithay_client_toolkit::reexports::calloop::channel::Sender;
use zbus::Connection;

use crate::capture::{self, OutputGeom, Shot};

pub const BUS_NAME: &str = "io.github.derkezorm.Nexshot";
const PATH: &str = "/io/github/derkezorm/Nexshot";
const IFACE: &str = "io.github.derkezorm.Nexshot1";

pub enum Msg {
    Shots(Vec<Shot>),
    Failed(String),
    /// Text recognition finished: the words, or why it failed. The number
    /// says which request it answers, so a stale answer is dropped.
    Ocr(u64, Result<Vec<crate::ocr::Word>, String>),
    /// The QR codes read in the selection; the number says which request.
    Qr(u64, Vec<String>),
    /// The save dialog closed: the chosen path, None if cancelled.
    SaveAs(Result<Option<std::path::PathBuf>, String>),
    /// Someone asked for the settings window.
    OpenSettings,
    /// The desktop switched between dark and light.
    ThemeChanged,
    /// A folder was chosen in the settings window.
    Folder(crate::settings::FolderKind, Option<std::path::PathBuf>),
    /// The hotkey was pressed while recording.
    StopRecording,
    /// The recording is written: the file, None if discarded, or an error.
    RecordingDone(Result<Option<std::path::PathBuf>, String>),
    /// Scroll capture: the joined image grew or lost its place.
    ScrollProgress { rows: usize, moved: bool, lost: bool, full: bool },
    /// Scroll capture: the PNG for Copy or Save.
    ScrollPng(crate::recording::RecButton, Result<Vec<u8>, String>),
    /// Scroll capture: Save as wrote the file, or was cancelled (None).
    ScrollSavedAs(Result<Option<std::path::PathBuf>, String>),
    /// The frame reader ended, with an error if it failed.
    FramesEnded(Option<String>),
    /// The keys of the nex apps, read from the keyring.
    KeysLoaded(std::collections::HashMap<crate::nexapps::Target, String>),
    /// Address and key of an app were checked (and kept, if they work).
    NexappChecked(crate::nexapps::Target, String, String, Result<(), String>),
    /// Text from the clipboard, for a field of the settings window.
    Pasted(String),
    /// The screen-sharing dialog answered: the stream, or why there is none.
    PortalStream(Result<crate::portal_cast::Stream, crate::portal_cast::Failure>),
    /// The drawers of nextrans, for the list beside the field.
    Drawers(Result<Vec<crate::nexapps::Drawer>, String>),
    /// Sending to a nex app finished.
    Sent(crate::nexapps::Target, Result<crate::nexapps::Sent, String>),
}

/// What a fresh start should do right away.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Start {
    Nothing,
    Capture,
    Settings,
}

impl Start {
    fn method(self) -> Option<&'static str> {
        match self {
            Start::Nothing => None,
            Start::Capture => Some("Capture"),
            Start::Settings => Some("Settings"),
        }
    }
}

/// What the Wayland side and the bus side share.
#[derive(Clone)]
pub struct Shared {
    pub outputs: Arc<Mutex<Vec<OutputGeom>>>,
    /// True while the overlay is up, so a second hotkey press does nothing.
    pub busy: Arc<AtomicBool>,
    /// True while a region is recorded; the hotkey then stops it.
    pub recording: Arc<AtomicBool>,
    /// The windows on screen when the capture began, top one last.
    pub windows: Arc<Mutex<Vec<crate::windows::Win>>>,
    /// The desktop's permission to take the keyboard, from the hotkey that
    /// started nexshot; GNOME gives a new window focus only with one.
    pub activation: Arc<Mutex<Option<String>>>,
}

/// The activation token the desktop gave this process, if any.
pub fn own_activation_token() -> Option<String> {
    std::env::var("XDG_ACTIVATION_TOKEN").ok().filter(|t| !t.is_empty())
}

struct Service {
    conn: Connection,
    shared: Shared,
    tx: Sender<Msg>,
    /// The wait for the window list from KWin.
    awaited: crate::windows::Awaited,
}

impl Service {
    async fn run_capture(&self) {
        if self.shared.recording.load(Ordering::SeqCst) {
            self.tx.send(Msg::StopRecording).ok();
            return;
        }
        if self.shared.busy.swap(true, Ordering::SeqCst) {
            return;
        }
        let outputs = self.shared.outputs.lock().unwrap().clone();
        // The window list comes back as a call of Windows while the screen is read.
        self.shared.windows.lock().unwrap().clear();
        if let Some(wins) = crate::windows::from_compositor() {
            log::info!("window list: {} windows", wins.len());
            *self.shared.windows.lock().unwrap() = wins;
        } else if let Err(e) = crate::windows::ask_kwin(&self.conn, &self.awaited).await {
            log::debug!("no window list: {e:#}");
        }
        let msg = match capture::capture_all(&self.conn, &outputs).await {
            Ok(shots) => Msg::Shots(shots),
            Err(e) => Msg::Failed(format!("{e:#}")),
        };
        if self.tx.send(msg).is_err() {
            self.shared.busy.store(false, Ordering::SeqCst);
        }
    }
}

#[zbus::interface(name = "io.github.derkezorm.Nexshot1")]
impl Service {
    /// Freezes the screen and shows the region selection.
    async fn capture(&self) {
        self.run_capture().await;
    }

    /// Opens the settings window.
    async fn settings(&self) {
        self.tx.send(Msg::OpenSettings).ok();
    }

    /// Hands over the activation token of the process that asks next.
    async fn activate(&self, token: String) {
        *self.shared.activation.lock().unwrap() = Some(token);
    }

    /// The window list from nexshot's KWin script.
    async fn windows(&self, list: String) {
        let wins = crate::windows::parse(&list);
        log::info!("window list: {} windows", wins.len());
        *self.shared.windows.lock().unwrap() = wins;
        self.awaited.done();
        crate::windows::unload(&self.conn).await;
    }
}

/// True if another instance is running; it got the request, if any.
pub fn ask_running_instance(start: Start) -> Result<bool> {
    zbus::block_on(async {
        let conn = Connection::session().await?;
        let reply = conn
            .call_method(
                Some("org.freedesktop.DBus"),
                "/org/freedesktop/DBus",
                Some("org.freedesktop.DBus"),
                "NameHasOwner",
                &(BUS_NAME,),
            )
            .await?;
        let running: bool = reply.body().deserialize()?;
        if !running {
            return Ok(false);
        }
        if let Some(method) = start.method() {
            if let Some(token) = own_activation_token() {
                let _ = conn.call_method(Some(BUS_NAME), PATH, Some(IFACE), "Activate", &(token,)).await;
            }
            conn.call_method(Some(BUS_NAME), PATH, Some(IFACE), method, &()).await?;
        }
        Ok(true)
    })
}

/// Runs the bus side on its own thread. Returns once the name is ours.
pub fn spawn(shared: Shared, tx: Sender<Msg>, start: Start) -> Result<()> {
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<()>>();
    std::thread::Builder::new().name("dbus".into()).spawn(move || {
        zbus::block_on(async move {
            let theme_tx = tx.clone();
            let setup = async {
                let conn = Connection::session().await?;
                let service = Service { conn: conn.clone(), shared, tx, awaited: Default::default() };
                conn.object_server().at(PATH, service).await?;
                conn.request_name(BUS_NAME).await?;
                Ok::<_, anyhow::Error>(conn)
            };
            let conn = match setup.await {
                Ok(conn) => {
                    ready_tx.send(Ok(())).ok();
                    conn
                }
                Err(e) => {
                    ready_tx.send(Err(e)).ok();
                    return;
                }
            };
            let first = async {
                if let Ok(iface) = conn.object_server().interface::<_, Service>(PATH).await {
                    match start {
                        Start::Capture => iface.get().await.run_capture().await,
                        Start::Settings => iface.get().await.settings().await,
                        Start::Nothing => {}
                    }
                }
            };
            // Side by side: a portal that is slow to start holds up no capture.
            futures_util::join!(first, crate::theme::watch(&conn, theme_tx));
            std::future::pending::<()>().await;
        })
    })?;
    ready_rx.recv().map_err(|_| anyhow!("bus thread ended"))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::windows::kwin;

    #[test]
    fn the_list_from_the_script_ends_the_wait_for_it() {
        let (kwin, conn) = kwin::pair();
        let (tx, _rx) = smithay_client_toolkit::reexports::calloop::channel::channel();
        let shared = Shared {
            outputs: Default::default(),
            busy: Default::default(),
            recording: Default::default(),
            windows: Default::default(),
            activation: Default::default(),
        };
        let service = Service { conn, shared, tx, awaited: Default::default() };
        // Far longer than the test takes: a wait that ends sooner was ended.
        let long = std::time::Duration::from_secs(20);
        let wait = zbus::block_on(async {
            let wait = crate::windows::ask(&service.conn, &service.awaited, &kwin.file, long).await.unwrap();
            // What the script calls.
            service.windows("0,0,1646,30;246,155,1152,748".into()).await;
            wait
        });
        assert!(!wait.join().unwrap(), "the wait is over and found nothing missing");
        assert_eq!(service.shared.windows.lock().unwrap().len(), 2);
        let script = "nexshot-windows";
        assert_eq!(
            kwin.calls(),
            [format!("unloadScript {script}"), format!("loadScript {script}"), "start".into(), format!("unloadScript {script}")]
        );
    }
}
