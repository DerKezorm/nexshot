//! The frozen-screen overlay: one layer surface per output, region selection,
//! annotation tools, the action bar, and the clipboard.
//!
//! Every output's buffer has the output's real pixel size (the captured image) and
//! a viewport maps it onto the output's logical size. So the picture stays sharp
//! at any scale, fractional or mixed, and all geometry here is in buffer pixels;
//! only pointer positions arrive in logical units and get multiplied by the
//! output's own factor.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ab_glyph::FontVec;
use anyhow::{Context, Result, anyhow};
use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState, FrameCallbackData, Region},
    data_device_manager::{
        DataDeviceManagerState, WritePipe,
        data_device::{DataDevice, DataDeviceHandler},
        data_offer::{DataOfferHandler, DragOffer},
        data_source::{CopyPasteSource, DataSourceHandler},
    },
    delegate_registry,
    dispatch2::Dispatch2,
    output::{OutputHandler, OutputState},
    reexports::calloop::{
        EventLoop, LoopHandle, RegistrationToken, channel,
        timer::{TimeoutAction, Timer},
    },
    reexports::calloop_wayland_source::WaylandSource,
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{
        Capability, SeatHandler, SeatState,
        keyboard::{KeyEvent, KeyboardHandler, Keysym, Modifiers, RawModifiers},
        pointer::{PointerEvent, PointerEventKind, PointerHandler, cursor_shape::CursorShapeManager},
    },
    shell::{
        WaylandSurface,
        xdg::{
            XdgShell,
            window::{Window, WindowConfigure, WindowDecorations, WindowHandler},
        },
        wlr_layer::{
            Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface, LayerSurfaceConfigure,
        },
    },
    shm::{Shm, ShmHandler, slot::SlotPool},
};
use wayland_client::{
    Connection, Proxy, QueueHandle,
    globals::registry_queue_init,
    protocol::{
        wl_data_device::WlDataDevice, wl_data_device_manager::DndAction, wl_data_source::WlDataSource,
        wl_keyboard::WlKeyboard, wl_output::WlOutput, wl_pointer::WlPointer, wl_seat::WlSeat, wl_shm,
        wl_surface::WlSurface,
    },
};
use wayland_protocols::wp::cursor_shape::v1::client::wp_cursor_shape_device_v1::{Shape as Cursor, WpCursorShapeDeviceV1};
use wayland_protocols::wp::fractional_scale::v1::client::{
    wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1,
    wp_fractional_scale_v1::{self, WpFractionalScaleV1},
};
use wayland_protocols::wp::viewporter::client::{wp_viewport::WpViewport, wp_viewporter::WpViewporter};
use wayland_protocols::xdg::activation::v1::client::xdg_activation_v1::XdgActivationV1;
use wayland_protocols_plasma::screencast::v1::client::{
    zkde_screencast_stream_unstable_v1::{self, ZkdeScreencastStreamUnstableV1},
    zkde_screencast_unstable_v1::ZkdeScreencastUnstableV1,
};

use crate::annotate::{self, COLORS, SIZES, Shape, Tool};
use crate::capture::{self, OutputGeom, Shot};
use crate::config::Config;
use crate::i18n::{Text, tr};
use crate::ipc::{self, Msg, Shared};
use crate::ocr::{self, Word};
use crate::record;
use crate::recording::{self, Mode, RecButton, Status};
use crate::stitch::{Step, Stitcher};
use crate::render::{self, Canvas, Icon, RectI, Rgba};
use crate::theme::{is_light, theme};
use crate::drawers::{self, Picker, Place};
use crate::nexapps::Target;
use crate::settings::{self, FolderKind, SettingsWindow};
use crate::shell::{Role, Shell};

const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;

const TEXT_MIMES: [&str; 5] = ["text/plain;charset=utf-8", "text/plain", "UTF8_STRING", "STRING", "TEXT"];

/// Everything that can sit in the bar under the selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Item {
    Tool(Tool),
    Color(usize),
    Size,
    Undo,
    Redo,
    Ocr,
    Video,
    Scroll,
    Copy,
    Save,
    SaveAs,
    Settings,
    Close,
    /// Before a selection: the whole screen under the pointer.
    FullScreen,
    /// Before a selection: take the picture again after a few seconds.
    Delay,
    /// Keep the image on screen above everything.
    Pin,
    /// Filled boxes and ellipses, text on a box: on or off.
    Fill,
    /// Only when the selection holds a QR code: open its link or copy it.
    Qr,
    /// Text mode: back to drawing, mark everything, copy the text.
    Back,
    SelectAll,
    CopyText,
    /// Send to a nex app: pick the app, type a title, send.
    Send,
    App(Target),
    /// A button of its own for each connected app.
    SendTo(Target),
    Field,
    /// A row of the list of nextrans drawers at the field.
    Drawer(usize),
    SendNow,
}

/// A capture on its way to a nex app.
struct Sending {
    stage: Stage,
    /// What was typed: the title, or what to look for among the drawers.
    text: String,
    /// The apps to pick from.
    apps: Vec<Target>,
    /// The drawers to choose from, for nextrans.
    picker: Option<Picker>,
}

impl Sending {
    /// The text changed; the list of drawers follows.
    fn typed(&mut self) {
        if let Some(p) = &mut self.picker {
            p.typed(&self.text);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    Pick,
    Field(Target),
    Busy(Target),
}

/// What the bar shows.
enum BarMode<'a> {
    /// Before anything is selected: settings and close.
    Start,
    Normal { apps: Vec<Target>, qr: bool },
    Text,
    Pick(&'a [Target]),
    Field,
}

impl Item {
    fn icon(self) -> Option<Icon> {
        Some(match self {
            Item::Tool(Tool::Select) => Icon::Select,
            Item::Tool(Tool::Arrow) => Icon::Arrow,
            Item::Tool(Tool::Rect) => Icon::Rect,
            Item::Tool(Tool::Line) => Icon::Line,
            Item::Tool(Tool::Ellipse) => Icon::Ellipse,
            Item::Tool(Tool::Blur) => Icon::Blur,
            Item::Tool(Tool::Spotlight) => Icon::Spotlight,
            Item::Tool(Tool::Magnify) => Icon::Magnify,
            Item::Tool(Tool::Pen) => Icon::Pen,
            Item::Tool(Tool::Marker) => Icon::Marker,
            Item::Tool(Tool::Text) => Icon::Text,
            Item::Tool(Tool::Number) => Icon::Number,
            Item::Tool(Tool::Pixelate) => Icon::Pixelate,
            Item::Undo => Icon::Undo,
            Item::Redo => Icon::Redo,
            Item::Ocr => Icon::Ocr,
            Item::Video => Icon::Video,
            Item::Scroll => Icon::Scroll,
            Item::Copy => Icon::Copy,
            Item::Save => Icon::Save,
            Item::Close => Icon::Close,
            Item::SaveAs => Icon::SaveAs,
            Item::Settings => Icon::Settings,
            Item::FullScreen => Icon::Screen,
            Item::Delay => Icon::Timer,
            Item::Pin => Icon::Pin,
            Item::Fill => Icon::Fill,
            Item::Qr => Icon::Qr,
            Item::Back => Icon::Back,
            Item::SelectAll => Icon::SelectAll,
            Item::CopyText => Icon::Copy,
            Item::Send | Item::SendNow => Icon::Send,
            Item::Color(_) | Item::Size | Item::App(_) | Item::SendTo(_) | Item::Field | Item::Drawer(_) => return None,
        })
    }

    fn label(self) -> Option<Text> {
        match self {
            Item::Copy => Some(Text::Copy),
            Item::Save => Some(Text::Save),
            Item::SaveAs => Some(Text::SaveAs),
            Item::Ocr => Some(Text::TextMode),
            Item::Qr => Some(Text::QrLabel),
            Item::Video => Some(Text::Video),
            Item::Scroll => Some(Text::Scroll),
            Item::CopyText => Some(Text::CopySelection),
            Item::Send | Item::SendNow => Some(Text::Send),
            Item::FullScreen => Some(Text::FullScreen),
            _ => None,
        }
    }

    fn tooltip(self) -> Option<Text> {
        Some(match self {
            Item::Tool(Tool::Select) => Text::Select,
            Item::Tool(Tool::Arrow) => Text::Arrow,
            Item::Tool(Tool::Rect) => Text::Rect,
            Item::Tool(Tool::Line) => Text::Line,
            Item::Tool(Tool::Ellipse) => Text::Ellipse,
            Item::Tool(Tool::Blur) => Text::Blur,
            Item::Tool(Tool::Spotlight) => Text::Spotlight,
            Item::Tool(Tool::Magnify) => Text::Magnify,
            Item::Tool(Tool::Pen) => Text::Pen,
            Item::Tool(Tool::Marker) => Text::Marker,
            Item::Tool(Tool::Text) => Text::TextTool,
            Item::Tool(Tool::Number) => Text::Number,
            Item::Tool(Tool::Pixelate) => Text::Pixelate,
            Item::Size => Text::Size,
            Item::Undo => Text::Undo,
            Item::Redo => Text::Redo,
            Item::Ocr => Text::Ocr,
            Item::Video => Text::VideoTip,
            Item::Scroll => Text::ScrollTip,
            Item::Close => Text::Close,
            Item::Settings => Text::Settings,
            Item::Back => Text::Back,
            Item::SelectAll => Text::SelectAll,
            Item::Send => Text::SendTip,
            Item::Pin => Text::PinTip,
            Item::Fill => Text::FillTip,
            Item::Color(_) | Item::Copy | Item::Save | Item::SaveAs | Item::CopyText | Item::FullScreen | Item::Delay | Item::Qr => {
                return None;
            }
            Item::App(_) | Item::SendTo(_) | Item::Field | Item::Drawer(_) | Item::SendNow => return None,
        })
    }
}

/// `None` in a row is a small gap between groups.
fn bar_rows(mode: BarMode) -> Vec<Vec<Option<Item>>> {
    match mode {
        BarMode::Start => {
            vec![vec![Some(Item::FullScreen), Some(Item::Delay), None, Some(Item::Settings), Some(Item::Close)]]
        }
        BarMode::Text => {
            vec![vec![Some(Item::Back), None, Some(Item::SelectAll), Some(Item::CopyText), None, Some(Item::Close)]]
        }
        BarMode::Pick(apps) => {
            let mut row = vec![Some(Item::Back), None];
            row.extend(apps.iter().map(|t| Some(Item::App(*t))));
            row.extend([None, Some(Item::Close)]);
            vec![row]
        }
        BarMode::Field => {
            vec![vec![Some(Item::Back), None, Some(Item::Field), Some(Item::SendNow), None, Some(Item::Close)]]
        }
        BarMode::Normal { apps, qr } => {
            let mut rows = normal_rows(apps);
            if qr {
                rows[1].splice(0..0, [Some(Item::Qr), None]);
            }
            rows
        }
    }
}

/// The bar while drawing: tools in the first row, actions in the second.
fn normal_rows(send: Vec<Target>) -> Vec<Vec<Option<Item>>> {
    let mut tools: Vec<Option<Item>> = Tool::ALL.iter().map(|t| Some(Item::Tool(*t))).collect();
    tools.push(None);
    tools.extend((0..COLORS.len()).map(|i| Some(Item::Color(i))));
    tools.extend([Some(Item::Size), Some(Item::Fill), None, Some(Item::Undo), Some(Item::Redo)]);
    let actions = vec![
        Some(Item::Ocr),
        Some(Item::Video),
        Some(Item::Scroll),
        None,
        Some(Item::Copy),
        Some(Item::Save),
        Some(Item::SaveAs),
        Some(Item::Pin),
        None,
        Some(Item::Settings),
        Some(Item::Close),
    ];
    let mut actions = actions;
    if !send.is_empty() {
        // After "Save as": one button per connected app.
        let buttons = std::iter::once(None).chain(send.into_iter().map(|t| Some(Item::SendTo(t))));
        actions.splice(8..8, buttons);
    }
    vec![tools, actions]
}

struct BarLayout {
    panel: RectI,
    items: Vec<(Item, RectI)>,
    /// The drawers at the field while sending to nextrans.
    list: Option<drawers::List>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Drag {
    None,
    /// `fresh` if nothing was selected before: a click then picks a window.
    New { start: (i32, i32), fresh: bool },
    Move { grab: (i32, i32), orig: RectI },
    Resize { left: bool, right: bool, top: bool, bottom: bool, orig: RectI },
    Draw,
    /// Moving the chosen shape as a whole; its old form is in `drag_orig`.
    ShapeMove { grab: (i32, i32) },
    /// Dragging one point of the chosen shape.
    ShapeHandle { handle: annotate::Handle },
    /// Marking recognized words; `on_word` if the press hit one.
    Words { on_word: bool, moved: bool },
}

/// The words found in the selection and the marked range.
struct TextSel {
    /// In buffer pixels of the selection's output.
    words: Vec<Word>,
    anchor: Option<usize>,
    end: Option<usize>,
}

impl TextSel {
    fn range(&self) -> Option<(usize, usize)> {
        let (a, b) = (self.anchor?, self.end?);
        Some((a.min(b), a.max(b)))
    }

    /// The word under `p`, or the nearest one: on the same line if `p` is level
    /// with one, else anywhere. The bool says whether `p` is on the word.
    fn word_near(&self, p: (i32, i32), slack: f32) -> Option<(usize, bool)> {
        let (px, py) = (p.0 as f32, p.1 as f32);
        if let Some(i) = self.words.iter().position(|w| {
            px >= w.x - slack && px <= w.x + w.w + slack && py >= w.y - slack && py <= w.y + w.h + slack
        }) {
            return Some((i, true));
        }
        let dist = |w: &Word| {
            let dx = (w.x - px).max(px - (w.x + w.w)).max(0.0);
            let dy = (w.y - py).max(py - (w.y + w.h)).max(0.0);
            (dx, dy)
        };
        let level = self
            .words
            .iter()
            .enumerate()
            .filter(|(_, w)| dist(w).1 <= slack)
            .min_by(|a, b| dist(a.1).0.total_cmp(&dist(b.1).0));
        if let Some((i, _)) = level {
            return Some((i, false));
        }
        self.words
            .iter()
            .enumerate()
            .min_by(|a, b| {
                let (da, db) = (dist(a.1), dist(b.1));
                (da.0 * da.0 + da.1 * da.1).total_cmp(&(db.0 * db.0 + db.1 * db.1))
            })
            .map(|(i, _)| (i, false))
    }

    fn text(&self) -> String {
        match self.range() {
            Some((a, b)) => ocr::join(&self.words[a..=b]),
            None => ocr::join(&self.words),
        }
    }
}

struct OutputSurface {
    output: WlOutput,
    layer: Shell,
    viewport: WpViewport,
    shot: Shot,
    dim: Vec<u8>,
    /// Logical size, from the compositor's configure.
    logical: (i32, i32),
    configured: bool,
    frame_pending: bool,
    dirty: bool,
}

impl OutputSurface {
    /// Buffer pixels per logical unit.
    fn scale(&self) -> f64 {
        self.shot.width as f64 / self.logical.0.max(1) as f64
    }
    fn scale_xy(&self) -> (f64, f64) {
        (self.scale(), self.shot.height as f64 / self.logical.1.max(1) as f64)
    }
    /// A length given in logical units, in buffer pixels.
    fn px(&self, logical: f32) -> f32 {
        logical * self.scale() as f32
    }
}

/// The frame and panel on screen while recording.
struct Indicator {
    output: WlOutput,
    /// A layer surface over the whole output, or (GNOME) a window holding
    /// just the panel.
    layer: Shell,
    viewport: WpViewport,
    pool: Option<SlotPool>,
    /// Buffer size: the output in pixels.
    size: (i32, i32),
    logical: (i32, i32),
    /// The recorded region, in buffer pixels.
    region: RectI,
    configured: bool,
    frame_pending: bool,
    dirty: bool,
    drawn_once: bool,
    hover: Option<RecButton>,
    mode: Mode,
    /// Where the panel and its list take clicks; both change while sending.
    input_rects: Option<(RectI, Option<RectI>)>,
}

impl Indicator {
    fn scale(&self) -> f32 {
        self.size.0 as f32 / self.logical.0.max(1) as f32
    }

    fn destroy(self) {
        self.viewport.destroy();
        drop(self.layer);
    }
}

/// A recording or scroll capture from the moment it is asked for until its
/// result is written.
/// Where a recording's stream comes from.
enum RecStream {
    Kwin(ZkdeScreencastStreamUnstableV1),
    /// The screen-sharing portal; the area is cut out of a whole screen.
    Portal {
        _handle: crate::portal_cast::Handle,
        /// The screen: its logical origin and size, and its pixels.
        origin: (i32, i32),
        logical: (i32, i32),
        pixels: (u32, u32),
        /// The area in the screen's pixels.
        region: RectI,
    },
}

impl RecStream {
    fn close(&self) {
        // A portal session ends when its handle is dropped with the recording.
        if let RecStream::Kwin(s) = self {
            s.close();
        }
    }
}

struct Rec {
    mode: Mode,
    stream: RecStream,
    job: Option<record::Job>,
    /// When the first frame came; the clock starts there.
    started: Option<Instant>,
    indicator: Option<Indicator>,
    video: (u32, u32),
    path: PathBuf,
    timer: Option<RegistrationToken>,
    stopping: bool,
    /// Scroll capture: the joined image, filled on the frame reader's thread.
    stitch: Arc<Mutex<Option<Stitcher>>>,
    scroll: (usize, bool, bool),
    full_noted: bool,
    /// A result is being written; the buttons wait.
    busy: bool,
    /// The PNG waiting for keyboard focus, which the clipboard needs.
    copy_png: Option<Vec<u8>>,
    /// The connected apps that take this kind of result.
    apps: Vec<Target>,
    /// Sending to one of them: the panel shows a title field.
    send: Option<RecSend>,
    /// A video waits for Record, with the sound switches beside it.
    ready: bool,
    /// The stream's source, once KWin or the portal has made it.
    node: Option<record::Source>,
    sound: record::Sound,
}

struct RecSend {
    target: Target,
    text: String,
    stage: RecStage,
    /// The written video, once it is.
    file: Option<PathBuf>,
    /// The drawers to choose from, for nextrans, and the one Enter took.
    picker: Option<Picker>,
    place: Option<Place>,
}

impl RecSend {
    fn view(&self) -> recording::SendView<'_> {
        recording::SendView {
            target: self.target,
            text: &self.text,
            busy: self.stage != RecStage::Typing,
            picker: self.picker.as_ref(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RecStage {
    Typing,
    /// Enter was pressed before the video was written.
    Waiting,
    Busy,
}

/// The seconds left before a timed capture: a small round badge at the top
/// of the screen. It takes no input and goes just before the picture.
struct Countdown {
    layer: Shell,
    viewport: WpViewport,
    pool: SlotPool,
    /// Buffer pixels per logical unit, from the overlay it replaced.
    scale: f64,
    left: u32,
    configured: bool,
    timer: Option<RegistrationToken>,
}

/// An image kept on screen above all windows, where it was taken. It moves
/// with the mouse, the wheel zooms it, Esc or a right click closes it.
struct Pin {
    layer: Shell,
    viewport: WpViewport,
    pool: SlotPool,
    /// The image in buffer pixels, BGRA like the overlay.
    image: Vec<u8>,
    w: i32,
    h: i32,
    /// Logical size at 100 %; the buffer is this times the scale, so the
    /// image's pixels map 1:1 onto the screen.
    logical: (i32, i32),
    scale: f64,
    /// Top left corner on its output, in logical units.
    pos: (i32, i32),
    zoom: f64,
    /// Where the pointer grabbed it, in surface coordinates.
    grab: Option<(f64, f64)>,
    wheel: f64,
    configured: bool,
}

impl Pin {
    fn size(&self) -> (i32, i32) {
        ((self.logical.0 as f64 * self.zoom).round() as i32, (self.logical.1 as f64 * self.zoom).round() as i32)
    }

    fn place(&self) {
        let (w, h) = self.size();
        self.layer.set_margin(self.pos.1, 0, 0, self.pos.0);
        self.layer.set_size(w as u32, h as u32);
        self.viewport.set_destination(w, h);
        self.layer.commit();
    }
}

/// The countdown badge's size in logical units.
const COUNTDOWN: u32 = 64;

/// Events of a KWin screencast stream.
pub struct StreamData;

impl Dispatch2<ZkdeScreencastStreamUnstableV1, App> for StreamData {
    fn event(
        &self,
        app: &mut App,
        stream: &ZkdeScreencastStreamUnstableV1,
        event: zkde_screencast_stream_unstable_v1::Event,
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
        app.on_stream(stream, event);
    }
}

struct Clip {
    source: CopyPasteSource,
    mimes: Vec<String>,
    data: Arc<Vec<u8>>,
}

/// Wayland objects that send no events we need.
pub struct NoEvents;

impl<I: Proxy> Dispatch2<I, App> for NoEvents {
    fn event(&self, _: &mut App, _: &I, _: I::Event, _: &Connection, _: &QueueHandle<App>) {}
}

/// Receives the settings window's preferred fractional scale.
pub struct ScaleData;

impl Dispatch2<WpFractionalScaleV1, App> for ScaleData {
    fn event(
        &self,
        app: &mut App,
        _: &WpFractionalScaleV1,
        event: wp_fractional_scale_v1::Event,
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event {
            if app.settings.as_mut().is_some_and(|w| w.set_fractional(scale)) {
                app.redraw_settings();
            }
        }
    }
}

pub struct App {
    queue_handle: QueueHandle<App>,
    registry_state: RegistryState,
    seat_state: SeatState,
    output_state: OutputState,
    compositor: CompositorState,
    /// None where the desktop has no layer shell (GNOME): windows then.
    layer_shell: Option<LayerShell>,
    shm: Shm,
    viewporter: WpViewporter,
    data_device_manager: DataDeviceManagerState,
    cursor_shapes: Option<CursorShapeManager>,
    xdg: Option<XdgShell>,
    fractional_mgr: Option<WpFractionalScaleManagerV1>,
    /// Lets a new window take the keyboard on desktops that ask (GNOME).
    activation: Option<XdgActivationV1>,
    /// KWin's screencast protocol, for recording a region.
    screencast: Option<ZkdeScreencastUnstableV1>,
    tx: Option<channel::Sender<Msg>>,
    loop_handle: Option<LoopHandle<'static, App>>,

    pool: Option<SlotPool>,
    data_device: Option<DataDevice>,
    keyboard: Option<WlKeyboard>,
    pointer: Option<WlPointer>,
    shape_device: Option<WpCursorShapeDeviceV1>,
    enter_serial: u32,
    cursor: Option<Cursor>,
    modifiers: Modifiers,
    last_serial: u32,

    font: Option<FontVec>,
    config: Config,
    shared: Shared,

    surfaces: Vec<OutputSurface>,
    /// Output index and rectangle in that output's buffer pixels.
    selection: Option<(usize, RectI)>,
    drag: Drag,
    hover: Option<Item>,
    pointer_at: Option<(usize, (i32, i32))>,
    /// Before a selection: what a click would pick, lit up.
    pick: Option<(usize, RectI)>,
    /// Set by input handlers; the pointer frame redraws once at its end.
    changed: bool,

    tool: Tool,
    color: usize,
    size: usize,
    /// New boxes, ellipses and texts come filled.
    fill: bool,
    shapes: Vec<Shape>,
    /// The shapes before each change, for Undo; the newest last.
    history: Vec<Vec<Shape>>,
    redo: Vec<Vec<Shape>>,
    editing: Option<usize>,
    /// The shape picked with the select tool: it can be moved, recoloured,
    /// resized or deleted.
    chosen: Option<usize>,
    /// The chosen shape as it was when a drag began.
    drag_orig: Option<Shape>,
    wheel: f64,
    ocr_running: bool,
    /// Counts text recognition requests, so a late answer is recognised.
    ocr_job: u64,
    /// QR codes in the selection, and which selection was searched.
    qr: Vec<String>,
    qr_for: Option<(usize, RectI)>,
    qr_job: u64,
    /// Words found for a selection, kept while the selection stays the same.
    ocr_cache: Option<(RectI, Vec<Word>)>,
    /// Text mode: words shown and marked instead of drawing.
    text: Option<TextSel>,
    /// The overlay is unmapped while a dialog or the settings window is open.
    hidden: bool,
    /// The image waiting for the save dialog.
    pending_png: Option<Vec<u8>>,
    settings: Option<SettingsWindow>,
    kb_focus: Option<WlSurface>,
    rec: Option<Rec>,
    /// The timer button's countdown, while it runs.
    countdown: Option<Countdown>,
    /// Images pinned above everything.
    pins: Vec<Pin>,

    /// What we offer on the clipboard; it lives as long as nexshot runs or until
    /// something else is copied.
    clip: Option<Clip>,
    /// The keys of the connected nex apps.
    keys: HashMap<Target, String>,
    /// A capture on its way to a nex app.
    send: Option<Sending>,
    /// The icons of the nex apps, for their buttons.
    nex_icons: HashMap<Option<Target>, tiny_skia::Pixmap>,
}

struct Globals {
    app: App,
}

fn new_app(conn: &Connection, config: Config) -> Result<(Globals, wayland_client::EventQueue<App>)> {
    let (globals, queue) = registry_queue_init::<App>(conn)?;
    let qh = queue.handle();
    let layer_shell = LayerShell::bind(&globals, &qh).ok();
    if layer_shell.is_none() {
        log::info!("no wlr-layer-shell here: the overlay is a full-screen window");
    }
    let viewporter: WpViewporter = globals.bind(&qh, 1..=1, NoEvents).context("wp_viewporter missing")?;
    let app = App {
        queue_handle: qh.clone(),
        registry_state: RegistryState::new(&globals),
        seat_state: SeatState::new(&globals, &qh),
        output_state: OutputState::new(&globals, &qh),
        compositor: CompositorState::bind(&globals, &qh).context("wl_compositor missing")?,
        layer_shell,
        shm: Shm::bind(&globals, &qh).context("wl_shm missing")?,
        viewporter,
        data_device_manager: DataDeviceManagerState::bind(&globals, &qh).context("wl_data_device_manager missing")?,
        cursor_shapes: CursorShapeManager::bind(&globals, &qh).ok(),
        xdg: XdgShell::bind(&globals, &qh).ok(),
        fractional_mgr: globals.bind(&qh, 1..=1, NoEvents).ok(),
        activation: globals.bind(&qh, 1..=1, NoEvents).ok(),
        // Regions need version 3.
        screencast: globals.bind(&qh, 3..=4, NoEvents).ok(),
        tx: None,
        loop_handle: None,
        pool: None,
        data_device: None,
        keyboard: None,
        pointer: None,
        shape_device: None,
        enter_serial: 0,
        cursor: None,
        modifiers: Modifiers::default(),
        last_serial: 0,
        font: None,
        config,
        shared: Shared {
            outputs: Default::default(),
            busy: Default::default(),
            recording: Default::default(),
            windows: Default::default(),
            activation: Arc::new(Mutex::new(ipc::own_activation_token())),
        },
        surfaces: Vec::new(),
        selection: None,
        drag: Drag::None,
        hover: None,
        pointer_at: None,
        pick: None,
        changed: false,
        tool: Tool::Select,
        color: 0,
        size: 1,
        fill: false,
        shapes: Vec::new(),
        history: Vec::new(),
        redo: Vec::new(),
        editing: None,
        chosen: None,
        drag_orig: None,
        wheel: 0.0,
        ocr_running: false,
        ocr_job: 0,
        qr: Vec::new(),
        qr_for: None,
        qr_job: 0,
        ocr_cache: None,
        text: None,
        hidden: false,
        pending_png: None,
        settings: None,
        kb_focus: None,
        rec: None,
        countdown: None,
        pins: Vec::new(),
        clip: None,
        keys: HashMap::new(),
        send: None,
        nex_icons: settings::nex_icons(),
    };
    Ok((Globals { app }, queue))
}

pub fn run(config: Config, start: ipc::Start) -> Result<()> {
    let conn = Connection::connect_to_env().context("no Wayland session found")?;
    let (Globals { mut app }, mut queue) = new_app(&conn, config)?;
    app.font = render::load_font();
    if app.font.is_none() {
        log::warn!("no font found, labels stay empty");
    }

    // Learn outputs and seats before the first capture can ask for them.
    queue.roundtrip(&mut app)?;
    queue.roundtrip(&mut app)?;
    app.publish_outputs();

    let mut event_loop: EventLoop<'static, App> = EventLoop::try_new()?;
    app.loop_handle = Some(event_loop.handle());
    WaylandSource::new(conn, queue).insert(event_loop.handle()).map_err(|e| anyhow!("{e}"))?;
    let (tx, rx) = channel::channel::<Msg>();
    app.tx = Some(tx.clone());
    app.load_keys();
    event_loop
        .handle()
        .insert_source(rx, |event, _, app| {
            if let channel::Event::Msg(msg) = event {
                app.on_msg(msg);
            }
        })
        .map_err(|e| anyhow!("{e}"))?;
    ipc::spawn(app.shared.clone(), tx, start)?;
    if !app.config.hotkey_checked {
        app.config.hotkey_checked = true;
        app.save_config();
        std::thread::spawn(crate::hotkey::first_start);
    }
    // Trying the video encoders takes a moment; do it before anyone waits.
    std::thread::spawn(|| {
        let _ = record::plan();
    });
    log::info!("ready");
    event_loop.run(None, &mut app, |_| {})?;
    Ok(())
}

/// For development: captures every output into `dir` without showing anything.
pub fn dump(dir: &std::path::Path) -> Result<()> {
    let conn = Connection::connect_to_env().context("no Wayland session found")?;
    let (Globals { mut app }, mut queue) = new_app(&conn, Config::default())?;
    queue.roundtrip(&mut app)?;
    queue.roundtrip(&mut app)?;
    app.publish_outputs();
    let outputs = app.shared.outputs.lock().unwrap().clone();
    println!("outputs: {outputs:?}");
    let shots = zbus::block_on(async {
        let bus = zbus::Connection::session().await?;
        let t = std::time::Instant::now();
        let shots = capture::capture_all(&bus, &outputs).await?;
        println!("captured in {:?}", t.elapsed());
        Ok::<_, anyhow::Error>(shots)
    })?;
    std::fs::create_dir_all(dir)?;
    for shot in shots {
        let path = dir.join(format!("{}.png", shot.output));
        std::fs::write(&path, capture::encode_png(&shot.data, shot.width, shot.height)?)?;
        println!("{}: {}x{} -> {}", shot.output, shot.width, shot.height, path.display());
    }
    Ok(())
}

/// The eight grips of the selection, with the edges each one moves: corners
/// clockwise from the top left, each followed by the middle of the next edge.
fn grips(sel: RectI) -> [((i32, i32), (bool, bool, bool, bool)); 8] {
    let (x0, y0, x1, y1) = (sel.x, sel.y, sel.x + sel.w, sel.y + sel.h);
    let (mx, my) = ((x0 + x1) / 2, (y0 + y1) / 2);
    [
        ((x0, y0), (true, false, true, false)),
        ((mx, y0), (false, false, true, false)),
        ((x1, y0), (false, true, true, false)),
        ((x1, my), (false, true, false, false)),
        ((x1, y1), (false, true, false, true)),
        ((mx, y1), (false, false, false, true)),
        ((x0, y1), (true, false, false, true)),
        ((x0, my), (true, false, false, false)),
    ]
}

/// The edges the grip under `p` moves; any tool may take a grip.
fn grip_at(sel: RectI, p: (i32, i32), reach: i32) -> Option<(bool, bool, bool, bool)> {
    grips(sel).into_iter().find(|((x, y), _)| (x - p.0).abs() <= reach && (y - p.1).abs() <= reach).map(|(_, e)| e)
}

fn edges_near(sel: RectI, p: (i32, i32), grab: i32) -> (bool, bool, bool, bool) {
    let near = |a: i32, b: i32| (a - b).abs() <= grab;
    let in_x = p.0 >= sel.x - grab && p.0 <= sel.x + sel.w + grab;
    let in_y = p.1 >= sel.y - grab && p.1 <= sel.y + sel.h + grab;
    (in_y && near(p.0, sel.x), in_y && near(p.0, sel.x + sel.w), in_x && near(p.1, sel.y), in_x && near(p.1, sel.y + sel.h))
}

impl App {
    fn publish_outputs(&self) {
        let outputs: Vec<OutputGeom> = self
            .output_state
            .outputs()
            .filter_map(|o| {
                let info = self.output_state.info(&o)?;
                let (x, y) = info.logical_position.unwrap_or(info.location);
                let (width, height) = info.logical_size?;
                Some(OutputGeom { name: info.name.clone()?, x, y, width, height })
            })
            .collect();
        *self.shared.outputs.lock().unwrap() = outputs;
    }

    fn on_msg(&mut self, msg: Msg) {
        match msg {
            Msg::Shots(shots) => {
                log::debug!("captured {} outputs", shots.len());
                if let Err(e) = self.show(shots) {
                    log::error!("cannot show the overlay: {e:#}");
                    self.close();
                }
            }
            Msg::Failed(e) => {
                log::error!("capture failed: {e}");
                crate::notify(tr(Text::CaptureFailed), &e);
                self.shared.busy.store(false, Ordering::SeqCst);
            }
            Msg::Ocr(job, result) => self.ocr_done(job, result),
            Msg::Qr(job, found) => {
                if job == self.qr_job && !self.surfaces.is_empty() && found != self.qr {
                    if !found.is_empty() {
                        log::info!("{} QR code(s) in the selection", found.len());
                    }
                    self.qr = found;
                    self.changed = true;
                    self.after_input(None);
                }
            }
            Msg::SaveAs(result) => self.save_as_done(result),
            Msg::OpenSettings => self.open_settings(),
            Msg::ThemeChanged => self.theme_changed(),
            Msg::StopRecording => self.stop_recording(false),
            Msg::RecordingDone(result) => self.recording_done(result),
            Msg::ScrollProgress { rows, moved, lost, full } => {
                log::debug!("scroll: {rows} rows, moved {moved}, lost {lost}");
                let Some(rec) = &mut self.rec else { return };
                rec.scroll = (rows, moved, lost);
                if full && !rec.full_noted {
                    rec.full_noted = true;
                    crate::notify("nexshot", tr(Text::ScrollFull));
                }
                self.draw_indicator();
            }
            Msg::ScrollPng(action, png) => self.scroll_png(action, png),
            Msg::ScrollSavedAs(result) => self.scroll_saved_as(result),
            Msg::PortalStream(result) => self.on_portal(result),
            Msg::FramesEnded(error) => {
                if let (Some(e), Some(rec)) = (error, &self.rec) {
                    if rec.mode == Mode::Scroll && !rec.stopping {
                        log::error!("frame reader: {e}");
                        crate::notify(tr(Text::RecFailed), &e);
                        self.end_recording();
                    }
                }
            }
            Msg::KeysLoaded(keys) => {
                self.keys = keys;
                if let Some(w) = &mut self.settings {
                    w.set_keys(self.keys.keys().copied().collect());
                }
                self.redraw_settings();
                // The field may have opened before its key was there.
                if self.send.as_ref().is_some_and(|s| s.picker.is_some()) {
                    self.fetch_drawers();
                }
            }
            Msg::NexappChecked(target, url, key, result) => {
                if result.is_ok() {
                    self.config.nexapps.set_url(target, url);
                    self.keys.insert(target, key);
                    self.save_config();
                }
                if let Some(w) = &mut self.settings {
                    w.checked(target, result);
                }
                self.redraw_settings();
            }
            Msg::Pasted(text) => {
                if let Some(w) = &mut self.settings {
                    let action = w.paste(&text);
                    self.settings_action(action);
                }
            }
            Msg::Drawers(result) => self.drawers_loaded(result),
            Msg::Sent(target, result) => {
                let from_panel = self
                    .rec
                    .as_ref()
                    .and_then(|r| r.send.as_ref())
                    .is_some_and(|s| s.target == target && s.stage == RecStage::Busy);
                if from_panel { self.rec_sent(target, result) } else { self.sent(target, result) }
            }
            Msg::Folder(kind, path) => {
                if let Some(path) = path {
                    match kind {
                        FolderKind::Screenshots => self.config.screenshot_dir = path,
                        FolderKind::Videos => self.config.video_dir = path,
                    }
                    self.save_config();
                }
                self.redraw_settings();
            }
        }
    }

    /// A surface for `role` on `output`, not yet committed: a layer surface
    /// where the desktop has a layer shell, else a window. None if neither
    /// can be made (the countdown needs a layer shell).
    fn new_shell(&self, surface: WlSurface, role: Role, output: &WlOutput) -> Option<Shell> {
        let qh = &self.queue_handle;
        if let Some(ls) = &self.layer_shell {
            return Some(Shell::Layer(ls.create_layer_surface(qh, surface, Layer::Overlay, Some(role.namespace()), Some(output))));
        }
        if role == Role::Countdown {
            return None;
        }
        let window = self.xdg.as_ref()?.create_window(surface, WindowDecorations::None, qh);
        window.set_app_id("io.github.derkezorm.nexshot");
        window.set_title(match role {
            Role::Pin => "nexshot pin",
            Role::Recording => "nexshot recording",
            _ => "nexshot",
        });
        if role == Role::Overlay {
            window.set_fullscreen(Some(output));
        }
        Some(Shell::Window(window))
    }

    /// A full-screen surface on `output`, not yet committed.
    fn new_layer(&self, output: &WlOutput) -> Result<(Shell, WpViewport)> {
        let qh = &self.queue_handle;
        let surface = self.compositor.create_surface(qh);
        let viewport = self.viewporter.get_viewport(&surface, qh, NoEvents);
        let layer = self
            .new_shell(surface, Role::Overlay, output)
            .ok_or_else(|| anyhow!("this desktop offers neither wlr-layer-shell nor xdg-shell"))?;
        layer.set_anchor(Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT);
        layer.set_exclusive_zone(-1);
        layer.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
        layer.set_size(0, 0);
        Ok((layer, viewport))
    }

    fn show(&mut self, shots: Vec<Shot>) -> Result<()> {
        self.end_countdown();
        let total: usize = shots.iter().map(|s| s.data.len()).sum();
        self.pool = Some(SlotPool::new(total.max(4096), &self.shm)?);
        let outputs: Vec<WlOutput> = self.output_state.outputs().collect();
        for shot in shots {
            let Some(output) = outputs
                .iter()
                .find(|o| self.output_state.info(o).and_then(|i| i.name).as_deref() == Some(&shot.output))
            else {
                continue;
            };
            let (layer, viewport) = self.new_layer(output)?;
            layer.commit();
            let dim = render::dimmed(&shot.data);
            self.surfaces.push(OutputSurface {
                output: output.clone(),
                layer,
                viewport,
                shot,
                dim,
                logical: (1, 1),
                configured: false,
                frame_pending: false,
                dirty: false,
            });
        }
        if self.surfaces.is_empty() {
            return Err(anyhow!("no captured output matches a Wayland output"));
        }
        if self.layer_shell.is_none() {
            // A full-screen window takes the keyboard only when activated.
            let surface = self.surfaces[0].layer.wl_surface().clone();
            self.activate(&surface);
        }
        Ok(())
    }

    /// Development aid (`NEXSHOT_DEMO=1`): a selection with one shape of each
    /// kind, to look at the drawing without a hand on the mouse.
    fn demo(&mut self) {
        let s = &self.surfaces[0];
        let (w, h) = (s.shot.width as f32, s.shot.height as f32);
        let k = s.scale() as f32;
        let sel = RectI { x: (w * 0.2) as i32, y: (h * 0.15) as i32, w: (w * 0.5) as i32, h: (h * 0.45) as i32 };
        let (x, y) = (sel.x as f32, sel.y as f32);
        self.selection = Some((0, sel));
        self.tool = Tool::Arrow;
        self.hover = Some(Item::Tool(Tool::Pixelate));
        let shapes = vec![
            Shape::Arrow { from: (x + 60.0 * k, y + 60.0 * k), to: (x + 260.0 * k, y + 160.0 * k), color: COLORS[0], width: 4.0 * k },
            Shape::Rect { a: (x + 300.0 * k, y + 40.0 * k), b: (x + 520.0 * k, y + 140.0 * k), color: COLORS[3], width: 4.0 * k, fill: false },
            Shape::Marker { points: (0..40).map(|i| (x + 40.0 * k + i as f32 * 8.0 * k, y + 220.0 * k)).collect(), color: COLORS[1], width: 18.0 * k },
            Shape::Pen { points: (0..60).map(|i| { let t = i as f32 / 10.0; (x + 360.0 * k + t * 30.0 * k, y + 240.0 * k + t.sin() * 20.0 * k) }).collect(), color: COLORS[2], width: 4.0 * k },
            Shape::Number { center: (x + 80.0 * k, y + 300.0 * k), n: 1, color: COLORS[0], radius: 14.0 * k },
            Shape::Number { center: (x + 130.0 * k, y + 300.0 * k), n: 2, color: COLORS[1], radius: 14.0 * k },
            Shape::Text { pos: (x + 170.0 * k, y + 285.0 * k), text: "Hallo nexshot".into(), color: COLORS[0], size: 22.0 * k, fill: false },
            Shape::Pixelate { a: (x + 560.0 * k, y + 200.0 * k), b: (x + 780.0 * k, y + 330.0 * k), block: 10.0 * k },
        ];
        self.shapes = shapes;
        self.editing = Some(6);
        if std::env::var("NEXSHOT_DEMO").as_deref() == Ok("text") {
            self.shapes.clear();
            self.editing = None;
            self.hover = None;
            let _ = self.start_ocr();
        }
    }

    /// The window under `p` (buffer pixels of output `idx`), cut to that
    /// output, or the whole output where there is none.
    fn window_at(&self, idx: usize, p: (i32, i32)) -> RectI {
        let s = &self.surfaces[idx];
        let size = (s.shot.width as i32, s.shot.height as i32);
        let origin = self
            .shared
            .outputs
            .lock()
            .unwrap()
            .iter()
            .find(|o| o.name == s.shot.output)
            .map(|o| (o.x, o.y))
            .unwrap_or((0, 0));
        let windows = self.shared.windows.lock().unwrap();
        crate::windows::pick(&windows, origin, s.scale_xy(), size, p)
    }

    fn close(&mut self) {
        log::debug!("overlay closed");
        self.pick = None;
        for s in self.surfaces.drain(..) {
            s.viewport.destroy();
            drop(s.layer);
        }
        self.pool = None;
        self.selection = None;
        self.drag = Drag::None;
        self.hover = None;
        self.pointer_at = None;
        self.shapes.clear();
        self.history.clear();
        self.redo.clear();
        self.editing = None;
        self.chosen = None;
        self.ocr_running = false;
        self.ocr_job += 1;
        self.ocr_cache = None;
        self.qr.clear();
        self.qr_for = None;
        self.qr_job += 1;
        self.text = None;
        self.send = None;
        self.hidden = false;
        self.pending_png = None;
        self.cursor = None;
        self.shared.busy.store(false, Ordering::SeqCst);
    }

    fn surface_index(&self, surface: &WlSurface) -> Option<usize> {
        self.surfaces.iter().position(|s| s.layer.wl_surface() == surface)
    }

    fn request_redraw(&mut self, idx: usize) {
        let Some(s) = self.surfaces.get_mut(idx) else { return };
        if !s.configured {
            return;
        }
        if s.frame_pending {
            s.dirty = true;
        } else {
            self.draw(idx);
        }
    }

    /// The desktop switched between dark and light: everything on screen anew.
    fn theme_changed(&mut self) {
        self.redraw_all();
        self.redraw_settings();
        self.draw_indicator();
        self.draw_countdown();
    }

    fn redraw_all(&mut self) {
        for i in 0..self.surfaces.len() {
            self.request_redraw(i);
        }
    }

    fn bar_visible(&self) -> bool {
        matches!(self.drag, Drag::None)
            && !self.ocr_running
            && !self.hidden
            && !self.surfaces.is_empty()
            && self.selection.is_none_or(|(_, s)| s.w > 0)
    }

    /// The bar's panel and buttons, in buffer pixels of the selection's output.
    fn bar_layout(&self) -> Option<(usize, BarLayout)> {
        // Without a selection a small bar sits at the top of the screen under
        // the pointer, so the settings can be reached before drawing anything.
        let (idx, sel) = match self.selection {
            Some((idx, sel)) => (idx, Some(sel)),
            None => (self.pointer_at.map(|(i, _)| i).unwrap_or(0), None),
        };
        let s = self.surfaces.get(idx)?;
        let (ow, oh) = (s.shot.width as i32, s.shot.height as i32);
        let btn = s.px(36.0) as i32;
        let gap = s.px(2.0) as i32;
        let sep = s.px(10.0) as i32;
        let pad = s.px(6.0) as i32;
        let row_gap = s.px(4.0) as i32;
        let font_px = s.px(14.0);
        let width_of = |item: Item| -> i32 {
            match (item, item.label(), &self.font) {
                (Item::Color(_), ..) => s.px(26.0) as i32,
                (Item::App(t), _, Some(font)) => (s.px(12.0 + 22.0 + 8.0 + 14.0) + render::text_width(font, font_px, t.id())) as i32,
                (Item::Field, ..) => s.px(320.0) as i32,
                (Item::CopyText, _, Some(font)) => {
                    let label = render::text_width(font, font_px, tr(Text::CopySelection))
                        .max(render::text_width(font, font_px, tr(Text::CopyAll)));
                    (s.px(12.0 + 20.0 + 8.0 + 14.0) + label) as i32
                }
                (_, Some(t), Some(font)) => (s.px(12.0 + 20.0 + 8.0 + 14.0) + render::text_width(font, font_px, tr(t))) as i32,
                _ => btn,
            }
        };
        let rows = bar_rows(if sel.is_some() { self.bar_mode() } else { BarMode::Start });
        let row_widths: Vec<i32> = rows
            .iter()
            .map(|row| {
                let mut w = 0;
                for (i, cell) in row.iter().enumerate() {
                    w += match cell {
                        Some(item) => width_of(*item),
                        None => sep,
                    };
                    if i + 1 < row.len() {
                        w += gap;
                    }
                }
                w
            })
            .collect();
        let inner_w = *row_widths.iter().max().unwrap_or(&0);
        let panel_w = inner_w + 2 * pad;
        let panel_h = rows.len() as i32 * btn + (rows.len() as i32 - 1) * row_gap + 2 * pad;
        let margin = s.px(10.0) as i32;
        let Some(sel) = sel else {
            let x = (ow - panel_w) / 2;
            let y = s.px(18.0) as i32;
            let mut items = Vec::new();
            let mut bx = x + pad;
            for item in rows[0].iter().flatten() {
                let w = width_of(*item);
                items.push((*item, RectI { x: bx, y: y + pad, w, h: btn }));
                bx += w + gap;
            }
            return Some((idx, BarLayout { panel: RectI { x, y, w: panel_w, h: panel_h }, items, list: None }));
        };
        let mut y = sel.y + sel.h + margin;
        if y + panel_h > oh {
            y = sel.y - margin - panel_h;
        }
        if y < 0 {
            y = (sel.y + sel.h - margin - panel_h).clamp(0, (oh - panel_h).max(0));
        }
        let x = (sel.x + sel.w / 2 - panel_w / 2).clamp(0, (ow - panel_w).max(0));
        let mut items = Vec::new();
        for (r, row) in rows.iter().enumerate() {
            let mut bx = x + pad + (inner_w - row_widths[r]) / 2;
            let by = y + pad + r as i32 * (btn + row_gap);
            for cell in row {
                match cell {
                    Some(item) => {
                        let w = width_of(*item);
                        items.push((*item, RectI { x: bx, y: by, w, h: btn }));
                        bx += w + gap;
                    }
                    None => bx += sep + gap,
                }
            }
        }
        let panel = RectI { x, y, w: panel_w, h: panel_h };
        let field = items.iter().find(|(i, _)| *i == Item::Field).map(|(_, r)| *r);
        let list = match (&self.send, field) {
            (Some(Sending { stage: Stage::Field(_), text, picker: Some(p), .. }), Some(field)) => {
                Some(p.layout(text, field, panel, None, (ow, oh), s.scale() as f32))
            }
            _ => None,
        };
        Some((idx, BarLayout { panel, items, list }))
    }

    fn bar_mode(&self) -> BarMode<'_> {
        match &self.send {
            Some(Sending { stage: Stage::Pick, apps, .. }) => BarMode::Pick(apps),
            Some(_) => BarMode::Field,
            None if self.text.is_some() => BarMode::Text,
            None => BarMode::Normal { apps: self.send_targets(), qr: !self.qr.is_empty() },
        }
    }

    /// The connected apps that take a screenshot.
    fn send_targets(&self) -> Vec<Target> {
        self.send_targets_for("image/png")
    }

    /// The connected apps that take files of type `mime`.
    fn send_targets_for(&self, mime: &str) -> Vec<Target> {
        Target::ALL
            .into_iter()
            .filter(|t| t.takes(mime) && self.keys.contains_key(t) && !self.config.nexapps.url(*t).is_empty())
            .collect()
    }

    fn hit_bar(&self, idx: usize, p: (i32, i32)) -> Option<Item> {
        if !self.bar_visible() {
            return None;
        }
        let (bidx, bar) = self.bar_layout()?;
        if bidx != idx {
            return None;
        }
        if let Some(n) = bar.list.as_ref().and_then(|l| l.hit(p)) {
            return Some(Item::Drawer(n));
        }
        bar.items.into_iter().find(|(_, r)| r.contains(p.0, p.1)).map(|(i, _)| i)
    }

    fn over_bar_panel(&self, idx: usize, p: (i32, i32)) -> bool {
        self.bar_visible() && self.bar_layout().is_some_and(|(i, bar)| {
            i == idx && (bar.panel.contains(p.0, p.1) || bar.list.is_some_and(|l| l.rect.contains(p.0, p.1)))
        })
    }

    fn draw(&mut self, idx: usize) {
        let started = std::time::Instant::now();
        let qh = self.queue_handle.clone();
        let selection = self.selection;
        let hover = self.hover;
        let bar = if self.bar_visible() { self.bar_layout().filter(|(i, _)| *i == idx).map(|(_, b)| b) } else { None };
        let pointer_here = self.pointer_at.map(|(i, _)| i == idx).unwrap_or(false);
        let can_undo = self.history.iter().any(|h| *h != self.shapes);
        let can_redo = !self.redo.is_empty();
        let ocr_ok = ocr::available();
        // KWin's screencast, or else the screen-sharing portal.
        let video_ok = true;
        let has_marked = self.text.as_ref().is_some_and(|t| t.range().is_some());
        let sending = self.send.as_ref().map(|s| (s.stage, s.text.clone()));
        let can_send = self.send.as_ref().is_some_and(|s| s.picker.as_ref().is_none_or(|p| p.place(&s.text).is_some()));
        let (tool, color, size, fill) = (self.tool, self.color, self.size, self.fill);
        let editing = self.editing;
        let ocr_running = self.ocr_running;
        let show_hint = selection.is_none() && (pointer_here || self.pointer_at.is_none());
        let pick = if selection.is_none() { self.pick } else { None };

        let qr_link = self.qr_link().is_some();
        let Some(pool) = self.pool.as_mut() else { return };
        let s = &mut self.surfaces[idx];
        let (w, h) = (s.shot.width as i32, s.shot.height as i32);
        let Ok((buffer, data)) = pool.create_buffer(w, h, w * 4, wl_shm::Format::Argb8888) else {
            log::error!("out of buffer memory");
            return;
        };
        data.copy_from_slice(&s.dim);
        let mut c = Canvas { data, width: w, height: h };
        let scale = s.shot.width as f32 / s.logical.0.max(1) as f32;
        let px = |v: f32| v * scale;
        let font = self.font.as_ref();

        if let Some((i, sel)) = selection.filter(|(i, _)| *i == idx) {
            let _ = i;
            c.copy_from(&s.shot.data, sel);
            annotate::draw_spotlights(&mut c, &self.shapes, (0.0, 0.0), (sel.x, sel.y, sel.x + sel.w, sel.y + sel.h));
            for (k, shape) in self.shapes.iter().enumerate() {
                annotate::draw(&mut c, shape, (0.0, 0.0), font, editing == Some(k));
            }
            // The chosen shape: a thin frame around it and its handles.
            if let Some(shape) = self.chosen.filter(|_| tool == Tool::Select).and_then(|k| self.shapes.get(k)) {
                let (x0, y0, x1, y1) = shape.bounds(font);
                let pad = px(5.0);
                let frame = RectI {
                    x: (x0 - pad).floor() as i32,
                    y: (y0 - pad).floor() as i32,
                    w: (x1 - x0 + 2.0 * pad).ceil() as i32,
                    h: (y1 - y0 + 2.0 * pad).ceil() as i32,
                };
                c.outline(frame, px(1.0).max(1.0), render::ACCENT);
                for (_, (hx, hy)) in shape.handles() {
                    c.fill_circle(hx, hy, px(5.0), render::WHITE);
                    c.stroke_circle(hx, hy, px(5.0), px(1.5), render::ACCENT);
                }
            }
            if let Some(t) = &self.text {
                draw_words(&mut c, t, scale);
            }
            c.outline(sel, px(1.5).max(1.0), render::ACCENT);
            // The grips crop the picture with any tool, also after drawing.
            if self.text.is_none() && sending.is_none() {
                for ((hx, hy), _) in grips(sel) {
                    let (hx, hy) = (hx as f32, hy as f32);
                    c.fill_circle(hx, hy, px(4.5), render::WHITE);
                    c.stroke_circle(hx, hy, px(4.5), px(1.5), render::ACCENT);
                }
            }
            if let Some(font) = font {
                // Size in real pixels, above the selection.
                let label = format!("{} × {}", sel.w, sel.h);
                let fpx = px(13.0);
                let tw = render::text_width(font, fpx, &label);
                let (lw, lh) = ((tw + px(16.0)) as i32, px(24.0) as i32);
                let mut ly = sel.y - lh - px(6.0) as i32;
                if ly < 0 {
                    ly = sel.y + px(6.0) as i32;
                }
                let lx = sel.x.clamp(0, (w - lw).max(0));
                c.panel(RectI { x: lx, y: ly, w: lw, h: lh }, px(6.0), px(1.0));
                c.text(font, fpx, lx as f32 + px(8.0), ly as f32 + lh as f32 * 0.5 + fpx * 0.36, &label, theme().text);

                if ocr_running {
                    pill(&mut c, font, px(15.0), scale, (sel.x + sel.w / 2, sel.y + sel.h / 2), tr(Text::Recognizing));
                }
            }
        } else if let Some((_, r)) = pick.filter(|(i, _)| *i == idx) {
            // What a click would take: bright, with a frame.
            c.copy_from(&s.shot.data, r);
            c.outline(r, px(2.0).max(1.0), render::ACCENT);
            if let Some(font) = font {
                pill(&mut c, font, px(15.0), scale, (w / 2, h / 2), tr(Text::Hint));
            }
        } else if show_hint {
            if let Some(font) = font {
                pill(&mut c, font, px(15.0), scale, (w / 2, h / 2), tr(Text::Hint));
            }
        }

        if let Some(bar) = bar {
            c.panel(bar.panel, px(10.0), px(1.0));
            let mut tooltip = None;
            for (item, r) in &bar.items {
                let (item, r) = (*item, *r);
                let active = item == Item::Tool(tool) || (item == Item::Fill && fill);
                if active {
                    c.fill_round_rect(r, px(7.0), theme().active);
                } else if hover == Some(item) {
                    c.fill_round_rect(r, px(7.0), theme().panel_hover);
                }
                if hover == Some(item) {
                    tooltip = match item {
                        Item::SendTo(t) => Some((tr(Text::SendTo).replace("{}", t.id()), r)),
                        Item::Delay => Some((tr(Text::DelayTip).replace("{}", &self.config.delay_secs.to_string()), r)),
                        Item::Qr => {
                            let text = self.qr.join(" · ");
                            let short: String = text.chars().take(70).collect();
                            let short = if short.len() < text.len() { format!("{short}…") } else { short };
                            let tip = if qr_link { Text::QrOpenTip } else { Text::QrCopyTip };
                            Some((tr(tip).replace("{}", &short), r))
                        }
                        _ => item.tooltip().map(|t| (tr(t).to_string(), r)),
                    };
                }
                let busy = matches!(sending, Some((Stage::Busy(_), _)));
                let enabled = match item {
                    Item::SendNow => !busy && can_send,
                    Item::Back => !busy,
                    Item::Undo => can_undo,
                    Item::Redo => can_redo,
                    Item::Ocr => ocr_ok,
                    Item::Video | Item::Scroll => video_ok,
                    _ => true,
                };
                let ink = if enabled { theme().text } else { theme().disabled };
                let (cx, cy) = (r.x as f32 + r.w as f32 / 2.0, r.y as f32 + r.h as f32 / 2.0);
                match item {
                    Item::Color(i) => {
                        if i == color {
                            c.stroke_circle(cx, cy, px(10.5), px(2.0), theme().text);
                        }
                        c.fill_circle(cx, cy, px(7.5), COLORS[i]);
                        if i == COLORS.len() - 1 || lost_on_panel(COLORS[i]) {
                            c.stroke_circle(cx, cy, px(7.5), px(1.0), Rgba(0x80, 0x80, 0x80, 0xff));
                        }
                    }
                    Item::Size => {
                        let radius = [2.5, 4.0, 6.0][size];
                        c.fill_circle(cx, cy, px(radius), COLORS[color]);
                        if lost_on_panel(COLORS[color]) {
                            c.stroke_circle(cx, cy, px(radius), px(1.0), Rgba(0x80, 0x80, 0x80, 0xff));
                        }
                    }
                    Item::SendTo(t) => {
                        if let Some(img) = self.nex_icons.get(&Some(t)) {
                            let isz = px(24.0);
                            c.image(img, cx - isz / 2.0, cy - isz / 2.0, isz);
                        }
                    }
                    Item::App(t) => {
                        let isz = px(22.0);
                        let ix = r.x as f32 + px(12.0);
                        if let Some(img) = self.nex_icons.get(&Some(t)) {
                            c.image(img, ix, cy - isz / 2.0, isz);
                        }
                        if let Some(font) = font {
                            let fpx = px(14.0);
                            c.text(font, fpx, ix + isz + px(8.0), cy + fpx * 0.36, t.id(), ink);
                        }
                    }
                    Item::SendNow => {
                        // The app it goes to, then "Send".
                        let isz = px(22.0);
                        let ix = r.x as f32 + px(12.0);
                        let target = match sending {
                            Some((Stage::Field(t) | Stage::Busy(t), _)) => Some(t),
                            _ => None,
                        };
                        match target.and_then(|t| self.nex_icons.get(&Some(t))) {
                            Some(img) => c.image(img, ix, cy - isz / 2.0, isz),
                            None => c.icon(Icon::Send, ix, cy - isz / 2.0, isz, ink),
                        }
                        if let Some(font) = font {
                            let fpx = px(14.0);
                            c.text(font, fpx, ix + isz + px(8.0), cy + fpx * 0.36, tr(Text::Send), ink);
                        }
                    }
                    Item::Field => {
                        let inset = px(3.0) as i32;
                        let field = RectI { x: r.x + inset, y: r.y + inset, w: r.w - 2 * inset, h: r.h - 2 * inset };
                        c.fill_round_rect(field, px(6.0), theme().panel_field);
                        let Some(font) = font else { continue };
                        let Some((stage, typed)) = &sending else { continue };
                        let fpx = px(14.0);
                        let x0 = field.x as f32 + px(10.0);
                        let room = field.w as f32 - px(24.0);
                        let (shown, muted, caret) = match stage {
                            Stage::Busy(_) => (tr(Text::Sending).to_string(), true, false),
                            Stage::Field(t) if typed.is_empty() => (tr(field_text(*t)).to_string(), true, true),
                            _ => (typed.clone(), false, true),
                        };
                        // Long text shows its end, where typing happens.
                        let mut shown = shown;
                        while !muted && render::text_width(font, fpx, &shown) > room && !shown.is_empty() {
                            shown.remove(0);
                        }
                        let tint = if muted { theme().muted } else { theme().text };
                        // An empty field's hint starts just after the caret.
                        let tx = if muted && caret { x0 + px(5.0) } else { x0 };
                        c.text(font, fpx, tx, cy + fpx * 0.36, &shown, tint);
                        if caret {
                            let cxp = if muted { x0 } else { x0 + render::text_width(font, fpx, &shown) + px(1.0) };
                            c.fill_rect_f(cxp, cy - px(9.0), px(1.6), px(18.0), theme().text);
                        }
                    }
                    _ => {
                        let isz = px(20.0);
                        let icon = item.icon().expect("item with icon");
                        let label = match item {
                            Item::CopyText if !has_marked => Some(Text::CopyAll),
                            _ => item.label(),
                        };
                        match (label, font) {
                            (Some(t), Some(font)) => {
                                let ix = r.x as f32 + px(12.0);
                                c.icon(icon, ix, cy - isz / 2.0, isz, ink);
                                let fpx = px(14.0);
                                c.text(font, fpx, ix + isz + px(8.0), cy + fpx * 0.36, tr(t), ink);
                            }
                            _ => c.icon(icon, cx - isz / 2.0, cy - isz / 2.0, isz, ink),
                        }
                    }
                }
            }
            if let (Some(list), Some(Sending { text, picker: Some(p), .. })) = (&bar.list, &self.send) {
                let row = match hover {
                    Some(Item::Drawer(n)) => Some(n),
                    _ => None,
                };
                p.draw(&mut c, list, text, row, scale, font);
            }
            if let (Some((tip, r)), Some(font)) = (tooltip, font) {
                let text = tip.as_str();
                let fpx = px(13.0);
                let tw = render::text_width(font, fpx, text);
                let (tw_i, th) = ((tw + px(16.0)) as i32, px(26.0) as i32);
                let mut ty = bar.panel.y - th - px(6.0) as i32;
                if ty < 0 {
                    ty = bar.panel.y + bar.panel.h + px(6.0) as i32;
                }
                let tx = (r.x + r.w / 2 - tw_i / 2).clamp(0, (w - tw_i).max(0));
                c.panel(RectI { x: tx, y: ty, w: tw_i, h: th }, px(6.0), px(1.0));
                c.text(font, fpx, tx as f32 + px(8.0), ty as f32 + th as f32 * 0.5 + fpx * 0.36, text, theme().text);
            }
        }

        let surface = s.layer.wl_surface();
        surface.damage_buffer(0, 0, w, h);
        surface.frame(&qh, FrameCallbackData(surface.clone()));
        if buffer.attach_to(surface).is_err() {
            log::error!("cannot attach buffer");
            return;
        }
        s.layer.commit();
        s.frame_pending = true;
        s.dirty = false;
        log::trace!("draw {idx} took {:?}", started.elapsed());
    }

    /// The selected pixels as captured, without annotations.
    fn raw_selection(&self) -> Option<(Vec<u8>, u32, u32, RectI, f64)> {
        let (idx, sel) = self.selection?;
        let s = self.surfaces.get(idx)?;
        let sel = sel.clamp_to(s.shot.width as i32, s.shot.height as i32);
        if sel.w < 1 || sel.h < 1 {
            return None;
        }
        let mut out = Vec::with_capacity((sel.w * sel.h * 4) as usize);
        for y in sel.y..sel.y + sel.h {
            let start = ((y * s.shot.width as i32 + sel.x) * 4) as usize;
            out.extend_from_slice(&s.shot.data[start..start + (sel.w * 4) as usize]);
        }
        Some((out, sel.w as u32, sel.h as u32, sel, s.scale()))
    }

    /// The selected pixels with the annotations drawn in.
    fn final_image(&self) -> Option<(Vec<u8>, u32, u32)> {
        let (mut px, w, h, sel, _) = self.raw_selection()?;
        {
            let mut c = Canvas { data: &mut px, width: w as i32, height: h as i32 };
            annotate::draw_spotlights(&mut c, &self.shapes, (sel.x as f32, sel.y as f32), (0, 0, w as i32, h as i32));
            for shape in &self.shapes {
                annotate::draw(&mut c, shape, (sel.x as f32, sel.y as f32), self.font.as_ref(), false);
            }
        }
        Some((px, w, h))
    }

    fn act(&mut self, item: Item) {
        self.finish_editing();
        let result = match item {
            Item::Tool(t) => {
                self.tool = t;
                if t != Tool::Select {
                    self.chosen = None;
                }
                Ok(false)
            }
            Item::Color(i) => {
                self.color = i;
                // A chosen shape takes the colour too.
                if let Some(k) = self.chosen.filter(|&k| k < self.shapes.len()) {
                    self.remember();
                    self.shapes[k].set_color(COLORS[i]);
                }
                Ok(false)
            }
            Item::Size => {
                self.size = (self.size + 1) % SIZES.len();
                if let (Some(k), Some((sidx, _))) = (self.chosen.filter(|&k| k < self.shapes.len()), self.selection) {
                    let s = &self.surfaces[sidx];
                    let sizes = SIZES[self.size].map(|v| s.px(v));
                    self.remember();
                    self.shapes[k].set_size(sizes);
                }
                Ok(false)
            }
            Item::Fill => {
                self.fill = !self.fill;
                // A chosen shape that can be filled follows.
                if let Some(k) = self.chosen.filter(|&k| k < self.shapes.len()) {
                    let mut changed = self.shapes[k].clone();
                    if changed.set_fill(self.fill) && changed != self.shapes[k] {
                        self.remember();
                        self.shapes[k] = changed;
                    }
                }
                Ok(false)
            }
            Item::Undo => {
                self.undo();
                Ok(false)
            }
            Item::Redo => {
                self.redo();
                Ok(false)
            }
            Item::Ocr => self.start_ocr().map(|_| false),
            Item::Video => self.start_session(Mode::Video).map(|_| false),
            Item::Scroll => self.start_session(Mode::Scroll).map(|_| false),
            Item::Close => Ok(true),
            Item::Copy => self.copy().map(|_| true),
            Item::Save => self.save().map(|_| true),
            Item::SaveAs => self.save_as().map(|_| false),
            Item::Settings => {
                self.open_settings();
                Ok(false)
            }
            Item::FullScreen => {
                let idx = self.pointer_at.map(|(i, _)| i).unwrap_or(0);
                if let Some(s) = self.surfaces.get(idx) {
                    self.selection = Some((idx, RectI { x: 0, y: 0, w: s.shot.width as i32, h: s.shot.height as i32 }));
                    self.pick = None;
                    self.hover = None;
                }
                Ok(false)
            }
            Item::Pin => self.pin().map(|_| true),
            Item::Qr => self.use_qr().map(|_| true),
            Item::Delay => {
                // The overlay goes; a small countdown stays at the top of the
                // screen under the pointer until the picture is taken again.
                let idx = self.pointer_at.map(|(i, _)| i).unwrap_or(0);
                let Some(s) = self.surfaces.get(idx) else { return };
                let (output, scale) = (s.output.clone(), s.scale());
                self.close();
                self.start_countdown(output, scale, self.config.delay_secs.max(1));
                Ok(false)
            }
            Item::Back => {
                self.send_back();
                self.text = None;
                Ok(false)
            }
            Item::SelectAll => {
                if let Some(t) = &mut self.text {
                    t.anchor = Some(0);
                    t.end = Some(t.words.len().saturating_sub(1));
                }
                Ok(false)
            }
            Item::CopyText => self.copy_text().map(|_| true),
            Item::Send => {
                let apps = self.send_targets();
                let one = match apps.as_slice() {
                    [] => return,
                    [one] => Some(*one),
                    _ => None,
                };
                self.send = Some(Sending { stage: Stage::Pick, text: String::new(), apps, picker: None });
                if let Some(t) = one {
                    self.open_field(t);
                }
                Ok(false)
            }
            Item::App(t) => {
                self.open_field(t);
                Ok(false)
            }
            Item::SendTo(t) => {
                // Back from the field leaves sending, there is nothing to pick.
                self.send = Some(Sending { stage: Stage::Pick, text: String::new(), apps: vec![t], picker: None });
                self.open_field(t);
                Ok(false)
            }
            Item::Field => Ok(false),
            Item::Drawer(n) => {
                if let Some(p) = self.send.as_mut().and_then(|s| s.picker.as_mut()) {
                    p.choose(n);
                }
                Ok(false)
            }
            Item::SendNow => self.start_send().map(|_| false),
        };
        match result {
            Ok(true) => self.close(),
            Ok(false) => self.changed = true,
            Err(e) => {
                log::error!("{item:?} failed: {e:#}");
                crate::notify(tr(Text::ActionFailed), &format!("{e:#}"));
                self.close();
            }
        }
    }

    /// Asks for the title; for nextrans also which drawer, from a fresh list.
    fn open_field(&mut self, target: Target) {
        let Some(s) = &mut self.send else { return };
        s.stage = Stage::Field(target);
        s.picker = (target == Target::Trans).then(Picker::new);
        if s.picker.is_some() {
            self.fetch_drawers();
        }
    }

    /// Fetches the drawers of nextrans on the side; `Msg::Drawers` brings them.
    fn fetch_drawers(&self) {
        let (Some(tx), Some(key)) = (self.tx.clone(), self.keys.get(&Target::Trans).cloned()) else { return };
        let url = self.config.nexapps.url(Target::Trans).to_string();
        std::thread::spawn(move || {
            let _ = tx.send(Msg::Drawers(crate::nexapps::drawers(&url, &key).map_err(|p| p.text(Target::Trans))));
        });
    }

    fn drawers_loaded(&mut self, result: std::result::Result<Vec<crate::nexapps::Drawer>, String>) {
        if let Err(e) = &result {
            log::error!("the drawers of nextrans: {e}");
        }
        if let Some(RecSend { picker: Some(p), text, .. }) = self.rec.as_mut().and_then(|r| r.send.as_mut()) {
            p.loaded(result, text);
            self.draw_indicator();
        } else if let Some(Sending { picker: Some(p), text, .. }) = &mut self.send {
            p.loaded(result, text);
            self.changed = true;
            self.after_input(None);
        }
    }

    /// One step back out of sending: from the field to the list of apps, or out.
    fn send_back(&mut self) {
        match &mut self.send {
            Some(s @ Sending { stage: Stage::Field(_), .. }) if s.apps.len() > 1 => s.stage = Stage::Pick,
            Some(Sending { stage: Stage::Busy(_), .. }) => {}
            _ => self.send = None,
        }
    }

    /// Sends the finished image to the app chosen, on the side; the overlay
    /// stays (showing "Sending…") so a link can still go to the clipboard.
    fn start_send(&mut self) -> Result<()> {
        let Some(s) = &self.send else { return Ok(()) };
        let Stage::Field(target) = s.stage else { return Ok(()) };
        let label = s.text.clone();
        let place = s.picker.as_ref().and_then(|p| p.place(&label));
        if s.picker.is_some() && place.is_none() {
            // No drawer chosen or named yet.
            return Ok(());
        }
        let key = self.keys.get(&target).cloned().ok_or_else(|| anyhow!("no key for {}", target.id()))?;
        let url = self.config.nexapps.url(target).to_string();
        let days = self.config.nexapps.nextrans_days;
        let (px, w, h) = self.final_image().ok_or_else(|| anyhow!("nothing selected"))?;
        let name = self.config.file_name_now();
        let tx = self.tx.clone().ok_or_else(|| anyhow!("no message channel"))?;
        if let Some(s) = &mut self.send {
            s.stage = Stage::Busy(target);
        }
        std::thread::spawn(move || {
            let result = capture::encode_png(&px, w, h).map_err(|e| format!("{e:#}")).and_then(|png| {
                let file = crate::nexapps::Payload { bytes: png, name, mime: "image/png" };
                crate::nexapps::send(target, &url, &key, &file, &label, place.as_ref(), days).map_err(|p| p.text(target))
            });
            let _ = tx.send(Msg::Sent(target, result));
        });
        Ok(())
    }

    /// Sending finished: a link to the clipboard, a word to the person.
    fn sent(&mut self, target: Target, result: std::result::Result<crate::nexapps::Sent, String>) {
        let waiting = matches!(&self.send, Some(Sending { stage: Stage::Busy(t), .. }) if *t == target);
        match result {
            Ok(sent) => {
                log::info!("sent to {}", target.id());
                self.announce_sent(target, &sent, waiting);
                if waiting {
                    self.send = None;
                    self.close();
                }
            }
            Err(e) => {
                log::error!("sending to {} failed: {e}", target.id());
                crate::notify(&tr(Text::SendFailed).replace("{}", target.id()), &e);
                if waiting {
                    if let Some(s) = &mut self.send {
                        s.stage = Stage::Field(target);
                        if s.picker.is_some() {
                            // The drawer may be gone.
                            self.fetch_drawers();
                        }
                    }
                    self.changed = true;
                    self.after_input(None);
                }
            }
        }
    }

    /// Tells the person where it went; a nextrans link goes to the clipboard
    /// when nexshot still has a surface that may set it (`can_copy`).
    fn announce_sent(&mut self, target: Target, sent: &crate::nexapps::Sent, can_copy: bool) {
        match (target, &sent.link) {
            (Target::Trans, Some(link)) => {
                let copied = can_copy && self.offer(&TEXT_MIMES, link.clone().into_bytes()).is_ok();
                let days = self.config.nexapps.nextrans_days.to_string();
                crate::notify(&tr(Text::SentTrans).replace("{}", &days), if copied { link } else { "" });
            }
            (Target::Trans, None) => {
                crate::notify("nexshot", &tr(Text::SentDrawer).replace("{}", sent.drawer.as_deref().unwrap_or_default()));
            }
            (Target::Notes, _) => crate::notify("nexshot", tr(Text::SentNotes)),
            (Target::Paper, _) => crate::notify("nexshot", tr(Text::SentPaper)),
        }
    }

    fn offer(&mut self, mimes: &[&str], data: Vec<u8>) -> Result<()> {
        let device = self.data_device.as_ref().ok_or_else(|| anyhow!("no clipboard device"))?;
        let source = self.data_device_manager.create_copy_paste_source(&self.queue_handle, mimes.iter().copied());
        source.set_selection(device, self.last_serial);
        self.clip = Some(Clip { source, mimes: mimes.iter().map(|m| m.to_string()).collect(), data: Arc::new(data) });
        Ok(())
    }

    fn copy(&mut self) -> Result<()> {
        let (px, w, h) = self.final_image().ok_or_else(|| anyhow!("nothing selected"))?;
        let png = capture::encode_png(&px, w, h)?;
        self.offer(&["image/png"], png)
    }

    fn save(&mut self) -> Result<()> {
        let (px, w, h) = self.final_image().ok_or_else(|| anyhow!("nothing selected"))?;
        let png = capture::encode_png(&px, w, h)?;
        let path = self.config.new_screenshot_path();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        std::fs::write(&path, png).with_context(|| format!("writing {}", path.display()))?;
        log::info!("saved {}", path.display());
        crate::notify(tr(Text::Saved), &path.display().to_string());
        Ok(())
    }

    /// Finds the words in the selection, or reuses them if the selection has
    /// not changed, and switches to text mode.
    fn start_ocr(&mut self) -> Result<()> {
        if !ocr::available() {
            crate::notify("nexshot", tr(Text::NoTesseract));
            return Ok(());
        }
        let (px, w, h, sel, scale) = self.raw_selection().ok_or_else(|| anyhow!("nothing selected"))?;
        if let Some((cached, words)) = &self.ocr_cache {
            if *cached == sel {
                self.text = Some(TextSel { words: words.clone(), anchor: None, end: None });
                return Ok(());
            }
        }
        let tx = self.tx.clone().ok_or_else(|| anyhow!("no event channel"))?;
        self.ocr_running = true;
        self.ocr_job += 1;
        let job = self.ocr_job;
        let langs = self.config.ocr_languages.clone();
        std::thread::spawn(move || {
            let result = ocr::recognize(&px, w, h, scale, &langs)
                .map(|words| {
                    // From the crop's pixels to the output's.
                    words.into_iter().map(|w| Word { x: w.x + sel.x as f32, y: w.y + sel.y as f32, ..w }).collect()
                })
                .map_err(|e| format!("{e:#}"));
            let _ = tx.send(Msg::Ocr(job, result));
        });
        Ok(())
    }

    fn ocr_done(&mut self, job: u64, result: std::result::Result<Vec<Word>, String>) {
        if job != self.ocr_job || !self.ocr_running || self.surfaces.is_empty() {
            return;
        }
        self.ocr_running = false;
        match result {
            Ok(words) if !words.is_empty() => {
                if let Some((_, _, _, sel, _)) = self.raw_selection() {
                    self.ocr_cache = Some((sel, words.clone()));
                }
                let demo = std::env::var("NEXSHOT_DEMO").as_deref() == Ok("text");
                let (anchor, end) = if demo { (Some(2), Some(9.min(words.len() - 1))) } else { (None, None) };
                self.text = Some(TextSel { words, anchor, end });
            }
            Ok(_) => crate::notify("nexshot", tr(Text::NoText)),
            Err(e) => crate::notify(tr(Text::ActionFailed), &e),
        }
        self.redraw_all();
    }

    /// Searches the selection for QR codes once it stops changing.
    fn look_for_qr(&mut self) {
        if self.drag != Drag::None || self.selection == self.qr_for || self.surfaces.is_empty() {
            return;
        }
        self.qr_for = self.selection;
        self.qr_job += 1;
        if !self.qr.is_empty() {
            self.qr.clear();
            self.changed = true;
        }
        let (Some((px, w, h, _, _)), Some(tx)) = (self.raw_selection(), self.tx.clone()) else { return };
        let job = self.qr_job;
        std::thread::spawn(move || {
            let _ = tx.send(Msg::Qr(job, crate::qr::read(&px, w, h)));
        });
    }

    /// The link, when the selection holds a single code that is a web link.
    fn qr_link(&self) -> Option<&str> {
        match self.qr.as_slice() {
            [one] if crate::qr::is_link(one) => Some(one.trim()),
            _ => None,
        }
    }

    /// Copies what the codes say; a single web link also opens in the browser.
    fn use_qr(&mut self) -> Result<()> {
        let text = self.qr.join("\n");
        if text.is_empty() {
            return Err(anyhow!("no QR code"));
        }
        let link = self.qr_link().map(str::to_string);
        self.offer(&TEXT_MIMES, text.clone().into_bytes())?;
        if let Some(link) = link {
            std::process::Command::new("xdg-open")
                .arg(&link)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .spawn()
                .map_err(|e| anyhow!("cannot open the link: {e}"))?;
            crate::notify(tr(Text::QrOpened), &link);
        } else {
            let preview: String = text.chars().take(120).collect();
            crate::notify(tr(Text::QrCopied), &preview);
        }
        Ok(())
    }

    fn copy_text(&mut self) -> Result<()> {
        let text = self.text.as_ref().map(|t| t.text()).unwrap_or_default();
        if text.trim().is_empty() {
            return Err(anyhow!("no text"));
        }
        let preview: String = text.chars().take(120).collect();
        self.offer(&TEXT_MIMES, text.into_bytes())?;
        crate::notify(tr(Text::TextCopied), &preview);
        Ok(())
    }

    /// Hides the overlay and asks the desktop's save dialog where to put the
    /// image. The overlay comes back if the dialog is cancelled.
    fn save_as(&mut self) -> Result<()> {
        let (px, w, h) = self.final_image().ok_or_else(|| anyhow!("nothing selected"))?;
        let png = capture::encode_png(&px, w, h)?;
        let tx = self.tx.clone().ok_or_else(|| anyhow!("no event channel"))?;
        self.pending_png = Some(png);
        self.hide();
        let dir = self.config.screenshot_dir();
        let name = self.config.file_name_now();
        std::thread::spawn(move || {
            let _ = tx.send(Msg::SaveAs(ask_save_path(dir, name)));
        });
        Ok(())
    }

    fn save_as_done(&mut self, result: std::result::Result<Option<std::path::PathBuf>, String>) {
        let Some(png) = self.pending_png.take() else { return };
        match result {
            Ok(Some(mut path)) => {
                if path.extension().is_none() {
                    path.set_extension("png");
                }
                match std::fs::write(&path, png) {
                    Ok(()) => {
                        log::info!("saved {}", path.display());
                        crate::notify(tr(Text::Saved), &path.display().to_string());
                        self.close();
                    }
                    Err(e) => {
                        crate::notify(tr(Text::ActionFailed), &format!("{}: {e}", path.display()));
                        self.unhide();
                    }
                }
            }
            Ok(None) => self.unhide(),
            Err(e) => {
                log::error!("save dialog: {e}");
                crate::notify(tr(Text::ActionFailed), &e);
                self.unhide();
            }
        }
    }

    /// Takes the overlay off the screen but keeps everything else. KWin does
    /// not show an emptied layer surface again, so each one is swapped for a
    /// fresh surface that waits, uncommitted, for [`App::unhide`].
    fn hide(&mut self) {
        if self.surfaces.is_empty() || self.hidden {
            return;
        }
        self.hidden = true;
        self.hover = None;
        self.drag = Drag::None;
        for i in 0..self.surfaces.len() {
            let Ok((layer, viewport)) = self.new_layer(&self.surfaces[i].output) else { continue };
            let s = &mut self.surfaces[i];
            let old_layer = std::mem::replace(&mut s.layer, layer);
            let old_viewport = std::mem::replace(&mut s.viewport, viewport);
            old_viewport.destroy();
            drop(old_layer);
            s.configured = false;
            s.frame_pending = false;
        }
    }

    /// Maps the overlay again; the compositor answers with a configure, which draws.
    fn unhide(&mut self) {
        if !self.hidden {
            return;
        }
        self.hidden = false;
        self.cursor = None;
        for s in &self.surfaces {
            s.layer.commit();
        }
    }

    fn save_config(&mut self) {
        if let Err(e) = self.config.save() {
            log::error!("saving settings: {e:#}");
            crate::notify(tr(Text::ActionFailed), &format!("{e:#}"));
        }
    }

    /// Asks for the keyboard for a new window with the token the hotkey brought.
    fn activate(&self, surface: &WlSurface) {
        let token = self.shared.activation.lock().unwrap().take();
        if let (Some(a), Some(token)) = (&self.activation, token) {
            a.activate(token, surface);
        }
    }

    fn open_settings(&mut self) {
        if let Some(w) = &self.settings {
            // Already open: just remember to bring the overlay back, if any.
            let _ = w;
            return;
        }
        let Some(xdg) = &self.xdg else {
            log::error!("this desktop offers no xdg-shell windows");
            return;
        };
        let globals = settings::Globals {
            compositor: &self.compositor,
            xdg,
            viewporter: &self.viewporter,
            fractional: self.fractional_mgr.as_ref(),
            shm: &self.shm,
        };
        match SettingsWindow::new(globals, &self.queue_handle, &self.config, self.font.as_ref()) {
            Ok(mut w) => {
                self.activate(w.window.wl_surface());
                w.set_hotkey(crate::hotkey::state());
                if !self.surfaces.is_empty() && !self.hidden {
                    self.hide();
                    w.back_to_overlay = true;
                }
                w.set_keys(self.keys.keys().copied().collect());
                // NEXSHOT_DEMO=connect:<app>:<url>, key in NEXSHOT_DEMO_KEY: fills
                // in "Connect…" and checks a moment later.
                let demo = std::env::var("NEXSHOT_DEMO").ok();
                if let Some((app, url)) = demo.as_deref().and_then(|d| d.strip_prefix("connect:")).and_then(|r| r.split_once(':')) {
                    if let Some(t) = Target::ALL.into_iter().find(|t| t.id() == app) {
                        w.demo_connect(t, url, &std::env::var("NEXSHOT_DEMO_KEY").unwrap_or_default());
                        if let Some(handle) = &self.loop_handle {
                            let _ = handle.insert_source(Timer::from_duration(Duration::from_millis(2500)), |_, _, app| {
                                if let Some(w) = &mut app.settings {
                                    let action = w.demo_check();
                                    app.settings_action(action);
                                }
                                TimeoutAction::Drop
                            });
                        }
                    }
                }
                self.settings = Some(w);
            }
            Err(e) => log::error!("settings window: {e:#}"),
        }
    }

    fn close_settings(&mut self) {
        let Some(mut w) = self.settings.take() else { return };
        w.finish(&mut self.config);
        self.save_config();
        let back = w.back_to_overlay;
        w.destroy();
        if back {
            self.unhide();
        }
    }

    fn redraw_settings(&mut self) {
        if let Some(w) = &mut self.settings {
            w.draw(&self.queue_handle, &self.config, self.font.as_ref());
        }
    }

    fn settings_action(&mut self, action: settings::Action) {
        match action {
            settings::Action::None => {}
            settings::Action::Redraw => self.redraw_settings(),
            settings::Action::Changed => {
                self.save_config();
                self.redraw_settings();
            }
            settings::Action::Close => self.close_settings(),
            settings::Action::BindHotkey => {
                if let Err(e) = crate::hotkey::bind() {
                    log::error!("binding the key: {e:#}");
                    crate::notify(tr(Text::ActionFailed), &format!("{e:#}"));
                }
                if let Some(w) = &mut self.settings {
                    w.set_hotkey(crate::hotkey::state());
                }
                self.redraw_settings();
            }
            settings::Action::Move => {
                if let (Some(w), Some(seat)) = (&self.settings, self.seat_state.seats().next()) {
                    w.window.move_(&seat, self.last_serial);
                }
            }
            settings::Action::Check(target, url, key) => {
                let Some(tx) = self.tx.clone() else { return };
                std::thread::spawn(move || {
                    let result = crate::nexapps::check(target, &url, &key)
                        .map_err(|p| p.text(target))
                        .and_then(|name| {
                            log::info!("{} connected as {name}", target.id());
                            crate::secrets::store(target.id(), &key).map_err(|e| format!("{e:#}"))
                        });
                    let _ = tx.send(Msg::NexappChecked(target, url, key, result));
                });
                self.redraw_settings();
            }
            settings::Action::Disconnect(target) => {
                self.keys.remove(&target);
                self.config.nexapps.set_url(target, String::new());
                self.save_config();
                if let Some(w) = &mut self.settings {
                    w.disconnected(target);
                }
                std::thread::spawn(move || crate::secrets::remove(target.id()));
                self.redraw_settings();
            }
            settings::Action::Paste => self.paste_text(),
            settings::Action::PickFolder(kind) => {
                let Some(tx) = self.tx.clone() else { return };
                let current = match kind {
                    FolderKind::Screenshots => self.config.screenshot_dir(),
                    FolderKind::Videos => self.config.video_dir(),
                };
                std::thread::spawn(move || {
                    let path = settings::pick_folder(current);
                    let _ = tx.send(Msg::Folder(kind, path));
                });
            }
        }
    }

    /// Reads the keys of the connected apps from the keyring, on the side: the
    /// keyring may ask to be unlocked first.
    fn load_keys(&self) {
        let Some(tx) = self.tx.clone() else { return };
        let wanted: Vec<Target> = Target::ALL.into_iter().filter(|t| !self.config.nexapps.url(*t).is_empty()).collect();
        if wanted.is_empty() {
            return;
        }
        std::thread::spawn(move || {
            let keys = wanted.into_iter().filter_map(|t| crate::secrets::load(t.id()).map(|k| (t, k))).collect();
            let _ = tx.send(Msg::KeysLoaded(keys));
        });
    }

    /// Fetches the clipboard's text for the settings window (Ctrl+V).
    fn paste_text(&mut self) {
        let (Some(dev), Some(tx)) = (&self.data_device, self.tx.clone()) else { return };
        let Some(offer) = dev.data().selection_offer() else { return };
        let Some(mime) = offer.with_mime_types(|ms| TEXT_MIMES.iter().find(|m| ms.iter().any(|x| x == *m)).copied()) else {
            return;
        };
        match offer.receive(mime.to_string()) {
            Ok(mut pipe) => {
                std::thread::spawn(move || {
                    let mut text = String::new();
                    if pipe.read_to_string(&mut text).is_ok() {
                        let _ = tx.send(Msg::Pasted(text));
                    }
                });
            }
            Err(e) => log::warn!("paste: {e}"),
        }
    }

    fn settings_pointer(&mut self, event: &PointerEvent) {
        let Some(w) = &mut self.settings else { return };
        let p = (event.position.0 as f32, event.position.1 as f32);
        let action = match event.kind {
            PointerEventKind::Enter { serial } => {
                self.enter_serial = serial;
                self.cursor = None;
                w.on_motion(p, &self.config, self.font.as_ref())
            }
            PointerEventKind::Leave { .. } => w.on_leave(),
            PointerEventKind::Motion { .. } => w.on_motion(p, &self.config, self.font.as_ref()),
            PointerEventKind::Press { button: BTN_LEFT, serial, .. } => {
                self.last_serial = serial;
                w.on_press(p, &mut self.config, self.font.as_ref())
            }
            _ => settings::Action::None,
        };
        let want = w.cursor();
        if self.cursor != Some(want) {
            if let Some(dev) = &self.shape_device {
                dev.set_shape(self.enter_serial, want);
            }
            self.cursor = Some(want);
        }
        self.settings_action(action);
    }

    /// Puts the selection, with what is drawn on it, on screen as a pinned image.
    fn pin(&mut self) -> Result<()> {
        let (image, w, h) = self.final_image().ok_or_else(|| anyhow!("nothing selected"))?;
        let (idx, sel) = self.selection.ok_or_else(|| anyhow!("nothing selected"))?;
        let s = &self.surfaces[idx];
        let scale = s.scale();
        let output = s.output.clone();
        // A logical size whose buffer holds the image whole; the rest of the
        // buffer, under a pixel, stays clear.
        let logical = ((w as f64 / scale).ceil() as i32, (h as f64 / scale).ceil() as i32);
        let pos = ((sel.x as f64 / scale).round() as i32, (sel.y as f64 / scale).round() as i32);
        let qh = &self.queue_handle;
        let surface = self.compositor.create_surface(qh);
        let viewport = self.viewporter.get_viewport(&surface, qh, NoEvents);
        let layer = self.new_shell(surface, Role::Pin, &output).ok_or_else(|| anyhow!("no shell for a pin"))?;
        layer.set_anchor(Anchor::TOP | Anchor::LEFT);
        layer.set_exclusive_zone(-1);
        layer.set_keyboard_interactivity(KeyboardInteractivity::OnDemand);
        let (bw, bh) = ((logical.0 as f64 * scale).round() as usize, (logical.1 as f64 * scale).round() as usize);
        let pool = SlotPool::new(bw * bh * 4, &self.shm)?;
        let pin = Pin { layer, viewport, pool, image, w: w as i32, h: h as i32, logical, scale, pos, zoom: 1.0, grab: None, wheel: 0.0, configured: false };
        pin.place();
        log::info!("pinned {w}x{h} at {pos:?}");
        self.pins.push(pin);
        Ok(())
    }

    fn pin_index(&self, surface: &WlSurface) -> Option<usize> {
        self.pins.iter().position(|p| p.layer.wl_surface() == surface)
    }

    /// Draws pin `i`: the image at its real pixel size and a thin light edge.
    fn draw_pin(&mut self, i: usize) {
        let Some(pin) = self.pins.get_mut(i) else { return };
        let (bw, bh) = ((pin.logical.0 as f64 * pin.scale).round() as i32, (pin.logical.1 as f64 * pin.scale).round() as i32);
        let Ok((buffer, data)) = pin.pool.create_buffer(bw, bh, bw * 4, wl_shm::Format::Argb8888) else { return };
        data.fill(0);
        let row = pin.w as usize * 4;
        for y in 0..pin.h.min(bh) as usize {
            let src = &pin.image[y * row..(y + 1) * row];
            let at = y * bw as usize * 4;
            data[at..at + row.min(bw as usize * 4)].copy_from_slice(&src[..row.min(bw as usize * 4)]);
        }
        let mut c = Canvas { data, width: bw, height: bh };
        let edge = (pin.scale as f32).max(1.0);
        c.outline(
            RectI { x: (edge / 2.0) as i32, y: (edge / 2.0) as i32, w: pin.w - edge as i32, h: pin.h - edge as i32 },
            edge,
            render::PIN_EDGE,
        );
        let surface = pin.layer.wl_surface();
        surface.damage_buffer(0, 0, bw, bh);
        if buffer.attach_to(surface).is_ok() {
            pin.layer.commit();
        }
    }

    fn close_pin(&mut self, i: usize) {
        if i < self.pins.len() {
            let pin = self.pins.remove(i);
            pin.viewport.destroy();
        }
    }

    fn pin_pointer(&mut self, i: usize, event: &PointerEvent) {
        match event.kind {
            PointerEventKind::Enter { serial } => {
                if let Some(dev) = &self.shape_device {
                    dev.set_shape(serial, Cursor::Move);
                }
                self.cursor = None;
            }
            PointerEventKind::Press { button: BTN_LEFT, serial, .. } => {
                self.last_serial = serial;
                // A window is moved by the desktop; a layer surface by its margins.
                if let Some(w) = self.pins[i].layer.window() {
                    if let Some(seat) = self.seat_state.seats().next() {
                        w.move_(&seat, serial);
                    }
                    return;
                }
                self.pins[i].grab = Some(event.position);
            }
            PointerEventKind::Press { button: BTN_RIGHT, .. } => self.close_pin(i),
            PointerEventKind::Release { button: BTN_LEFT, .. } => self.pins[i].grab = None,
            PointerEventKind::Motion { .. } => {
                let pin = &mut self.pins[i];
                if let Some(g) = pin.grab {
                    let d = ((event.position.0 - g.0).round() as i32, (event.position.1 - g.1).round() as i32);
                    if d != (0, 0) {
                        pin.pos = (pin.pos.0 + d.0, pin.pos.1 + d.1);
                        pin.place();
                    }
                }
            }
            PointerEventKind::Axis { vertical, .. } => {
                let pin = &mut self.pins[i];
                pin.wheel += vertical.absolute;
                if pin.wheel.abs() >= 10.0 {
                    let step = if pin.wheel < 0.0 { 1.1 } else { 1.0 / 1.1 };
                    pin.wheel = 0.0;
                    let zoom = (pin.zoom * step).clamp(0.2, 4.0);
                    // Back to exactly 100 % when it passes by, for sharp pixels.
                    pin.zoom = if (zoom - 1.0).abs() < 0.04 { 1.0 } else { zoom };
                    pin.place();
                }
            }
            _ => {}
        }
    }

    fn pin_key(&mut self, i: usize, event: &KeyEvent) {
        match event.keysym {
            Keysym::Escape => self.close_pin(i),
            Keysym::c | Keysym::C if self.modifiers.ctrl => {
                let pin = &self.pins[i];
                match capture::encode_png(&pin.image, pin.w as u32, pin.h as u32) {
                    Ok(png) => {
                        if let Err(e) = self.offer(&["image/png"], png) {
                            log::error!("copying a pin: {e:#}");
                        }
                    }
                    Err(e) => log::error!("copying a pin: {e:#}"),
                }
            }
            _ => {}
        }
    }

    /// Shows the countdown for `secs` seconds on `output`, then takes the
    /// picture again as the hotkey would.
    fn start_countdown(&mut self, output: WlOutput, scale: f64, secs: u32) {
        self.end_countdown();
        let qh = &self.queue_handle;
        let surface = self.compositor.create_surface(qh);
        let viewport = self.viewporter.get_viewport(&surface, qh, NoEvents);
        let Some(layer) = self.new_shell(surface, Role::Countdown, &output) else {
            // No badge without a layer shell; the picture still comes on time.
            if let Some(h) = &self.loop_handle {
                let _ = h.insert_source(Timer::from_duration(Duration::from_secs(secs as u64)), |_, _, _| {
                    std::thread::spawn(|| {
                        if let Err(e) = ipc::ask_running_instance(ipc::Start::Capture) {
                            log::error!("timed capture: {e:#}");
                        }
                    });
                    TimeoutAction::Drop
                });
            }
            return;
        };
        layer.set_anchor(Anchor::TOP);
        layer.set_margin(28, 0, 0, 0);
        layer.set_size(COUNTDOWN, COUNTDOWN);
        layer.set_exclusive_zone(-1);
        layer.set_keyboard_interactivity(KeyboardInteractivity::None);
        if let Ok(nothing) = Region::new(&self.compositor) {
            layer.wl_surface().set_input_region(Some(nothing.wl_region()));
        }
        layer.commit();
        let side = (COUNTDOWN as f64 * scale).ceil() as usize;
        let Ok(pool) = SlotPool::new(side * side * 4 * 2, &self.shm) else {
            log::error!("no memory for the countdown");
            return;
        };
        let timer = self.loop_handle.as_ref().and_then(|h| {
            h.insert_source(Timer::from_duration(Duration::from_secs(1)), |_, _, app| {
                let Some(cd) = &mut app.countdown else { return TimeoutAction::Drop };
                cd.left = cd.left.saturating_sub(1);
                if cd.left > 0 {
                    app.draw_countdown();
                    return TimeoutAction::ToDuration(Duration::from_secs(1));
                }
                // The badge goes first and the picture follows once it is
                // off the screen.
                if let Some(cd) = app.countdown.take() {
                    cd.viewport.destroy();
                }
                if let Some(h) = &app.loop_handle {
                    let _ = h.insert_source(Timer::from_duration(Duration::from_millis(250)), |_, _, _| {
                        std::thread::spawn(|| {
                            if let Err(e) = ipc::ask_running_instance(ipc::Start::Capture) {
                                log::error!("timed capture: {e:#}");
                            }
                        });
                        TimeoutAction::Drop
                    });
                }
                TimeoutAction::Drop
            })
            .ok()
        });
        log::info!("timer: picture in {secs} s");
        self.countdown = Some(Countdown { layer, viewport, pool, scale, left: secs, configured: false, timer });
    }

    fn end_countdown(&mut self) {
        if let Some(cd) = self.countdown.take() {
            if let (Some(t), Some(h)) = (cd.timer, &self.loop_handle) {
                h.remove(t);
            }
            cd.viewport.destroy();
        }
    }

    fn draw_countdown(&mut self) {
        let font = self.font.as_ref();
        let Some(cd) = &mut self.countdown else { return };
        if !cd.configured {
            return;
        }
        let side = (COUNTDOWN as f64 * cd.scale).ceil() as i32;
        let Ok((buffer, data)) = cd.pool.create_buffer(side, side, side * 4, wl_shm::Format::Argb8888) else { return };
        data.fill(0);
        let k = side as f32 / COUNTDOWN as f32;
        let mut c = Canvas { data, width: side, height: side };
        c.panel(RectI { x: 0, y: 0, w: side, h: side }, side as f32 / 2.0, k);
        if let Some(font) = font {
            let label = cd.left.to_string();
            let fpx = 28.0 * k;
            let w = render::text_width(font, fpx, &label);
            c.text(font, fpx, (side as f32 - w) / 2.0, side as f32 / 2.0 + fpx * 0.36, &label, theme().text);
        }
        let surface = cd.layer.wl_surface();
        cd.viewport.set_destination(COUNTDOWN as i32, COUNTDOWN as i32);
        surface.damage_buffer(0, 0, side, side);
        if buffer.attach_to(surface).is_ok() {
            cd.layer.commit();
        }
    }

    /// Closes the overlay and records the selected region of the live screen,
    /// as a video or as frames for a scroll capture.
    fn start_session(&mut self, mode: Mode) -> Result<()> {
        if self.rec.is_some() {
            return Ok(());
        }
        let screencast = self.screencast.clone();
        match mode {
            Mode::Video => {
                if let Err(missing) = record::plan() {
                    crate::notify(tr(Text::RecMissing), &missing);
                    return Ok(());
                }
            }
            Mode::Scroll => {
                if !record::frames_available() {
                    crate::notify(tr(Text::RecMissing), "GStreamer with the PipeWire plugin (gst-plugin-pipewire)");
                    return Ok(());
                }
            }
        }
        let (idx, sel) = self.selection.ok_or_else(|| anyhow!("nothing selected"))?;
        let s = &self.surfaces[idx];
        // The true scale: logical sizes are rounded, scales come in 120ths.
        let scale = (s.scale() * 120.0).round() / 120.0;
        let size = (s.shot.width as i32, s.shot.height as i32);
        let screen_logical = s.logical;
        let (lx, ly, lw, lh) = recording::logical_region(sel, scale, s.logical);
        let output = s.output.clone();
        let origin = self
            .output_state
            .info(&output)
            .map(|i| i.logical_position.unwrap_or(i.location))
            .unwrap_or((0, 0));
        let to_px = |v: i32| (v as f64 * scale).round() as i32;
        let region = RectI { x: to_px(lx), y: to_px(ly), w: to_px(lw), h: to_px(lh) };
        let indicator = self.new_indicator(output, size, screen_logical, region, mode)?;
        // Where sound can be recorded, a video waits for Record so the
        // switches can be set first; the panel takes Enter and Esc meanwhile.
        let ready = mode == Mode::Video && record::sound_available();
        // With the portal the keys wait for its dialog to be answered.
        if ready && screencast.is_some() {
            indicator.layer.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
            indicator.layer.commit();
        }
        let sound = record::Sound { system: self.config.record_system_sound, mic: self.config.record_microphone };
        let path = self.config.new_video_path();
        let video = recording::video_size(lw, lh, scale);

        // The frozen picture goes first, so the stream starts on the live screen.
        self.shared.recording.store(true, Ordering::SeqCst);
        self.close();
        // The pointer is drawn into a video (2), not into a scroll capture (1).
        let pointer = if mode == Mode::Video { 2 } else { 1 };
        let stream = match screencast {
            Some(screencast) => RecStream::Kwin(screencast.stream_region(
                origin.0 + lx,
                origin.1 + ly,
                lw as u32,
                lh as u32,
                scale,
                pointer,
                &self.queue_handle,
                StreamData,
            )),
            None => {
                let tx = self.tx.clone().ok_or_else(|| anyhow!("no channel"))?;
                let token = Some(self.config.screencast_token.clone());
                RecStream::Portal {
                    _handle: crate::portal_cast::open(mode == Mode::Video, token, tx),
                    origin,
                    logical: screen_logical,
                    pixels: (size.0 as u32, size.1 as u32),
                    region,
                }
            }
        };
        log::info!(
            "{mode:?}: {lw}x{lh} at {},{} (scale {scale}, {}x{} pixels) to {}",
            origin.0 + lx,
            origin.1 + ly,
            video.0,
            video.1,
            path.display()
        );
        self.rec = Some(Rec {
            mode,
            stream,
            job: None,
            started: None,
            indicator: Some(indicator),
            video,
            path,
            timer: None,
            stopping: false,
            stitch: Arc::new(Mutex::new(None)),
            scroll: (0, false, false),
            full_noted: false,
            busy: false,
            copy_png: None,
            apps: self.send_targets_for(mode.mime()),
            send: None,
            ready,
            node: None,
            sound,
        });
        Ok(())
    }

    /// A transparent surface over the output for the frame and the panel; it
    /// takes clicks only on the panel.
    fn new_indicator(
        &self,
        output: WlOutput,
        size: (i32, i32),
        logical: (i32, i32),
        region: RectI,
        mode: Mode,
    ) -> Result<Indicator> {
        let qh = &self.queue_handle;
        let surface = self.compositor.create_surface(qh);
        let viewport = self.viewporter.get_viewport(&surface, qh, NoEvents);
        let layer = self.new_shell(surface, Role::Recording, &output).ok_or_else(|| anyhow!("no shell for the panel"))?;
        let window = layer.is_window();
        layer.set_anchor(Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT);
        layer.set_exclusive_zone(-1);
        layer.set_keyboard_interactivity(KeyboardInteractivity::None);
        layer.set_size(0, 0);
        if !window {
            let nothing = Region::new(&self.compositor)?;
            layer.wl_surface().set_input_region(Some(nothing.wl_region()));
        }
        layer.commit();
        // A window holds only the panel, but it may grow to the screen's width.
        let pool = SlotPool::new((size.0 * size.1 * 4) as usize / if window { 4 } else { 1 }, &self.shm)?;
        Ok(Indicator {
            output,
            layer,
            viewport,
            pool: Some(pool),
            size,
            logical,
            region,
            configured: false,
            frame_pending: false,
            dirty: false,
            drawn_once: false,
            hover: None,
            mode,
            input_rects: None,
        })
    }

    fn on_stream(&mut self, stream: &ZkdeScreencastStreamUnstableV1, event: zkde_screencast_stream_unstable_v1::Event) {
        use zkde_screencast_stream_unstable_v1::Event;
        let Some(rec) = &mut self.rec else { return };
        if !matches!(&rec.stream, RecStream::Kwin(s) if s == stream) {
            return;
        }
        match event {
            Event::Created { node } => {
                log::info!("screencast node {node}");
                rec.node = Some(record::Source::node(node));
                if rec.ready {
                    self.draw_indicator();
                } else {
                    self.rec_begin();
                }
            }
            Event::Failed { error } => {
                log::error!("screencast failed: {error}");
                crate::notify(tr(Text::RecFailed), &error);
                self.end_recording();
            }
            Event::Closed => {
                log::info!("the compositor ended the screencast");
                self.stop_recording(false);
            }
            _ => {}
        }
    }

    /// The screen-sharing dialog answered.
    fn on_portal(&mut self, result: std::result::Result<crate::portal_cast::Stream, crate::portal_cast::Failure>) {
        use crate::portal_cast::Failure;
        let Some(rec) = &mut self.rec else { return };
        let RecStream::Portal { origin, logical, pixels, region, .. } = &rec.stream else { return };
        let stream = match result {
            Ok(stream) => stream,
            Err(Failure::Cancelled) => {
                log::info!("the screen-sharing dialog was closed");
                self.end_recording();
                return;
            }
            Err(Failure::Error(e)) => {
                crate::notify(tr(Text::RecFailed), &e);
                self.end_recording();
                return;
            }
        };
        let crop = crate::portal_cast::is_screen(&stream, *origin, *logical)
            .then(|| crate::portal_cast::crop(*pixels, (region.x, region.y, region.w, region.h)))
            .flatten();
        let Some(crop) = crop else {
            log::warn!("the portal shared another screen: {:?} {:?}", stream.position, stream.size);
            crate::notify(tr(Text::RecFailed), tr(Text::PortalOtherScreen));
            self.end_recording();
            return;
        };
        rec.node = Some(record::Source { node: stream.node, fd: Some(Arc::new(stream.fd)), crop: Some(crop) });
        let ready = rec.ready;
        if let (true, Some(ind)) = (ready, &rec.indicator) {
            ind.layer.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
            ind.layer.commit();
        }
        if let Some(token) = stream.token {
            self.config.screencast_token = token;
            self.save_config();
        }
        if ready {
            self.draw_indicator();
        } else {
            self.rec_begin();
        }
    }

    /// Starts writing the stream: the video or the frames of a scroll capture.
    fn rec_begin(&mut self) {
        let Some(rec) = &mut self.rec else { return };
        let (Some(node), Some(tx)) = (rec.node.clone(), self.tx.clone()) else { return };
        if rec.job.is_some() {
            return;
        }
        let started = match rec.mode {
            Mode::Video => {
                log::info!("sound: {:?}", rec.sound);
                record::start(&node, rec.video.0, rec.video.1, 30, rec.sound, rec.path.clone(), tx)
            }
            Mode::Scroll => start_frames(&node, rec.video, Arc::clone(&rec.stitch), tx),
        };
        match started {
            Ok(job) => {
                let video = rec.mode == Mode::Video;
                rec.job = Some(job);
                rec.started = Some(Instant::now());
                // Without a layer shell (GNOME) the panel is a window the
                // desktop places itself, mostly right inside the area: it
                // would be in the video. It goes; the nexshot key stops.
                if video && rec.indicator.as_ref().is_some_and(|i| i.layer.is_window()) {
                    if let Some(ind) = rec.indicator.take() {
                        ind.destroy();
                    }
                    crate::notify(tr(Text::RecRunning), tr(Text::RecStopWithKey));
                    return;
                }
                if video {
                    self.start_timer();
                }
                self.draw_indicator();
            }
            Err(e) => {
                log::error!("cannot record: {e}");
                crate::notify(tr(Text::RecFailed), &e);
                self.end_recording();
            }
        }
    }

    /// Record in the waiting panel: the video starts, now or once the stream is there.
    fn rec_record(&mut self) {
        let Some(rec) = &mut self.rec else { return };
        if !rec.ready {
            return;
        }
        rec.ready = false;
        if let Some(ind) = &mut rec.indicator {
            ind.hover = None;
            ind.layer.set_keyboard_interactivity(KeyboardInteractivity::None);
            ind.layer.commit();
        }
        if rec.node.is_some() {
            self.rec_begin();
        } else {
            self.draw_indicator();
        }
    }

    /// A sound switch in the waiting panel; the choice is kept for next time.
    fn rec_toggle(&mut self, button: RecButton) {
        let Some(rec) = &mut self.rec else { return };
        if !rec.ready {
            return;
        }
        match button {
            RecButton::SoundSystem => rec.sound.system = !rec.sound.system,
            RecButton::SoundMic => rec.sound.mic = !rec.sound.mic,
            _ => return,
        }
        self.config.record_system_sound = rec.sound.system;
        self.config.record_microphone = rec.sound.mic;
        self.save_config();
        self.draw_indicator();
    }

    /// Redraws the clock just after each full second.
    fn start_timer(&mut self) {
        let Some(handle) = &self.loop_handle else { return };
        let next = |app: &App| {
            let elapsed = app.rec.as_ref().and_then(|r| r.started).map(|t| t.elapsed()).unwrap_or_default();
            Duration::from_millis(1000 - (elapsed.as_millis() % 1000) as u64 + 5)
        };
        let first = next(self);
        let token = handle
            .insert_source(Timer::from_duration(first), move |_, _, app| {
                app.draw_indicator();
                TimeoutAction::ToDuration(next(app))
            })
            .ok();
        if let Some(rec) = &mut self.rec {
            rec.timer = token;
        }
    }

    fn draw_indicator(&mut self) {
        let qh = self.queue_handle.clone();
        let font = self.font.as_ref();
        let Some(rec) = &mut self.rec else { return };
        let ready = rec.ready.then_some(rec.sound);
        let status = match rec.mode {
            Mode::Video if rec.ready => Status::Ready,
            Mode::Video => Status::Clock(rec.started.map(|t| t.elapsed())),
            Mode::Scroll => Status::Scroll { rows: rec.scroll.0, moved: rec.scroll.1, lost: rec.scroll.2 },
        };
        let send_view = rec.send.as_ref().map(RecSend::view);
        let busy = rec.busy || send_view.as_ref().is_some_and(|v| v.busy);
        let apps = &rec.apps;
        let Some(ind) = &mut rec.indicator else { return };
        if !ind.configured {
            return;
        }
        if ind.frame_pending {
            ind.dirty = true;
            return;
        }
        let scale = ind.scale();
        let panel = recording::panel_layout(ind.mode, ind.size, ind.region, scale, font, apps, send_view.as_ref(), ready);
        // A window holds just the panel; the frame cannot be shown there.
        let window = ind.layer.is_window();
        let (panel, region, (w, h)) = if window {
            let r = panel.bounds();
            let off_canvas = RectI { x: -1000, y: -1000, w: 1, h: 1 };
            (panel.moved((-r.x, -r.y)), off_canvas, (r.w, r.h))
        } else {
            (panel, ind.region, ind.size)
        };
        if window {
            let logical = ((w as f32 / scale).ceil() as i32, (h as f32 / scale).ceil() as i32);
            if ind.logical != logical {
                ind.logical = logical;
                ind.layer.set_size(logical.0 as u32, logical.1 as u32);
                ind.viewport.set_destination(logical.0, logical.1);
            }
        }
        let Some(pool) = ind.pool.as_mut() else { return };
        let Ok((buffer, data)) = pool.create_buffer(w, h, w * 4, wl_shm::Format::Argb8888) else {
            log::error!("out of buffer memory");
            return;
        };
        data.fill(0);
        let mut c = Canvas { data, width: w, height: h };
        recording::draw(&mut c, ind.mode, region, &panel, scale, font, &status, ind.hover, busy, send_view.as_ref(), ready, &self.nex_icons);
        let surface = ind.layer.wl_surface();
        let input_rects = Some((panel.rect, panel.list.as_ref().map(|l| l.rect)));
        if window {
            surface.damage_buffer(0, 0, w, h);
        } else if ind.drawn_once && panel.list.is_none() && ind.input_rects == input_rects {
            let d = recording::panel_damage(&panel, scale, ind.size);
            surface.damage_buffer(d.x, d.y, d.w, d.h);
        } else {
            surface.damage_buffer(0, 0, w, h);
            ind.drawn_once = true;
        }
        if !window && ind.input_rects != input_rects {
            if let Ok(input) = Region::new(&self.compositor) {
                for r in [Some(panel.rect), panel.list.as_ref().map(|l| l.rect)].into_iter().flatten() {
                    let (x0, y0) = ((r.x as f32 / scale).floor() as i32, (r.y as f32 / scale).floor() as i32);
                    let (x1, y1) = (((r.x + r.w) as f32 / scale).ceil() as i32, ((r.y + r.h) as f32 / scale).ceil() as i32);
                    input.add(x0, y0, x1 - x0, y1 - y0);
                }
                surface.set_input_region(Some(input.wl_region()));
                ind.input_rects = input_rects;
            }
        }
        surface.frame(&qh, FrameCallbackData(surface.clone()));
        if buffer.attach_to(surface).is_err() {
            log::error!("cannot attach buffer");
            return;
        }
        ind.layer.commit();
        ind.frame_pending = true;
        ind.dirty = false;
    }

    fn indicator_pointer(&mut self, event: &PointerEvent) {
        let font = self.font.as_ref();
        let Some(rec) = self.rec.as_mut() else { return };
        let send_view = rec.send.as_ref().map(RecSend::view);
        let Some(ind) = rec.indicator.as_mut() else { return };
        let k = ind.scale();
        let mut p = ((event.position.0 as f32 * k).round() as i32, (event.position.1 as f32 * k).round() as i32);
        let ready = rec.ready.then_some(rec.sound);
        let panel = recording::panel_layout(ind.mode, ind.size, ind.region, k, font, &rec.apps, send_view.as_ref(), ready);
        if ind.layer.is_window() {
            // The window shows the panel at its top left corner.
            let r = panel.bounds();
            p = (p.0 + r.x, p.1 + r.y);
        }
        let mut hit = panel.hit(p);
        let mut pressed = None;
        let mut wheel = 0.0;
        match event.kind {
            PointerEventKind::Enter { serial } => {
                self.enter_serial = serial;
                if let Some(dev) = &self.shape_device {
                    dev.set_shape(serial, Cursor::Default);
                }
                self.cursor = None;
            }
            PointerEventKind::Leave { .. } => hit = None,
            PointerEventKind::Press { button: BTN_LEFT, serial, .. } => {
                self.last_serial = serial;
                pressed = hit;
                // The panel window moves where it is not a button.
                if let (None, Some(w)) = (hit, ind.layer.window()) {
                    if let Some(seat) = self.seat_state.seats().next() {
                        w.move_(&seat, serial);
                    }
                }
            }
            PointerEventKind::Axis { vertical, .. } => wheel = vertical.absolute,
            _ => {}
        }
        let changed = ind.hover != hit;
        ind.hover = hit;
        match pressed {
            Some(RecButton::Record) => self.rec_record(),
            Some(b @ (RecButton::SoundSystem | RecButton::SoundMic)) => self.rec_toggle(b),
            Some(RecButton::Stop) => self.stop_recording(false),
            Some(RecButton::Discard) => self.stop_recording(true),
            Some(b @ (RecButton::Copy | RecButton::Save | RecButton::SaveAs)) => self.scroll_finish(b),
            Some(RecButton::App(t)) => self.rec_send_start(t),
            Some(RecButton::SendNow) => self.rec_send_now(),
            Some(RecButton::Back) => self.rec_send_back(),
            Some(RecButton::Drawer(n)) => {
                if let Some(p) = self.rec.as_mut().and_then(|r| r.send.as_mut()).and_then(|s| s.picker.as_mut()) {
                    p.choose(n);
                }
                self.draw_indicator();
            }
            None if wheel != 0.0 => {
                self.drawer_wheel(wheel);
            }
            Some(RecButton::Field) | None if changed => self.draw_indicator(),
            Some(RecButton::Field) | None => {}
        }
    }

    /// The mouse wheel goes through the list of drawers, where one is open.
    /// Says whether it did.
    fn drawer_wheel(&mut self, by: f64) -> bool {
        let on_panel = self.rec.as_ref().is_some_and(|r| r.send.is_some());
        let (picker, text) = if on_panel {
            match self.rec.as_mut().and_then(|r| r.send.as_mut()) {
                Some(RecSend { picker: Some(p), text, stage: RecStage::Typing, .. }) => (p, text),
                _ => return false,
            }
        } else {
            match &mut self.send {
                Some(Sending { picker: Some(p), text, stage: Stage::Field(_), .. }) => (p, text),
                _ => return false,
            }
        };
        self.wheel += by;
        if self.wheel.abs() >= 10.0 {
            picker.step(self.wheel > 0.0, text);
            self.wheel = 0.0;
            if on_panel { self.draw_indicator() } else { self.changed = true }
        }
        true
    }

    /// Ends the recording; the file is reported when it is written. The frame
    /// and panel go at once.
    fn stop_recording(&mut self, discard: bool) {
        let Some(rec) = &mut self.rec else { return };
        if rec.send.is_some() {
            // The title field is open; the nexshot key does not cut it short.
            return;
        }
        if rec.mode == Mode::Scroll {
            // The nexshot key copies a scroll capture (saves it in the
            // development aid NEXSHOT_DEMO=scroll-save).
            let save = std::env::var("NEXSHOT_DEMO").as_deref() == Ok("scroll-save");
            if discard {
                self.end_recording()
            } else {
                self.scroll_finish(if save { RecButton::Save } else { RecButton::Copy })
            }
            return;
        }
        let Some(job) = &rec.job else {
            // Nothing is being written yet.
            self.end_recording();
            return;
        };
        if !rec.stopping {
            rec.stopping = true;
            if discard { job.cancel() } else { job.stop() }
        }
        if let (Some(t), Some(handle)) = (rec.timer.take(), &self.loop_handle) {
            handle.remove(t);
        }
        if let Some(ind) = rec.indicator.take() {
            ind.destroy();
        }
    }

    /// Copy, Save or Save as for a scroll capture. The PNG is made on another
    /// thread; the capture goes on until the result is written.
    fn scroll_finish(&mut self, action: RecButton) {
        let Some(rec) = &mut self.rec else { return };
        if rec.busy {
            return;
        }
        let snapshot = rec.stitch.lock().unwrap().as_ref().map(|s| s.finish());
        let Some((px, w, h)) = snapshot else { return };
        let Some(tx) = self.tx.clone() else { return };
        rec.busy = true;
        log::info!("scroll capture: {action:?}, {w}x{h}");
        if action == RecButton::Copy {
            // Only a client with keyboard focus may set the clipboard.
            if let Some(ind) = &rec.indicator {
                ind.layer.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
                ind.layer.commit();
            }
        }
        let dir = self.config.screenshot_dir();
        let name = self.config.file_name_now();
        std::thread::spawn(move || {
            let png = capture::encode_png(&px, w, h).map_err(|e| format!("{e:#}"));
            let msg = match action {
                RecButton::SaveAs => Msg::ScrollSavedAs(png.and_then(|png| {
                    let Some(mut path) = ask_save_path(dir, name)? else { return Ok(None) };
                    if path.extension().is_none() {
                        path.set_extension("png");
                    }
                    std::fs::write(&path, png).map_err(|e| format!("{}: {e}", path.display()))?;
                    Ok(Some(path))
                })),
                _ => Msg::ScrollPng(action, png),
            };
            let _ = tx.send(msg);
        });
        self.draw_indicator();
    }

    fn scroll_png(&mut self, action: RecButton, png: std::result::Result<Vec<u8>, String>) {
        let Some(rec) = &mut self.rec else { return };
        match (action, png) {
            (RecButton::Copy, Ok(png)) => {
                rec.copy_png = Some(png);
                self.try_scroll_copy(false);
                // Should focus not come, offer it anyway.
                if let Some(handle) = &self.loop_handle {
                    let _ = handle.insert_source(Timer::from_duration(Duration::from_millis(800)), |_, _, app| {
                        app.try_scroll_copy(true);
                        TimeoutAction::Drop
                    });
                }
            }
            (RecButton::SendNow, Ok(png)) => {
                let name = self.config.file_name_now();
                self.rec_upload(name, "image/png", move || Ok(png));
            }
            (_, Ok(png)) => {
                let path = self.config.new_screenshot_path();
                let written = path
                    .parent()
                    .map_or(Ok(()), std::fs::create_dir_all)
                    .and_then(|_| std::fs::write(&path, png));
                match written {
                    Ok(()) => {
                        log::info!("saved {}", path.display());
                        crate::notify(tr(Text::Saved), &path.display().to_string());
                        self.end_recording();
                    }
                    Err(e) => self.scroll_failed(&format!("{}: {e}", path.display())),
                }
            }
            (_, Err(e)) => self.scroll_failed(&e),
        }
    }

    /// Puts the waiting PNG on the clipboard once the panel has keyboard
    /// focus, or regardless if `force`.
    fn try_scroll_copy(&mut self, force: bool) {
        let focused = self.kb_focus.as_ref().is_some_and(|f| self.is_indicator(f));
        if !focused && !force {
            return;
        }
        let Some(png) = self.rec.as_mut().and_then(|r| r.copy_png.take()) else { return };
        let rows = self.rec.as_ref().map(|r| r.scroll.0).unwrap_or(0);
        match self.offer(&["image/png"], png) {
            Ok(()) => {
                log::info!("scroll capture copied ({rows} rows, focus {focused})");
                crate::notify(tr(Text::ScrollCopied), &format!("{rows} px"));
                self.end_recording();
            }
            Err(e) => self.scroll_failed(&format!("{e:#}")),
        }
    }

    fn scroll_saved_as(&mut self, result: std::result::Result<Option<PathBuf>, String>) {
        match result {
            Ok(Some(path)) => {
                log::info!("saved {}", path.display());
                crate::notify(tr(Text::Saved), &path.display().to_string());
                self.end_recording();
            }
            Ok(None) => {
                // Cancelled: carry on scrolling.
                if let Some(rec) = &mut self.rec {
                    rec.busy = false;
                }
                self.draw_indicator();
            }
            Err(e) => self.scroll_failed(&e),
        }
    }

    fn scroll_failed(&mut self, e: &str) {
        log::error!("scroll capture: {e}");
        crate::notify(tr(Text::ActionFailed), e);
        if let Some(rec) = &mut self.rec {
            rec.busy = false;
            if let Some(send) = &mut rec.send {
                send.stage = RecStage::Typing;
            }
        }
        self.draw_indicator();
    }

    fn recording_done(&mut self, result: std::result::Result<Option<PathBuf>, String>) {
        // A video on its way to a nex app: keep the panel, send once asked.
        if let (Some(send), Ok(Some(path))) = (self.rec.as_mut().and_then(|r| r.send.as_mut()), &result) {
            log::info!("saved {}", path.display());
            send.file = Some(path.clone());
            if send.stage == RecStage::Waiting {
                self.rec_upload_video();
            }
            self.draw_indicator();
            return;
        }
        self.end_recording();
        match result {
            Ok(Some(path)) => {
                log::info!("saved {}", path.display());
                crate::notify(tr(Text::RecSaved), &path.display().to_string());
            }
            Ok(None) => log::info!("recording discarded"),
            Err(e) => {
                log::error!("recording failed: {e}");
                crate::notify(tr(Text::RecFailed), &e);
            }
        }
    }

    /// Takes everything of a recording away.
    fn end_recording(&mut self) {
        let Some(mut rec) = self.rec.take() else { return };
        if let (Some(t), Some(handle)) = (rec.timer.take(), &self.loop_handle) {
            handle.remove(t);
        }
        if let Some(ind) = rec.indicator.take() {
            ind.destroy();
        }
        if let Some(job) = &rec.job {
            if !rec.stopping {
                job.stop();
            }
        }
        rec.stream.close();
        self.shared.recording.store(false, Ordering::SeqCst);
    }

    /// An app button of the panel: the title field opens. A video stops
    /// recording here; it is still written to the recordings folder.
    fn rec_send_start(&mut self, target: Target) {
        let Some(rec) = &mut self.rec else { return };
        if rec.busy || rec.send.is_some() {
            return;
        }
        if rec.mode == Mode::Video {
            let Some(job) = &rec.job else {
                // Nothing recorded yet.
                self.end_recording();
                return;
            };
            if !rec.stopping {
                rec.stopping = true;
                job.stop();
            }
            if let (Some(t), Some(handle)) = (rec.timer.take(), &self.loop_handle) {
                handle.remove(t);
            }
        }
        let picker = (target == Target::Trans).then(Picker::new);
        let fetch = picker.is_some();
        rec.send = Some(RecSend { target, text: String::new(), stage: RecStage::Typing, file: None, picker, place: None });
        // Typing needs the keyboard.
        if let Some(ind) = &mut rec.indicator {
            ind.hover = None;
            ind.layer.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
            ind.layer.commit();
        }
        if fetch {
            self.fetch_drawers();
        }
        self.draw_indicator();
    }

    /// Enter in the title field.
    fn rec_send_now(&mut self) {
        let Some(rec) = &mut self.rec else { return };
        let Some(send) = &mut rec.send else { return };
        if send.stage != RecStage::Typing {
            return;
        }
        // The choice holds from here on, also while a video is still written.
        send.place = send.picker.as_ref().and_then(|p| p.place(&send.text));
        if send.picker.is_some() && send.place.is_none() {
            return;
        }
        match rec.mode {
            Mode::Scroll => {
                // Nothing joined yet: nothing to send.
                if rec.stitch.lock().unwrap().is_none() {
                    return;
                }
                send.stage = RecStage::Busy;
                self.scroll_finish(RecButton::SendNow);
            }
            Mode::Video if send.file.is_some() => self.rec_upload_video(),
            Mode::Video => {
                send.stage = RecStage::Waiting;
                self.draw_indicator();
            }
        }
    }

    /// Back out of the title field: scrolling goes on; a video stays in the
    /// recordings folder unsent.
    fn rec_send_back(&mut self) {
        let Some(rec) = &mut self.rec else { return };
        if rec.send.as_ref().is_none_or(|s| s.stage == RecStage::Busy) {
            return;
        }
        let send = rec.send.take();
        match rec.mode {
            Mode::Scroll => {
                if let Some(ind) = &rec.indicator {
                    ind.layer.set_keyboard_interactivity(KeyboardInteractivity::None);
                    ind.layer.commit();
                }
                self.draw_indicator();
            }
            Mode::Video => match send.and_then(|s| s.file) {
                Some(path) => {
                    self.end_recording();
                    crate::notify(tr(Text::RecSaved), &path.display().to_string());
                }
                None => {
                    // Still being written: recording_done reports it.
                    if let Some(ind) = rec.indicator.take() {
                        ind.destroy();
                    }
                }
            },
        }
    }

    /// Sends the written video.
    fn rec_upload_video(&mut self) {
        let Some(path) = self.rec.as_ref().and_then(|r| r.send.as_ref()).and_then(|s| s.file.clone()) else { return };
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "video.mp4".into());
        let mime = if path.extension().is_some_and(|e| e == "ts") { "video/mp2t" } else { "video/mp4" };
        self.rec_upload(name, mime, move || std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display())));
    }

    /// Hands the result to the app on another thread; `sent` gets the answer.
    fn rec_upload(
        &mut self,
        name: String,
        mime: &'static str,
        bytes: impl FnOnce() -> std::result::Result<Vec<u8>, String> + Send + 'static,
    ) {
        let Some(rec) = &mut self.rec else { return };
        let Some(send) = &mut rec.send else { return };
        let Some(tx) = self.tx.clone() else { return };
        let target = send.target;
        let Some(key) = self.keys.get(&target).cloned() else { return };
        let label = send.text.clone();
        let place = send.place.clone();
        send.stage = RecStage::Busy;
        let url = self.config.nexapps.url(target).to_string();
        let days = self.config.nexapps.nextrans_days;
        log::info!("sending {name} to {}", target.id());
        std::thread::spawn(move || {
            let result = bytes().and_then(|bytes| {
                let file = crate::nexapps::Payload { bytes, name, mime };
                crate::nexapps::send(target, &url, &key, &file, &label, place.as_ref(), days).map_err(|p| p.text(target))
            });
            let _ = tx.send(Msg::Sent(target, result));
        });
        self.draw_indicator();
    }

    /// The app answered a recording sent from the panel.
    fn rec_sent(&mut self, target: Target, result: std::result::Result<crate::nexapps::Sent, String>) {
        match result {
            Ok(sent) => {
                log::info!("sent to {}", target.id());
                self.announce_sent(target, &sent, true);
                self.end_recording();
            }
            Err(e) => {
                log::error!("sending to {} failed: {e}", target.id());
                crate::notify(&tr(Text::SendFailed).replace("{}", target.id()), &e);
                if let Some(rec) = &mut self.rec {
                    rec.busy = false;
                    if let Some(send) = &mut rec.send {
                        send.stage = RecStage::Typing;
                        if send.picker.is_some() {
                            // The drawer may be gone.
                            self.fetch_drawers();
                        }
                    }
                }
                self.draw_indicator();
            }
        }
    }

    /// Keys on the panel: Enter and Esc while a video waits, typing into the title field.
    fn rec_key(&mut self, event: &KeyEvent) {
        if self.rec.as_ref().is_some_and(|r| r.ready) {
            match event.keysym {
                Keysym::Escape => self.stop_recording(true),
                Keysym::Return | Keysym::KP_Enter => self.rec_record(),
                _ => {}
            }
            return;
        }
        let ctrl = self.modifiers.ctrl;
        let Some(send) = self.rec.as_mut().and_then(|r| r.send.as_mut()) else { return };
        if send.stage != RecStage::Typing {
            return;
        }
        match event.keysym {
            Keysym::Escape => return self.rec_send_back(),
            Keysym::Return | Keysym::KP_Enter => return self.rec_send_now(),
            k @ (Keysym::Up | Keysym::Down) => {
                if let Some(p) = &mut send.picker {
                    p.step(k == Keysym::Down, &send.text);
                }
                return self.draw_indicator();
            }
            Keysym::BackSpace if ctrl => {
                let kept = send.text.trim_end().rfind(' ').map(|i| i + 1).unwrap_or(0);
                send.text.truncate(kept);
            }
            Keysym::BackSpace => {
                send.text.pop();
            }
            _ if ctrl => return,
            _ => match &event.utf8 {
                Some(typed) => send.text.extend(typed.chars().filter(|c| !c.is_control())),
                None => return,
            },
        }
        if let Some(p) = &mut send.picker {
            p.typed(&send.text);
        }
        self.draw_indicator();
    }

    fn is_indicator(&self, surface: &WlSurface) -> bool {
        self.rec.as_ref().and_then(|r| r.indicator.as_ref()).is_some_and(|i| i.layer.wl_surface() == surface)
    }

    /// Whether the select tool would pick something at `p`.
    fn shape_under(&self, idx: usize, p: (i32, i32)) -> bool {
        let q = (p.0 as f32, p.1 as f32);
        let s = &self.surfaces[idx];
        let on_handle = self
            .chosen
            .and_then(|i| self.shapes.get(i))
            .is_some_and(|sh| sh.handles().iter().any(|(_, h)| (h.0 - q.0).hypot(h.1 - q.1) <= s.px(9.0)));
        on_handle || annotate::shape_at(&self.shapes, q, s.px(5.0), self.font.as_ref()).is_some()
    }

    /// Delete on a chosen shape; a badge takes the later numbers down with it.
    fn delete_chosen(&mut self) {
        let Some(i) = self.chosen.take().filter(|&i| i < self.shapes.len()) else { return };
        self.remember();
        if matches!(self.shapes[i], Shape::Number { .. }) {
            annotate::remove_number(&mut self.shapes, i);
        } else {
            self.shapes.remove(i);
        }
    }

    /// Back to the shapes before the last change. A stroke that was dropped
    /// again (a click without a drag, an empty text) left a step that changed
    /// nothing; it is passed over.
    fn undo(&mut self) {
        self.finish_editing();
        self.chosen = None;
        while let Some(before) = self.history.pop() {
            if before != self.shapes {
                self.redo.push(std::mem::replace(&mut self.shapes, before));
                break;
            }
        }
    }

    fn redo(&mut self) {
        self.chosen = None;
        if let Some(after) = self.redo.pop() {
            self.history.push(std::mem::replace(&mut self.shapes, after));
        }
    }

    /// Remembers the shapes as they are, before a change.
    fn remember(&mut self) {
        self.history.push(self.shapes.clone());
        self.redo.clear();
    }

    fn add_shape(&mut self, shape: Shape) {
        self.remember();
        self.shapes.push(shape);
    }

    fn finish_editing(&mut self) {
        if let Some(i) = self.editing.take() {
            if self.shapes.get(i).is_some_and(|s| s.is_empty()) {
                self.shapes.remove(i);
            }
            self.changed = true;
        }
    }

    /// Starts a shape with the current tool at `p`.
    fn begin_shape(&mut self, idx: usize, p: (i32, i32)) {
        let s = &self.surfaces[idx];
        let sz = SIZES[self.size];
        let color = COLORS[self.color];
        let p = (p.0 as f32, p.1 as f32);
        let shape = match self.tool {
            Tool::Select => return,
            Tool::Arrow => Shape::Arrow { from: p, to: p, color, width: s.px(sz[0]) },
            Tool::Rect => Shape::Rect { a: p, b: p, color, width: s.px(sz[0]), fill: self.fill },
            Tool::Line => Shape::Line { from: p, to: p, color, width: s.px(sz[0]) },
            Tool::Ellipse => Shape::Ellipse { a: p, b: p, color, width: s.px(sz[0]), fill: self.fill },
            Tool::Blur => Shape::Blur { a: p, b: p, radius: s.px(sz[4]) },
            Tool::Spotlight => Shape::Spotlight { a: p, b: p },
            Tool::Magnify => Shape::Magnify { src: p, at: p, radius: s.px(sz[3]) * annotate::LENS, color, width: s.px(sz[0]) },
            Tool::Pen => Shape::Pen { points: vec![p], color, width: s.px(sz[0]) },
            Tool::Marker => Shape::Marker { points: vec![p], color, width: s.px(sz[1]) },
            Tool::Pixelate => Shape::Pixelate { a: p, b: p, block: s.px(sz[4]) },
            Tool::Number => {
                // A click on a badge takes it away, the later ones move down;
                // elsewhere the next number goes down.
                let radius = s.px(sz[3]);
                if let Some(i) = annotate::number_at(&self.shapes, p) {
                    self.remember();
                    annotate::remove_number(&mut self.shapes, i);
                    self.chosen = None;
                } else {
                    let n = annotate::next_number(&self.shapes);
                    self.add_shape(Shape::Number { center: p, n, color, radius });
                }
                return;
            }
            Tool::Text => {
                let size = s.px(sz[2]);
                self.add_shape(Shape::Text { pos: (p.0, p.1 - size * 0.6), text: String::new(), color, size, fill: self.fill });
                self.editing = Some(self.shapes.len() - 1);
                return;
            }
        };
        self.add_shape(shape);
        self.drag = Drag::Draw;
    }

    fn on_press(&mut self, idx: usize, p: (i32, i32)) {
        if self.ocr_running {
            return;
        }
        self.changed = true;
        if let Some(item) = self.hit_bar(idx, p) {
            self.act(item);
            return;
        }
        if self.over_bar_panel(idx, p) {
            return;
        }
        if let (Some(t), Some((sidx, sel))) = (&mut self.text, self.selection) {
            if sidx == idx && sel.contains(p.0, p.1) {
                let slack = self.surfaces[idx].px(3.0);
                match t.word_near(p, slack) {
                    Some((i, on_word)) => {
                        t.anchor = Some(i);
                        t.end = Some(i);
                        self.drag = Drag::Words { on_word, moved: false };
                    }
                    None => {
                        t.anchor = None;
                        t.end = None;
                    }
                }
                return;
            }
            // Outside the selection text mode ends and a new selection begins.
            self.text = None;
        }
        let had_editing = self.editing.is_some();
        self.finish_editing();
        // The select tool picks drawn shapes first: a handle of the chosen
        // one, else the topmost shape under the pointer.
        if self.tool == Tool::Select && self.selection.is_some_and(|(i, _)| i == idx) {
            let q = (p.0 as f32, p.1 as f32);
            let grip = self.surfaces[idx].px(9.0);
            let handle = self
                .chosen
                .and_then(|i| self.shapes.get(i))
                .and_then(|s| s.handles().into_iter().find(|(_, h)| (h.0 - q.0).hypot(h.1 - q.1) <= grip))
                .map(|(h, _)| h);
            if let Some(handle) = handle {
                self.remember();
                self.drag = Drag::ShapeHandle { handle };
                return;
            }
            let slack = self.surfaces[idx].px(5.0);
            if let Some(i) = annotate::shape_at(&self.shapes, q, slack, self.font.as_ref()) {
                self.chosen = Some(i);
                self.remember();
                self.drag_orig = Some(self.shapes[i].clone());
                self.drag = Drag::ShapeMove { grab: p };
                return;
            }
            self.chosen = None;
        }
        if let Some((sidx, sel)) = self.selection.filter(|(i, _)| *i == idx) {
            if self.send.is_none() {
                let reach = self.surfaces[idx].px(9.0) as i32;
                if let Some((left, right, top, bottom)) = grip_at(sel, p, reach) {
                    self.drag = Drag::Resize { left, right, top, bottom, orig: sel };
                    return;
                }
            }
            let _ = sidx;
        }
        if let Some((sidx, sel)) = self.selection {
            if self.tool.draws() {
                if sidx == idx && !(had_editing && self.tool == Tool::Text) {
                    self.begin_shape(idx, p);
                }
                return;
            }
            if sidx == idx {
                let grab = self.surfaces[idx].px(10.0) as i32;
                let (left, right, top, bottom) = edges_near(sel, p, grab);
                if left || right || top || bottom {
                    self.drag = Drag::Resize { left, right, top, bottom, orig: sel };
                    return;
                }
                if sel.contains(p.0, p.1) {
                    self.drag = Drag::Move { grab: p, orig: sel };
                    return;
                }
            }
        }
        // A new selection; annotations belong to the image of their output.
        let old = self.selection.map(|(i, _)| i);
        if old.is_some_and(|o| o != idx) {
            self.shapes.clear();
            self.history.clear();
            self.redo.clear();
            self.chosen = None;
        }
        self.selection = Some((idx, RectI { x: p.0, y: p.1, w: 0, h: 0 }));
        self.drag = Drag::New { start: p, fresh: old.is_none() };
        self.pick = None;
        if let Some(o) = old.filter(|&o| o != idx) {
            self.request_redraw(o);
        }
    }

    fn on_motion(&mut self, idx: usize, p: (i32, i32)) {
        let hover = self.hit_bar(idx, p);
        if hover != self.hover {
            self.hover = hover;
            self.changed = true;
        }
        // Before anything is selected the window under the pointer lights up.
        if self.selection.is_none() && self.drag == Drag::None {
            let pick = if hover.is_some() || self.over_bar_panel(idx, p) { None } else { Some((idx, self.window_at(idx, p))) };
            if pick != self.pick {
                self.pick = pick;
                self.changed = true;
            }
        }
        let Some((sidx, sel)) = self.selection else { return };
        let (ow, oh) = {
            let s = &self.surfaces[sidx];
            (s.shot.width as i32, s.shot.height as i32)
        };
        // A drag stays on the output it began on; positions elsewhere are clamped.
        let p = if idx == sidx { p } else { (p.0.clamp(0, ow), p.1.clamp(0, oh)) };
        let clamp = |p: (i32, i32)| (p.0.clamp(0, ow), p.1.clamp(0, oh));
        let new = match self.drag {
            Drag::None => return,
            Drag::Draw => {
                let even = self.modifiers.shift;
                if let Some(shape) = self.shapes.last_mut() {
                    let p = (p.0 as f32, p.1 as f32);
                    if even {
                        shape.drag_to_even(p);
                    } else {
                        shape.drag_to(p);
                    }
                }
                self.changed = true;
                return;
            }
            Drag::ShapeMove { grab } => {
                if let (Some(shape), Some(orig)) = (self.chosen.and_then(|i| self.shapes.get_mut(i)), &self.drag_orig) {
                    let mut moved = orig.clone();
                    moved.translate(((p.0 - grab.0) as f32, (p.1 - grab.1) as f32));
                    *shape = moved;
                    self.changed = true;
                }
                return;
            }
            Drag::ShapeHandle { handle } => {
                if let Some(shape) = self.chosen.and_then(|i| self.shapes.get_mut(i)) {
                    shape.set_handle(handle, (p.0 as f32, p.1 as f32));
                    self.changed = true;
                }
                return;
            }
            Drag::Words { on_word, .. } => {
                let slack = self.surfaces[sidx].px(3.0);
                if let Some(t) = &mut self.text {
                    let end = t.word_near(p, slack).map(|(i, _)| i);
                    if end != t.end {
                        t.end = end;
                        self.drag = Drag::Words { on_word, moved: true };
                        self.changed = true;
                    }
                }
                return;
            }
            Drag::New { start, .. } => RectI::from_corners(start, clamp(p)),
            Drag::Move { grab, orig } => RectI {
                x: (orig.x + p.0 - grab.0).clamp(0, ow - orig.w),
                y: (orig.y + p.1 - grab.1).clamp(0, oh - orig.h),
                ..orig
            },
            Drag::Resize { left, right, top, bottom, orig } => {
                let (mut x0, mut y0, mut x1, mut y1) = (orig.x, orig.y, orig.x + orig.w, orig.y + orig.h);
                let (px, py) = clamp(p);
                if left {
                    x0 = px;
                }
                if right {
                    x1 = px;
                }
                if top {
                    y0 = py;
                }
                if bottom {
                    y1 = py;
                }
                RectI::from_corners((x0, y0), (x1, y1))
            }
        };
        if new != sel {
            self.selection = Some((sidx, new));
            self.ocr_cache = None;
            self.changed = true;
        }
    }

    fn on_release(&mut self) {
        match self.drag {
            Drag::New { start, fresh } => {
                if let Some((idx, s)) = self.selection.filter(|(_, s)| s.w < 3 || s.h < 3) {
                    // A click without dragging picks the window there, or the
                    // whole screen; after a selection it only clears that.
                    self.selection = if fresh { Some((idx, self.window_at(idx, start))) } else { None };
                    let _ = s;
                }
            }
            Drag::Draw => {
                if self.shapes.last().is_some_and(|s| s.is_empty()) {
                    self.shapes.pop();
                }
            }
            Drag::ShapeMove { .. } | Drag::ShapeHandle { .. } => self.drag_orig = None,
            // A click beside the words clears the marking.
            Drag::Words { on_word: false, moved: false } => {
                if let Some(t) = &mut self.text {
                    t.anchor = None;
                    t.end = None;
                }
            }
            _ => {}
        }
        self.drag = Drag::None;
        self.changed = true;
    }

    fn update_cursor(&mut self, idx: usize, p: (i32, i32)) {
        let want = if self.ocr_running {
            Cursor::Wait
        } else if self.hit_bar(idx, p).is_some() || self.over_bar_panel(idx, p) {
            Cursor::Default
        } else if let Some((sidx, sel)) = self.selection.filter(|(i, _)| *i == idx) {
            let _ = sidx;
            let reach = self.surfaces[idx].px(9.0) as i32;
            let grip = if self.send.is_none() { grip_at(sel, p, reach) } else { None };
            match (self.drag, self.tool) {
                _ if self.text.is_some() => {
                    if sel.contains(p.0, p.1) { Cursor::Text } else { Cursor::Crosshair }
                }
                (Drag::Move { .. } | Drag::ShapeMove { .. }, _) => Cursor::Grabbing,
                (Drag::New { .. } | Drag::Resize { .. } | Drag::Draw | Drag::Words { .. } | Drag::ShapeHandle { .. }, _) => {
                    self.cursor.unwrap_or(Cursor::Crosshair)
                }
                // A grip of the selection, whatever the tool.
                _ if grip.is_some() => match grip.unwrap_or_default() {
                    (true, _, true, _) | (_, true, _, true) => Cursor::NwseResize,
                    (true, _, _, true) | (_, true, true, _) => Cursor::NeswResize,
                    (true, ..) | (_, true, ..) => Cursor::EwResize,
                    _ => Cursor::NsResize,
                },
                (_, Tool::Text) => Cursor::Text,
                // Over a badge the number tool takes it away.
                (_, Tool::Number) if annotate::number_at(&self.shapes, (p.0 as f32, p.1 as f32)).is_some() => Cursor::Pointer,
                (_, t) if t.draws() => Cursor::Crosshair,
                // The select tool over a drawn shape or a handle of the chosen one.
                _ if self.shape_under(idx, p) => Cursor::Pointer,
                _ => {
                    let grab = self.surfaces[idx].px(10.0) as i32;
                    match edges_near(sel, p, grab) {
                        (true, _, true, _) | (_, true, _, true) => Cursor::NwseResize,
                        (true, _, _, true) | (_, true, true, _) => Cursor::NeswResize,
                        (true, ..) | (_, true, ..) => Cursor::EwResize,
                        (_, _, true, _) | (_, _, _, true) => Cursor::NsResize,
                        _ if sel.contains(p.0, p.1) => Cursor::Move,
                        _ => Cursor::Crosshair,
                    }
                }
            }
        } else {
            Cursor::Crosshair
        };
        if self.cursor != Some(want) {
            if let Some(dev) = &self.shape_device {
                dev.set_shape(self.enter_serial, want);
            }
            self.cursor = Some(want);
        }
    }

    fn on_key(&mut self, event: &KeyEvent) {
        let ctrl = self.modifiers.ctrl;
        let shift = self.modifiers.shift;
        if let Some(i) = self.editing {
            self.changed = true;
            let Some(Shape::Text { text, .. }) = self.shapes.get_mut(i) else { return };
            match event.keysym {
                Keysym::Escape => self.finish_editing(),
                Keysym::Return | Keysym::KP_Enter if !shift => self.finish_editing(),
                Keysym::Return | Keysym::KP_Enter => text.push('\n'),
                Keysym::BackSpace => {
                    text.pop();
                }
                _ if ctrl => {}
                _ => {
                    if let Some(s) = &event.utf8 {
                        text.extend(s.chars().filter(|c| !c.is_control()));
                    }
                }
            }
            return;
        }
        if self.ocr_running {
            if event.keysym == Keysym::Escape {
                self.close();
            }
            return;
        }
        if let Some(s) = &mut self.send {
            self.changed = true;
            match (s.stage, event.keysym) {
                (Stage::Busy(_), _) => {}
                (_, Keysym::Escape) => self.send_back(),
                (Stage::Pick, k) => {
                    // 1, 2, 3 pick the app.
                    let n = match k {
                        Keysym::_1 | Keysym::KP_1 => 0,
                        Keysym::_2 | Keysym::KP_2 => 1,
                        Keysym::_3 | Keysym::KP_3 => 2,
                        _ => return,
                    };
                    if let Some(t) = s.apps.get(n).copied() {
                        self.open_field(t);
                    }
                }
                (Stage::Field(_), Keysym::Return | Keysym::KP_Enter) => self.act(Item::SendNow),
                (Stage::Field(_), k @ (Keysym::Up | Keysym::Down)) => {
                    if let Some(p) = &mut s.picker {
                        p.step(k == Keysym::Down, &s.text);
                    }
                }
                (Stage::Field(_), Keysym::BackSpace) if ctrl => {
                    let kept = s.text.trim_end().rfind(' ').map(|i| i + 1).unwrap_or(0);
                    s.text.truncate(kept);
                    s.typed();
                }
                (Stage::Field(_), Keysym::BackSpace) => {
                    s.text.pop();
                    s.typed();
                }
                (Stage::Field(_), _) if ctrl => {}
                (Stage::Field(_), _) => {
                    if let Some(typed) = &event.utf8 {
                        s.text.extend(typed.chars().filter(|c| !c.is_control()));
                        s.typed();
                    }
                }
            }
            return;
        }
        if self.text.is_some() {
            self.changed = true;
            match event.keysym {
                Keysym::Escape => self.text = None,
                Keysym::a | Keysym::A if ctrl => self.act(Item::SelectAll),
                Keysym::Return | Keysym::KP_Enter => self.act(Item::CopyText),
                Keysym::c | Keysym::C if ctrl => self.act(Item::CopyText),
                Keysym::s | Keysym::S if ctrl && shift => self.act(Item::SaveAs),
                Keysym::s | Keysym::S if ctrl => self.act(Item::Save),
                _ => {}
            }
            return;
        }
        let has_sel = self.selection.is_some();
        let tool_key = |k: Keysym| -> Option<Tool> {
            Some(match k {
                Keysym::v | Keysym::V => Tool::Select,
                Keysym::a | Keysym::A => Tool::Arrow,
                Keysym::r | Keysym::R => Tool::Rect,
                Keysym::l | Keysym::L => Tool::Line,
                Keysym::e | Keysym::E => Tool::Ellipse,
                Keysym::b | Keysym::B => Tool::Blur,
                Keysym::h | Keysym::H => Tool::Spotlight,
                Keysym::z | Keysym::Z => Tool::Magnify,
                Keysym::p | Keysym::P => Tool::Pen,
                Keysym::m | Keysym::M => Tool::Marker,
                Keysym::t | Keysym::T => Tool::Text,
                Keysym::n | Keysym::N => Tool::Number,
                Keysym::x | Keysym::X => Tool::Pixelate,
                _ => return None,
            })
        };
        if matches!(event.keysym, Keysym::f | Keysym::F) && !ctrl && has_sel && self.editing.is_none() {
            self.act(Item::Fill);
            return;
        }
        self.changed = true;
        match event.keysym {
            Keysym::Escape if self.chosen.is_some() => self.chosen = None,
            Keysym::Delete | Keysym::BackSpace if self.chosen.is_some() => self.delete_chosen(),
            Keysym::Escape => self.close(),
            Keysym::z | Keysym::Z if ctrl && shift => self.redo(),
            Keysym::z | Keysym::Z if ctrl => self.undo(),
            Keysym::y | Keysym::Y if ctrl => self.redo(),
            Keysym::Return | Keysym::KP_Enter if has_sel => self.act(Item::Copy),
            Keysym::c | Keysym::C if ctrl && has_sel => self.act(Item::Copy),
            Keysym::s | Keysym::S if ctrl && shift && has_sel => self.act(Item::SaveAs),
            Keysym::r | Keysym::R if ctrl && has_sel => self.act(Item::Video),
            Keysym::l | Keysym::L if ctrl && has_sel => self.act(Item::Scroll),
            Keysym::e | Keysym::E if ctrl && has_sel => self.act(Item::Send),
            Keysym::p | Keysym::P if ctrl && has_sel => self.act(Item::Pin),
            Keysym::s | Keysym::S if ctrl && has_sel => self.act(Item::Save),
            k if !ctrl && has_sel => {
                if let Some(t) = tool_key(k) {
                    self.tool = t;
                    if t != Tool::Select {
                        self.chosen = None;
                    }
                }
            }
            _ => {}
        }
    }

    fn after_input(&mut self, idx: Option<usize>) {
        self.look_for_qr();
        if !std::mem::take(&mut self.changed) || self.surfaces.is_empty() {
            return;
        }
        match (self.selection, idx) {
            (Some((sidx, _)), _) => self.request_redraw(sidx),
            (None, _) => self.redraw_all(),
        }
    }
}

/// What the field of the bar asks for.
fn field_text(t: Target) -> Text {
    match t {
        Target::Notes => Text::FieldNotes,
        Target::Paper => Text::FieldPaper,
        Target::Trans => Text::FieldTrans,
    }
}

/// Asks the desktop's save dialog for a PNG path; None if cancelled. Blocks.
fn ask_save_path(dir: PathBuf, name: String) -> std::result::Result<Option<PathBuf>, String> {
    let result = zbus::block_on(async {
        let mut request = ashpd::desktop::file_chooser::SelectedFiles::save_file()
            .title(tr(Text::SaveAsTitle))
            .modal(true)
            .current_name(name.as_str())
            .filter(ashpd::desktop::file_chooser::FileFilter::new("PNG").mimetype("image/png").glob("*.png"));
        if dir.is_dir() {
            request = request.current_folder(&dir)?;
        }
        let files = request.send().await?.response()?;
        Ok::<_, ashpd::Error>(files.uris().first().map(|u| u.as_str().to_string()))
    });
    match result {
        Ok(Some(uri)) => match capture::file_uri_to_path(&uri) {
            Some(path) => Ok(Some(path)),
            None => Err(format!("not a local file: {uri}")),
        },
        Ok(None) => Ok(None),
        Err(ashpd::Error::Response(ashpd::desktop::ResponseError::Cancelled)) => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

/// Feeds the frames of a scroll capture into the stitcher and reports
/// progress whenever it changes.
fn start_frames(
    node: &record::Source,
    size: (u32, u32),
    stitch: Arc<Mutex<Option<Stitcher>>>,
    tx: channel::Sender<Msg>,
) -> std::result::Result<record::Job, String> {
    let (w, h) = (size.0 as usize, size.1 as usize);
    let tx_end = tx.clone();
    let mut reported = (0, false, false, false);
    let mut moved = false;
    record::start_frames(
        node,
        size.0,
        size.1,
        move |frame| {
            if let Some(dir) = std::env::var_os("NEXSHOT_DUMP_FRAMES") {
                // Development aid: keeps the raw frames for the stitching tests.
                let n = std::fs::read_dir(&dir).map(|d| d.count()).unwrap_or(0);
                if n < 400 {
                    let _ = std::fs::write(std::path::Path::new(&dir).join(format!("{n:04}_{w}x{h}.bgrx")), frame);
                }
            }
            let report = {
                let mut guard = stitch.lock().unwrap();
                match guard.as_mut() {
                    None => {
                        *guard = Some(Stitcher::new(frame, w, h));
                        (h, false, false, false)
                    }
                    Some(st) => {
                        moved |= st.push(frame) == Step::Moved;
                        (st.height(), moved, st.lost, st.full)
                    }
                }
            };
            if report != reported {
                reported = report;
                let (rows, moved, lost, full) = report;
                let _ = tx.send(Msg::ScrollProgress { rows, moved, lost, full });
            }
        },
        move |error| {
            let _ = tx_end.send(Msg::FramesEnded(error));
        },
    )
}

/// Recognized words get a faint backing so people see what can be marked;
/// marked words a blue one, joined across the gaps within a line.
fn draw_words(c: &mut Canvas, t: &TextSel, scale: f32) {
    let pad = 2.0 * scale;
    let rect = |x0: f32, y0: f32, x1: f32, y1: f32| RectI {
        x: (x0 - pad).floor() as i32,
        y: (y0 - pad).floor() as i32,
        w: (x1 - x0 + 2.0 * pad).ceil() as i32,
        h: (y1 - y0 + 2.0 * pad).ceil() as i32,
    };
    for w in &t.words {
        c.fill_round_rect(rect(w.x, w.y, w.x + w.w, w.y + w.h), 3.0 * scale, Rgba(0xff, 0xff, 0xff, 0x26));
    }
    let Some((a, b)) = t.range() else { return };
    let mut i = a;
    while i <= b {
        let first = &t.words[i];
        let (mut x0, mut y0, mut x1, mut y1) = (first.x, first.y, first.x + first.w, first.y + first.h);
        let mut j = i + 1;
        while j <= b && t.words[j].same_line(first) {
            let w = &t.words[j];
            x0 = x0.min(w.x);
            y0 = y0.min(w.y);
            x1 = x1.max(w.x + w.w);
            y1 = y1.max(w.y + w.h);
            j += 1;
        }
        c.fill_round_rect(rect(x0, y0, x1, y1), 3.0 * scale, Rgba(0x4c, 0x8d, 0xff, 0x70));
        i = j;
    }
}

/// White on the light toolbar: needs a rim to be seen.
fn lost_on_panel(c: Rgba) -> bool {
    c == render::WHITE && is_light()
}

/// A rounded label centred on `center`.
fn pill(c: &mut Canvas, font: &FontVec, fpx: f32, scale: f32, center: (i32, i32), text: &str) {
    let tw = render::text_width(font, fpx, text);
    let (bw, bh) = ((tw + 32.0 * scale) as i32, (40.0 * scale) as i32);
    let r = RectI { x: center.0 - bw / 2, y: center.1 - bh / 2, w: bw, h: bh };
    c.panel(r, 10.0 * scale, scale);
    c.text(font, fpx, r.x as f32 + 16.0 * scale, r.y as f32 + bh as f32 * 0.5 + fpx * 0.36, text, theme().text);
}

impl CompositorHandler for App {
    fn scale_factor_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, surface: &WlSurface, factor: i32) {
        if let Some(w) = &mut self.settings {
            if w.surface() == surface && w.set_int_scale(factor) {
                self.redraw_settings();
            }
        }
    }
    fn transform_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlSurface, _: wayland_client::protocol::wl_output::Transform) {}
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, surface: &WlSurface, _: u32) {
        if let Some(w) = &mut self.settings {
            if w.surface() == surface {
                if w.frame_done() {
                    self.redraw_settings();
                }
                return;
            }
        }
        if self.is_indicator(surface) {
            if let Some(ind) = self.rec.as_mut().and_then(|r| r.indicator.as_mut()) {
                ind.frame_pending = false;
                if ind.dirty {
                    self.draw_indicator();
                }
            }
            return;
        }
        if let Some(idx) = self.surface_index(surface) {
            let s = &mut self.surfaces[idx];
            s.frame_pending = false;
            if s.dirty {
                self.draw(idx);
            }
        }
    }
    fn surface_enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlSurface, _: &WlOutput) {}
    fn surface_leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlSurface, _: &WlOutput) {}
}

impl OutputHandler for App {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: WlOutput) {
        self.publish_outputs();
    }
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: WlOutput) {
        self.publish_outputs();
    }
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, output: WlOutput) {
        self.publish_outputs();
        if self.surfaces.iter().any(|s| s.output == output) {
            self.close();
        }
        if self.rec.as_ref().and_then(|r| r.indicator.as_ref()).is_some_and(|i| i.output == output) {
            self.stop_recording(false);
        }
    }
}

impl LayerShellHandler for App {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, layer: &LayerSurface) {
        self.on_closed(layer.wl_surface());
    }

    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        layer: &LayerSurface,
        configure: LayerSurfaceConfigure,
        _: u32,
    ) {
        self.on_configure(layer.wl_surface(), configure.new_size);
    }
}

impl App {
    /// The desktop closed one of nexshot's surfaces.
    fn on_closed(&mut self, surface: &WlSurface) {
        if let Some(i) = self.pin_index(surface) {
            self.close_pin(i);
            return;
        }
        if self.countdown.as_ref().is_some_and(|cd| cd.layer.wl_surface() == surface) {
            self.end_countdown();
            return;
        }
        if self.is_indicator(surface) {
            log::debug!("compositor closed the recording frame");
            self.stop_recording(false);
            return;
        }
        log::debug!("compositor closed the layer surface");
        self.close();
    }

    /// A surface got its size (0 where the desktop leaves it to nexshot).
    fn on_configure(&mut self, surface: &WlSurface, size: (u32, u32)) {
        if let Some(i) = self.pin_index(surface) {
            let pin = &mut self.pins[i];
            if !pin.configured {
                pin.configured = true;
                self.draw_pin(i);
            }
            return;
        }
        if let Some(cd) = &mut self.countdown {
            if cd.layer.wl_surface() == surface {
                cd.configured = true;
                self.draw_countdown();
                return;
            }
        }
        if let Some(ind) = self.rec.as_mut().and_then(|r| r.indicator.as_mut()) {
            if ind.layer.wl_surface() == surface {
                if ind.layer.is_window() {
                    // A panel window keeps its own size.
                    ind.configured = true;
                    ind.frame_pending = false;
                    self.draw_indicator();
                    return;
                }
                let (w, h) = size;
                if w > 0 && h > 0 {
                    ind.logical = (w as i32, h as i32);
                    ind.viewport.set_destination(w as i32, h as i32);
                    ind.configured = true;
                    ind.frame_pending = false;
                    self.draw_indicator();
                }
                return;
            }
        }
        let Some(idx) = self.surface_index(surface) else { return };
        let s = &mut self.surfaces[idx];
        let (w, h) = size;
        if w == 0 || h == 0 {
            return;
        }
        log::debug!("configure {idx}: {w}x{h}");
        s.logical = (w as i32, h as i32);
        s.viewport.set_destination(w as i32, h as i32);
        s.configured = true;
        s.frame_pending = false;
        if idx == 0 && self.selection.is_none() && std::env::var_os("NEXSHOT_DEMO").is_some() {
            self.demo();
        }
        self.draw(idx);
        let demo = std::env::var("NEXSHOT_DEMO");
        if matches!(demo.as_deref(), Ok("video" | "scroll" | "scroll-save")) && self.rec.is_none() && self.selection.is_some() {
            self.shapes.clear();
            self.act(if demo.as_deref() == Ok("video") { Item::Video } else { Item::Scroll });
        }
        // NEXSHOT_DEMO=send:<app>:<title>: picks the app, types the title and
        // sends a moment later, so the bar can be looked at first.
        if let Some(rest) = demo.as_deref().ok().and_then(|d| d.strip_prefix("send:")) {
            if self.send.is_none() && self.selection.is_some() {
                let (app, title) = rest.split_once(':').unwrap_or((rest, ""));
                if let Some(t) = Target::ALL.into_iter().find(|t| t.id() == app) {
                    self.shapes.truncate(1);
                    self.hover = None;
                    let apps = self.send_targets();
                    self.send = Some(Sending { stage: Stage::Pick, text: title.to_string(), apps, picker: None });
                    self.open_field(t);
                    self.draw(idx);
                    if let Some(handle) = &self.loop_handle {
                        let _ = handle.insert_source(Timer::from_duration(Duration::from_millis(2500)), |_, _, app| {
                            app.act(Item::SendNow);
                            app.after_input(None);
                            TimeoutAction::Drop
                        });
                    }
                }
            }
        }
    }
}

impl SeatHandler for App {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }
    fn new_seat(&mut self, _: &Connection, qh: &QueueHandle<Self>, seat: WlSeat) {
        if self.data_device.is_none() {
            self.data_device = Some(self.data_device_manager.get_data_device(qh, &seat));
        }
    }
    fn new_capability(&mut self, _: &Connection, qh: &QueueHandle<Self>, seat: WlSeat, capability: Capability) {
        if self.data_device.is_none() {
            self.data_device = Some(self.data_device_manager.get_data_device(qh, &seat));
        }
        if capability == Capability::Keyboard && self.keyboard.is_none() {
            self.keyboard = self.seat_state.get_keyboard(qh, &seat, None).ok();
        }
        if capability == Capability::Pointer && self.pointer.is_none() {
            if let Ok(pointer) = self.seat_state.get_pointer(qh, &seat) {
                self.shape_device = self.cursor_shapes.as_ref().map(|m| m.get_shape_device(&pointer, qh));
                self.pointer = Some(pointer);
            }
        }
    }
    fn remove_capability(&mut self, _: &Connection, _: &QueueHandle<Self>, _: WlSeat, capability: Capability) {
        if capability == Capability::Keyboard {
            if let Some(k) = self.keyboard.take() {
                k.release();
            }
        }
        if capability == Capability::Pointer {
            if let Some(d) = self.shape_device.take() {
                d.destroy();
            }
            if let Some(p) = self.pointer.take() {
                p.release();
            }
        }
    }
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: WlSeat) {}
}

impl KeyboardHandler for App {
    fn enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlKeyboard, surface: &WlSurface, serial: u32, _: &[u32], _: &[Keysym]) {
        self.last_serial = serial;
        self.kb_focus = Some(surface.clone());
        if self.is_indicator(surface) {
            self.try_scroll_copy(false);
        }
    }
    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlKeyboard, surface: &WlSurface, _: u32) {
        if self.kb_focus.as_ref() == Some(surface) {
            self.kb_focus = None;
        }
    }
    fn press_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlKeyboard, serial: u32, event: KeyEvent) {
        if let Some(i) = self.kb_focus.as_ref().and_then(|f| self.pin_index(f)) {
            self.last_serial = serial;
            self.pin_key(i, &event);
            return;
        }
        if let Some(w) = &mut self.settings {
            if self.kb_focus.as_ref() == Some(w.surface()) {
                self.last_serial = serial;
                let action = w.on_key(&event, self.modifiers.ctrl, &mut self.config);
                self.settings_action(action);
                return;
            }
        }
        let on_panel = self.kb_focus.as_ref().is_some_and(|f| self.is_indicator(f));
        if on_panel && self.rec.as_ref().is_some_and(|r| r.send.is_some() || r.ready) {
            self.last_serial = serial;
            self.rec_key(&event);
            return;
        }
        if self.surfaces.is_empty() || self.hidden {
            return;
        }
        self.last_serial = serial;
        self.on_key(&event);
        self.after_input(None);
    }
    fn repeat_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlKeyboard, _: u32, _: KeyEvent) {}
    fn release_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlKeyboard, _: u32, _: KeyEvent) {}
    fn update_modifiers(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlKeyboard, _: u32, modifiers: Modifiers, _: RawModifiers, _: u32) {
        self.modifiers = modifiers;
    }
}

impl PointerHandler for App {
    fn pointer_frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlPointer, events: &[PointerEvent]) {
        let mut last_idx = None;
        for event in events {
            if self.settings.as_ref().is_some_and(|w| w.surface() == &event.surface) {
                self.settings_pointer(event);
                continue;
            }
            if self.is_indicator(&event.surface) {
                self.indicator_pointer(event);
                continue;
            }
            if let Some(i) = self.pin_index(&event.surface) {
                self.pin_pointer(i, event);
                continue;
            }
            let Some(idx) = self.surface_index(&event.surface) else { continue };
            last_idx = Some(idx);
            let (sx, sy) = self.surfaces[idx].scale_xy();
            let p = ((event.position.0 * sx).round() as i32, (event.position.1 * sy).round() as i32);
            match event.kind {
                PointerEventKind::Enter { serial } => {
                    self.enter_serial = serial;
                    self.cursor = None;
                    if self.pointer_at.map(|(i, _)| i) != Some(idx) {
                        self.changed = true;
                    }
                    self.pointer_at = Some((idx, p));
                }
                PointerEventKind::Leave { .. } => {}
                PointerEventKind::Motion { .. } => {
                    if self.pointer_at.map(|(i, _)| i) != Some(idx) && self.selection.is_none() {
                        self.changed = true;
                    }
                    self.pointer_at = Some((idx, p));
                    self.on_motion(idx, p);
                }
                PointerEventKind::Press { button, serial, .. } => {
                    self.last_serial = serial;
                    if button == BTN_LEFT {
                        self.on_press(idx, p);
                    } else if button == BTN_RIGHT {
                        if self.text.is_some() && self.drag == Drag::None {
                            self.text = None;
                            self.changed = true;
                        } else if self.editing.is_some() || self.drag != Drag::None {
                            self.finish_editing();
                            if self.drag == Drag::Draw {
                                self.shapes.pop();
                            }
                            self.drag = Drag::None;
                            self.changed = true;
                        } else {
                            self.close();
                            return;
                        }
                    }
                }
                PointerEventKind::Release { button, .. } => {
                    if button == BTN_LEFT {
                        self.on_release();
                    }
                }
                PointerEventKind::Axis { vertical, .. } => {
                    // The wheel changes the size while drawing tools are active.
                    if !self.drawer_wheel(vertical.absolute) && self.tool.draws() && self.selection.is_some() {
                        self.wheel += vertical.absolute;
                        if self.wheel.abs() >= 10.0 {
                            let up = self.wheel < 0.0;
                            self.wheel = 0.0;
                            self.size = if up { (self.size + 1).min(SIZES.len() - 1) } else { self.size.saturating_sub(1) };
                            self.changed = true;
                        }
                    }
                }
            }
            if self.surfaces.is_empty() {
                return;
            }
            self.update_cursor(idx, p);
        }
        self.after_input(last_idx);
    }
}

impl WindowHandler for App {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, window: &Window) {
        if self.settings.as_ref().is_some_and(|w| &w.window == window) {
            self.close_settings();
        } else {
            self.on_closed(window.wl_surface());
        }
    }

    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, window: &Window, configure: WindowConfigure, _: u32) {
        if let Some(w) = &mut self.settings {
            if &w.window == window {
                w.configure(configure);
                self.redraw_settings();
                return;
            }
        }
        // nexshot's windows where there is no layer shell (GNOME).
        let size = configure.new_size;
        let size = (size.0.map_or(0, |v| v.get()), size.1.map_or(0, |v| v.get()));
        self.on_configure(window.wl_surface(), size);
    }
}

impl ShmHandler for App {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl DataDeviceHandler for App {
    fn enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice, _: f64, _: f64, _: &WlSurface) {}
    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice) {}
    fn motion(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice, _: f64, _: f64) {}
    fn selection(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice) {}
    fn drop_performed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice) {}
}

impl DataOfferHandler for App {
    fn source_actions(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &mut DragOffer, _: DndAction) {}
    fn selected_action(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &mut DragOffer, _: DndAction) {}
}

impl DataSourceHandler for App {
    fn accept_mime(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataSource, _: Option<String>) {}

    fn send_request(&mut self, _: &Connection, _: &QueueHandle<Self>, source: &WlDataSource, mime: String, mut fd: WritePipe) {
        let Some(clip) = &self.clip else { return };
        if clip.source.inner() != source || !clip.mimes.contains(&mime) {
            return;
        }
        let data = Arc::clone(&clip.data);
        // A paste target may read slowly; never hold up the event loop for it.
        std::thread::spawn(move || {
            let _ = fd.write_all(&data);
        });
    }

    fn cancelled(&mut self, _: &Connection, _: &QueueHandle<Self>, source: &WlDataSource) {
        if self.clip.as_ref().is_some_and(|c| c.source.inner() == source) {
            // Something else owns the clipboard now; the content is gone for good.
            self.clip = None;
        }
    }

    fn dnd_dropped(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataSource) {}
    fn dnd_finished(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataSource) {}
    fn action(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataSource, _: DndAction) {}
}

delegate_registry!(App);

impl ProvidesRegistryState for App {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState, SeatState];
}

smithay_client_toolkit::delegate_dispatch2!(App);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_grips_of_the_selection_move_their_edges() {
        let sel = RectI { x: 100, y: 50, w: 200, h: 100 };
        assert_eq!(grip_at(sel, (103, 47), 9), Some((true, false, true, false)), "top left");
        assert_eq!(grip_at(sel, (200, 150), 9), Some((false, false, false, true)), "bottom middle");
        assert_eq!(grip_at(sel, (300, 100), 9), Some((false, true, false, false)), "right middle");
        assert_eq!(grip_at(sel, (296, 154), 9), Some((false, true, false, true)), "bottom right");
        // Along an edge between grips a drawing tool still draws.
        assert_eq!(grip_at(sel, (150, 50), 9), None);
        assert_eq!(grip_at(sel, (200, 100), 9), None);
    }

    #[test]
    fn each_connected_app_gets_its_own_button_after_save_as_and_pin() {
        let rows = bar_rows(BarMode::Normal { apps: vec![Target::Notes, Target::Trans], qr: true });
        assert_eq!(rows[1][0], Some(Item::Qr));
        let actions: Vec<Option<Item>> = rows[1].clone();
        let at = actions.iter().position(|i| *i == Some(Item::Pin)).expect("pin");
        assert_eq!(actions[at - 1], Some(Item::SaveAs));
        assert_eq!(
            actions[at + 1..at + 4],
            [None, Some(Item::SendTo(Target::Notes)), Some(Item::SendTo(Target::Trans))]
        );
        assert!(!actions.contains(&Some(Item::Send)));
        let none = bar_rows(BarMode::Normal { apps: vec![], qr: false });
        assert!(!none[1].contains(&Some(Item::Qr)));
        assert!(!none[1].iter().any(|i| matches!(i, Some(Item::SendTo(_)))));
    }
}
