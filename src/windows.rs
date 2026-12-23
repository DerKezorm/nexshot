//! Where the windows are, so a click can pick one. On KDE a small KWin script
//! lists the visible windows, top one last, and hands the list back over
//! nexshot's own bus name. Sway and Hyprland tell it through `swaymsg` and
//! `hyprctl`. Elsewhere (GNOME) the list stays empty and a click picks the
//! whole screen.

use std::path::Path;
use std::sync::Mutex;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread::JoinHandle;
use std::time::Duration;

use zbus::Connection;

use crate::render::RectI;

/// A window's frame in the compositor's logical coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Win {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

const SCRIPT_NAME: &str = "nexshot-windows";

/// Normal windows, dialogs and panels on the current desktop and activity,
/// bottom to top; no minimized or hidden ones, no notifications, nothing of
/// nexshot's own.
const SCRIPT: &str = r#"const out = [];
for (const w of workspace.stackingOrder) {
    if (w.minimized || w.hidden || w.desktopWindow || w.notification || w.layer > 4) continue;
    if (!(w.normalWindow || w.dialog || w.utility || w.dock)) continue;
    if (!w.onAllDesktops && !w.desktops.some(d => d.id === workspace.currentDesktop.id)) continue;
    if (w.activities.length && !w.activities.includes(workspace.currentActivity)) continue;
    if (w.resourceClass === "nexshot") continue;
    const g = w.frameGeometry;
    out.push([g.x, g.y, g.width, g.height].join(","));
}
callDBus("io.github.derkezorm.Nexshot", "/io/github/derkezorm/Nexshot", "io.github.derkezorm.Nexshot1", "Windows", out.join(";"));
"#;

/// How long KWin may take to answer with the list.
const ANSWER_GRACE: Duration = Duration::from_secs(3);

/// The wait for the answer of the script. Dropping the sender ends it.
#[derive(Default)]
pub struct Awaited(Mutex<Option<mpsc::Sender<()>>>);

impl Awaited {
    /// A new wait; an older one that is still on ends without a word.
    fn begin(&self) -> mpsc::Receiver<()> {
        let (tx, rx) = mpsc::channel();
        *self.0.lock().unwrap() = Some(tx);
        rx
    }

    /// The list came, or nothing will send one.
    pub fn done(&self) {
        self.0.lock().unwrap().take();
    }
}

/// Asks KWin to run the script; the answer comes as a call of `Windows`,
/// which ends the wait with `awaited.done()`. If KWin stays silent, the log
/// says so; the list is empty then and a click picks the whole screen.
pub async fn ask_kwin(conn: &Connection, awaited: &Awaited) -> anyhow::Result<()> {
    let dir = dirs::runtime_dir().unwrap_or_else(std::env::temp_dir);
    ask(conn, awaited, &dir.join("nexshot-windows.js"), ANSWER_GRACE).await.map(drop)
}

/// As `ask_kwin`, with the script written to `file`. The thread that waits
/// for the answer ends with true if none came within `grace`.
pub(crate) async fn ask(conn: &Connection, awaited: &Awaited, file: &Path, grace: Duration) -> anyhow::Result<JoinHandle<bool>> {
    std::fs::write(file, SCRIPT)?;
    // The wait begins before KWin can answer, so a quick answer is not missed.
    let answer = awaited.begin();
    if let Err(e) = load_and_start(conn, &file.to_string_lossy()).await {
        awaited.done();
        return Err(e);
    }
    Ok(std::thread::spawn(move || {
        let silent = answer.recv_timeout(grace) == Err(RecvTimeoutError::Timeout);
        if silent {
            log::warn!("KWin did not send the window list, a click picks the whole screen");
        }
        silent
    }))
}

/// Loads the script into KWin and has it run.
async fn load_and_start(conn: &Connection, path: &str) -> anyhow::Result<()> {
    unload(conn).await;
    let reply = conn
        .call_method(Some("org.kde.KWin"), "/Scripting", Some("org.kde.kwin.Scripting"), "loadScript", &(path, SCRIPT_NAME))
        .await?;
    let id: i32 = reply.body().deserialize()?;
    anyhow::ensure!(id >= 0, "KWin did not load the script");
    // Not `run` at /Scripting/Script<id>: the number is the length of KWin's
    // list of scripts, and once an older script was unloaded it is also the
    // number of a script that is still there. `run` then reaches that other
    // script, does nothing and reports no error. `start` runs every loaded
    // script that is not running yet.
    if let Err(e) = conn.call_method(Some("org.kde.KWin"), "/Scripting", Some("org.kde.kwin.Scripting"), "start", &()).await {
        unload(conn).await;
        return Err(e.into());
    }
    Ok(())
}

/// Takes the script away again; harmless if it is not there.
pub async fn unload(conn: &Connection) {
    let _ = conn
        .call_method(Some("org.kde.KWin"), "/Scripting", Some("org.kde.kwin.Scripting"), "unloadScript", &(SCRIPT_NAME,))
        .await;
}

/// The visible windows from Sway or Hyprland, bottom to top; None on other desktops.
pub fn from_compositor() -> Option<Vec<Win>> {
    use crate::hotkey::Desktop;
    let run = |prog: &str, args: &[&str]| -> Option<serde_json::Value> {
        let out = std::process::Command::new(prog).args(args).output().ok()?;
        serde_json::from_slice(&out.stdout).ok()
    };
    match Desktop::current() {
        Desktop::Sway => Some(sway(&run("swaymsg", &["-t", "get_tree", "-r"])?)),
        Desktop::Hyprland => Some(hyprland(&run("hyprctl", &["clients", "-j"])?, &run("hyprctl", &["monitors", "-j"])?)),
        _ => None,
    }
}

fn rect(v: &serde_json::Value, x: &str, y: &str, w: &str, h: &str) -> Option<Win> {
    let n = |k: &str| v.get(k).and_then(|n| n.as_f64());
    let win = Win { x: n(x)?, y: n(y)?, w: n(w)?, h: n(h)? };
    (win.w >= 1.0 && win.h >= 1.0).then_some(win)
}

/// Sway's tree: visible views with an app, tiled ones before floating ones.
fn sway(tree: &serde_json::Value) -> Vec<Win> {
    fn walk(node: &serde_json::Value, tiled: &mut Vec<Win>, floating: &mut Vec<Win>, in_float: bool) {
        let is_view = node.get("pid").is_some_and(|p| !p.is_null());
        if is_view && node.get("visible").and_then(|v| v.as_bool()) == Some(true) {
            if let Some(w) = node.get("rect").and_then(|r| rect(r, "x", "y", "width", "height")) {
                if in_float { floating.push(w) } else { tiled.push(w) }
            }
        }
        for n in node.get("nodes").and_then(|n| n.as_array()).into_iter().flatten() {
            walk(n, tiled, floating, in_float);
        }
        for n in node.get("floating_nodes").and_then(|n| n.as_array()).into_iter().flatten() {
            walk(n, tiled, floating, true);
        }
    }
    let (mut tiled, mut floating) = (Vec::new(), Vec::new());
    walk(tree, &mut tiled, &mut floating, false);
    tiled.extend(floating);
    tiled
}

/// Hyprland's clients on the shown workspaces: tiled ones, then floating
/// ones with the most recently focused on top.
fn hyprland(clients: &serde_json::Value, monitors: &serde_json::Value) -> Vec<Win> {
    let shown: Vec<i64> = monitors
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|m| ["activeWorkspace", "specialWorkspace"].map(|k| m.get(k).and_then(|w| w.get("id")).and_then(|i| i.as_i64())))
        .flatten()
        .filter(|id| *id != 0)
        .collect();
    let mut wins: Vec<(bool, i64, Win)> = clients
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| c.get("mapped").and_then(|v| v.as_bool()) != Some(false))
        .filter(|c| c.get("hidden").and_then(|v| v.as_bool()) != Some(true))
        .filter(|c| c.get("workspace").and_then(|w| w.get("id")).and_then(|i| i.as_i64()).is_some_and(|id| shown.contains(&id)))
        .filter_map(|c| {
            let at = c.get("at")?.as_array()?;
            let size = c.get("size")?.as_array()?;
            let win = Win { x: at.first()?.as_f64()?, y: at.get(1)?.as_f64()?, w: size.first()?.as_f64()?, h: size.get(1)?.as_f64()? };
            let floating = c.get("floating").and_then(|v| v.as_bool()).unwrap_or(false);
            let recent = c.get("focusHistoryID").and_then(|v| v.as_i64()).unwrap_or(i64::MAX);
            (win.w >= 1.0 && win.h >= 1.0).then_some((floating, recent, win))
        })
        .collect();
    // Tiled first; among floating ones the last focused (lowest number) last.
    wins.sort_by_key(|(floating, recent, _)| (*floating, std::cmp::Reverse(*recent)));
    wins.into_iter().map(|(_, _, w)| w).collect()
}

/// "x,y,w,h;x,y,w,h" from the script; anything unreadable is left out.
pub fn parse(list: &str) -> Vec<Win> {
    list.split(';')
        .filter_map(|item| {
            let v: Vec<f64> = item.split(',').filter_map(|n| n.trim().parse().ok()).collect();
            match v[..] {
                [x, y, w, h] if w >= 1.0 && h >= 1.0 => Some(Win { x, y, w, h }),
                _ => None,
            }
        })
        .collect()
}

/// What a click at `p` (buffer pixels of an output at `origin`, logical, with
/// `scale` pixels per logical unit and `size` pixels) picks: the top window
/// there, cut to the output, or else the whole output.
pub fn pick(windows: &[Win], origin: (i32, i32), scale: (f64, f64), size: (i32, i32), p: (i32, i32)) -> RectI {
    let whole = RectI { x: 0, y: 0, w: size.0, h: size.1 };
    let (gx, gy) = (origin.0 as f64 + p.0 as f64 / scale.0, origin.1 as f64 + p.1 as f64 / scale.1);
    let Some(w) = windows.iter().rev().find(|w| gx >= w.x && gx < w.x + w.w && gy >= w.y && gy < w.y + w.h) else {
        return whole;
    };
    let x0 = (((w.x - origin.0 as f64) * scale.0).floor() as i32).clamp(0, size.0);
    let y0 = (((w.y - origin.1 as f64) * scale.1).floor() as i32).clamp(0, size.1);
    let x1 = (((w.x + w.w - origin.0 as f64) * scale.0).ceil() as i32).clamp(0, size.0);
    let y1 = (((w.y + w.h - origin.1 as f64) * scale.1).ceil() as i32).clamp(0, size.1);
    if x1 - x0 < 3 || y1 - y0 < 3 {
        return whole;
    }
    RectI { x: x0, y: y0, w: x1 - x0, h: y1 - y0 }
}

/// A stand-in for KWin's scripting on a connection of its own, for the tests.
/// It numbers scripts as KWin does: a new one gets the length of the list as
/// its number, and the object of a number that is taken stays with the script
/// that has it.
#[cfg(test)]
pub(crate) mod kwin {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use zbus::{Connection, ObjectServer};

    struct Script {
        name: String,
        file: String,
        number: usize,
        /// False if another script had /Scripting/Script<number> already.
        has_object: bool,
        running: bool,
    }

    #[derive(Default)]
    struct State {
        scripts: Vec<Script>,
        /// Name and source of each script that started, in that order.
        started: Vec<(String, String)>,
        calls: Vec<String>,
        /// What a script does as soon as it runs.
        on_start: Option<Box<dyn Fn() + Send>>,
        refuses_start: bool,
    }

    type Shared = Arc<Mutex<State>>;

    /// Starts a script unless it runs already; only now is its file read.
    fn run(state: &Shared, name: &str) {
        let mut state = state.lock().unwrap();
        let Some(script) = state.scripts.iter_mut().find(|s| s.name == name && !s.running) else {
            return;
        };
        script.running = true;
        let source = std::fs::read_to_string(&script.file).unwrap_or_default();
        state.started.push((name.to_string(), source));
        if let Some(act) = &state.on_start {
            act();
        }
    }

    struct Scripting(Shared);

    #[zbus::interface(name = "org.kde.kwin.Scripting")]
    impl Scripting {
        #[zbus(name = "loadScript")]
        async fn load_script(&self, file: String, name: String, #[zbus(object_server)] server: &ObjectServer) -> i32 {
            let number = {
                let mut state = self.0.lock().unwrap();
                state.calls.push(format!("loadScript {name}"));
                if state.scripts.iter().any(|s| s.name == name) {
                    return -1;
                }
                state.scripts.len()
            };
            let object = ScriptObject { state: self.0.clone(), name: name.clone() };
            let has_object = server.at(format!("/Scripting/Script{number}"), object).await.unwrap().is_none();
            self.0.lock().unwrap().scripts.push(Script { name, file, number, has_object, running: false });
            number as i32
        }

        #[zbus(name = "unloadScript")]
        async fn unload_script(&self, name: String, #[zbus(object_server)] server: &ObjectServer) -> bool {
            let gone = {
                let mut state = self.0.lock().unwrap();
                state.calls.push(format!("unloadScript {name}"));
                let at = state.scripts.iter().position(|s| s.name == name);
                at.map(|i| state.scripts.remove(i))
            };
            let Some(script) = gone else { return false };
            if script.has_object {
                server.remove::<ScriptObject, _>(format!("/Scripting/Script{}", script.number)).await.unwrap();
            }
            true
        }

        /// Runs every loaded script that is not running yet.
        #[zbus(name = "start")]
        async fn start(&self) -> zbus::fdo::Result<()> {
            let names: Vec<String> = {
                let mut state = self.0.lock().unwrap();
                state.calls.push("start".into());
                if state.refuses_start {
                    return Err(zbus::fdo::Error::Failed("no".into()));
                }
                state.scripts.iter().map(|s| s.name.clone()).collect()
            };
            for name in names {
                run(&self.0, &name);
            }
            Ok(())
        }
    }

    /// What KWin has at /Scripting/Script<number>.
    struct ScriptObject {
        state: Shared,
        name: String,
    }

    #[zbus::interface(name = "org.kde.kwin.Script")]
    impl ScriptObject {
        #[zbus(name = "run")]
        async fn run(&self) {
            self.state.lock().unwrap().calls.push(format!("run {}", self.name));
            run(&self.state, &self.name);
        }
    }

    pub struct Kwin {
        state: Shared,
        _conn: Connection,
        /// Where the test has nexshot write its script; no other test uses it.
        pub file: PathBuf,
    }

    impl Drop for Kwin {
        fn drop(&mut self) {
            std::fs::remove_file(&self.file).ok();
        }
    }

    /// KWin and a connection to it, as nexshot has one to the session bus.
    pub fn pair() -> (Kwin, Connection) {
        let (ours, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
        let state = Shared::default();
        let kwin = zbus::connection::Builder::unix_stream(theirs)
            .server(zbus::Guid::generate())
            .p2p()
            .serve_at("/Scripting", Scripting(state.clone()))
            .build();
        let nexshot = zbus::connection::Builder::unix_stream(ours).p2p().build();
        let (kwin, nexshot) = zbus::block_on(futures_util::future::try_join(kwin, nexshot)).unwrap();
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let file = format!("nexshot-kwin-{}-{}.js", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        (Kwin { state, _conn: kwin, file: std::env::temp_dir().join(file) }, nexshot)
    }

    impl Kwin {
        /// The names of the loaded scripts.
        pub fn loaded(&self) -> Vec<String> {
            self.state.lock().unwrap().scripts.iter().map(|s| s.name.clone()).collect()
        }

        pub fn number(&self, name: &str) -> Option<usize> {
            self.state.lock().unwrap().scripts.iter().find(|s| s.name == name).map(|s| s.number)
        }

        /// The names of the scripts that started, in that order.
        pub fn started(&self) -> Vec<String> {
            self.state.lock().unwrap().started.iter().map(|(name, _)| name.clone()).collect()
        }

        /// What KWin read when the script started.
        pub fn source(&self, name: &str) -> Option<String> {
            self.state.lock().unwrap().started.iter().find(|(n, _)| n == name).map(|(_, source)| source.clone())
        }

        /// Has every script do this as soon as it runs, before KWin has answered `start`.
        pub fn when_a_script_starts(&self, act: impl Fn() + Send + 'static) {
            self.state.lock().unwrap().on_start = Some(Box::new(act));
        }

        /// From now on `start` fails.
        pub fn refuse_start(&self) {
            self.state.lock().unwrap().refuses_start = true;
        }

        /// Every call KWin got, in the order they came.
        pub fn calls(&self) -> Vec<String> {
            self.state.lock().unwrap().calls.clone()
        }
    }

    /// Another program loads a script of its own and starts it.
    pub async fn load(conn: &Connection, name: &str) -> i32 {
        let reply = conn
            .call_method(Some("org.kde.KWin"), "/Scripting", Some("org.kde.kwin.Scripting"), "loadScript", &("/nowhere.js", name))
            .await
            .unwrap();
        conn.call_method(Some("org.kde.KWin"), "/Scripting", Some("org.kde.kwin.Scripting"), "start", &()).await.unwrap();
        reply.body().deserialize().unwrap()
    }

    /// Another program takes its script away.
    pub async fn unload(conn: &Connection, name: &str) {
        conn.call_method(Some("org.kde.KWin"), "/Scripting", Some("org.kde.kwin.Scripting"), "unloadScript", &(name,)).await.unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Far longer than a test takes: a wait that ends sooner was ended.
    const LONG: Duration = Duration::from_secs(20);

    #[test]
    fn the_script_runs_though_its_number_belongs_to_another() {
        let (kwin, conn) = kwin::pair();
        zbus::block_on(async {
            // Two scripts of other programs; the older one goes, the newer one stays.
            assert_eq!(kwin::load(&conn, "older").await, 0);
            assert_eq!(kwin::load(&conn, "newer").await, 1);
            kwin::unload(&conn, "older").await;
            ask(&conn, &Awaited::default(), &kwin.file, LONG).await.unwrap();
        });
        assert_eq!(kwin.number("newer"), Some(1));
        assert_eq!(kwin.number(SCRIPT_NAME), Some(1), "KWin gives out a number that is taken");
        assert_eq!(kwin.started(), ["older", "newer", SCRIPT_NAME]);
        assert_eq!(kwin.source(SCRIPT_NAME).as_deref(), Some(SCRIPT));
    }

    #[test]
    fn a_script_kwin_does_not_start_is_taken_away_again() {
        let (kwin, conn) = kwin::pair();
        kwin.refuse_start();
        assert!(zbus::block_on(ask(&conn, &Awaited::default(), &kwin.file, LONG)).is_err());
        assert!(kwin.loaded().is_empty(), "{:?}", kwin.calls());
    }

    #[test]
    fn silence_from_kwin_is_noticed() {
        let (kwin, conn) = kwin::pair();
        let awaited = Awaited::default();
        // Nobody answers for the script.
        let wait = zbus::block_on(ask(&conn, &awaited, &kwin.file, Duration::from_millis(50))).unwrap();
        assert!(wait.join().unwrap());
        assert_eq!(kwin.started(), [SCRIPT_NAME]);
    }

    #[test]
    fn an_answer_that_comes_at_once_is_not_missed() {
        let (kwin, conn) = kwin::pair();
        let awaited = std::sync::Arc::new(Awaited::default());
        // The script answers while KWin still works on `start`.
        kwin.when_a_script_starts({
            let awaited = awaited.clone();
            move || awaited.done()
        });
        let wait = zbus::block_on(ask(&conn, &awaited, &kwin.file, LONG)).unwrap();
        assert!(!wait.join().unwrap());
    }

    #[test]
    fn a_new_request_ends_the_wait_of_the_one_before() {
        let (kwin, conn) = kwin::pair();
        let awaited = Awaited::default();
        let (first, second) = zbus::block_on(async {
            let first = ask(&conn, &awaited, &kwin.file, LONG).await.unwrap();
            (first, ask(&conn, &awaited, &kwin.file, LONG).await.unwrap())
        });
        assert!(!first.join().unwrap(), "the first wait is over and found nothing missing");
        // The script left from the first request made room for the second.
        assert_eq!(kwin.loaded(), [SCRIPT_NAME]);
        assert_eq!(kwin.started(), [SCRIPT_NAME, SCRIPT_NAME]);
        awaited.done();
        assert!(!second.join().unwrap());
    }

    #[test]
    fn the_list_is_read_and_junk_left_out() {
        let l = parse("0,0,1646,30;246.5,155,1152,748;x,1,2;5,5,0,10;");
        assert_eq!(l, [Win { x: 0.0, y: 0.0, w: 1646.0, h: 30.0 }, Win { x: 246.5, y: 155.0, w: 1152.0, h: 748.0 }]);
        assert!(parse("").is_empty());
    }

    #[test]
    fn sway_lists_visible_views_with_floating_ones_on_top() {
        let tree = serde_json::json!({
            "rect": {"x": 0, "y": 0, "width": 1920, "height": 1080},
            "nodes": [{"nodes": [
                {"pid": 10, "visible": true, "rect": {"x": 0, "y": 0, "width": 960, "height": 1080},
                 "floating_nodes": []},
                {"pid": 11, "visible": false, "rect": {"x": 960, "y": 0, "width": 960, "height": 1080}},
                {"pid": null, "rect": {"x": 1, "y": 1, "width": 5, "height": 5}}
            ], "floating_nodes": [
                {"pid": 12, "visible": true, "rect": {"x": 100, "y": 100, "width": 300, "height": 200}}
            ]},
            // A second output, met after the first one's floating window.
            {"nodes": [{"pid": 13, "visible": true, "rect": {"x": 1920, "y": 0, "width": 1280, "height": 1024}}]}]
        });
        let w = sway(&tree);
        let xs: Vec<f64> = w.iter().map(|w| w.x).collect();
        assert_eq!(xs, [0.0, 1920.0, 100.0], "floating windows lie on top");
        assert_eq!(w[2], Win { x: 100.0, y: 100.0, w: 300.0, h: 200.0 });
    }

    #[test]
    fn hyprland_lists_the_shown_workspaces_with_the_last_focused_on_top() {
        let monitors = serde_json::json!([{"activeWorkspace": {"id": 1}, "specialWorkspace": {"id": 0}}]);
        let clients = serde_json::json!([
            {"at": [10, 10], "size": [100, 100], "mapped": true, "hidden": false, "workspace": {"id": 1}, "floating": true, "focusHistoryID": 0},
            {"at": [20, 20], "size": [100, 100], "mapped": true, "hidden": false, "workspace": {"id": 1}, "floating": true, "focusHistoryID": 3},
            {"at": [0, 0], "size": [1920, 1080], "mapped": true, "hidden": false, "workspace": {"id": 1}, "floating": false, "focusHistoryID": 1},
            {"at": [0, 0], "size": [500, 500], "mapped": true, "hidden": false, "workspace": {"id": 2}, "floating": false},
            {"at": [0, 0], "size": [500, 500], "mapped": true, "hidden": true, "workspace": {"id": 1}}
        ]);
        let w = hyprland(&clients, &monitors);
        let xs: Vec<f64> = w.iter().map(|w| w.x).collect();
        assert_eq!(xs, [0.0, 20.0, 10.0]);
    }

    #[test]
    fn a_click_picks_the_top_window_or_the_screen() {
        let k = 1.75;
        let size = (2880, 1800);
        let wins = [
            Win { x: 0.0, y: 30.0, w: 1646.0, h: 999.0 },
            Win { x: 246.0, y: 155.0, w: 1152.0, h: 748.0 },
            Win { x: 0.0, y: 0.0, w: 1646.0, h: 30.0 },
        ];
        let at = |x: f64, y: f64| ((x * k) as i32, (y * k) as i32);
        // The window on top of the maximised one.
        let r = pick(&wins, (0, 0), (k, k), size, at(500.0, 500.0));
        assert_eq!((r.x, r.y), ((246.0 * k).floor() as i32, (155.0 * k).floor() as i32));
        assert_eq!((r.x + r.w, r.y + r.h), (((246.0 + 1152.0) * k).ceil() as i32, ((155.0 + 748.0) * k).ceil() as i32));
        // The maximised one beside it, the panel above.
        assert_eq!(pick(&wins, (0, 0), (k, k), size, at(100.0, 500.0)).y, (30.0 * k) as i32);
        assert_eq!(pick(&wins, (0, 0), (k, k), size, at(100.0, 10.0)).h, (30.0 * k).ceil() as i32);
        // Nothing there: the whole output.
        assert_eq!(pick(&[], (0, 0), (k, k), size, at(100.0, 10.0)), RectI { x: 0, y: 0, w: 2880, h: 1800 });
    }

    #[test]
    fn a_window_reaching_into_another_output_is_cut_to_this_one() {
        // A second output to the right, at scale 1; the window starts on the first.
        let wins = [Win { x: 1500.0, y: 100.0, w: 600.0, h: 400.0 }];
        let r = pick(&wins, (1646, 0), (1.0, 1.0), (1920, 1080), (50, 200));
        assert_eq!(r, RectI { x: 0, y: 100, w: 454, h: 400 });
    }
}
