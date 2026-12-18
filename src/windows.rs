//! Where the windows are, so a click can pick one. On KDE a small KWin script
//! lists the visible windows, top one last, and hands the list back over
//! nexshot's own bus name. Sway and Hyprland tell it through `swaymsg` and
//! `hyprctl`. Elsewhere (GNOME) the list stays empty and a click picks the
//! whole screen.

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

/// Asks KWin to run the script; the answer comes as a call of `Windows`.
pub async fn ask_kwin(conn: &Connection) -> anyhow::Result<()> {
    let dir = dirs::runtime_dir().unwrap_or_else(std::env::temp_dir);
    let path = dir.join("nexshot-windows.js");
    std::fs::write(&path, SCRIPT)?;
    let path = path.to_string_lossy().into_owned();
    unload(conn).await;
    let reply = conn
        .call_method(Some("org.kde.KWin"), "/Scripting", Some("org.kde.kwin.Scripting"), "loadScript", &(path, SCRIPT_NAME))
        .await?;
    let id: i32 = reply.body().deserialize()?;
    anyhow::ensure!(id >= 0, "KWin did not load the script");
    let object = format!("/Scripting/Script{id}");
    conn.call_method(Some("org.kde.KWin"), object.as_str(), Some("org.kde.kwin.Script"), "run", &()).await?;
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

#[cfg(test)]
mod tests {
    use super::*;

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
