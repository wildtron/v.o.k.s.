//! Shared pieces of screen-ink: the shape format, putting a window on a screen as an
//! overlay ("layer shell"), outlined regions, and a pid file so only one copy of a program runs.

use gtk4 as gtk;
use gtk::gdk;
use gtk::prelude::*;
use gtk4_layer_shell::{Layer, LayerShell};
use std::path::PathBuf;

/// The one accent color for everything drawn on screen: a warm coral.
pub const ACCENT: (f64, f64, f64) = (0.85, 0.47, 0.34);

// ---- shapes -------------------------------------------------------------------------------

/// One thing to draw. Coordinates are screen pixels.
#[derive(Debug, Clone, PartialEq)]
pub enum Shape {
    Circle { x: f64, y: f64, r: f64, label: String },
    Box { x1: f64, y1: f64, x2: f64, y2: f64, label: String },
    Arrow { x1: f64, y1: f64, x2: f64, y2: f64, label: String },
    Text { x: f64, y: f64, label: String },
}

/// Parse "circle:X,Y,R:label", "box:X1,Y1,X2,Y2:label", "arrow:X1,Y1,X2,Y2:label" or
/// "text:X,Y:label". The label is optional (except for text) and may itself contain ':'.
pub fn parse(arg: &str) -> Result<Shape, String> {
    let (kind, rest) = arg.split_once(':').unwrap_or((arg, ""));
    let (nums, label) = rest.split_once(':').unwrap_or((rest, ""));
    let label = label.to_string();
    let v: Vec<f64> = nums
        .split(',')
        .map(|n| n.trim().parse::<f64>().map_err(|_| format!("{n:?} is not a number")))
        .collect::<Result<_, _>>()?;
    let need = match kind {
        "circle" => 3,
        "box" | "arrow" => 4,
        "text" => 2,
        _ => return Err(format!("unknown shape {kind:?}")),
    };
    if v.len() != need {
        return Err(format!("{kind} needs {need} numbers, got {}", v.len()));
    }
    Ok(match kind {
        "circle" => Shape::Circle { x: v[0], y: v[1], r: v[2], label },
        "box" => Shape::Box { x1: v[0], y1: v[1], x2: v[2], y2: v[3], label },
        "arrow" => Shape::Arrow { x1: v[0], y1: v[1], x2: v[2], y2: v[3], label },
        _ => Shape::Text { x: v[0], y: v[1], label },
    })
}

/// Turn a shape back into its text form, moved from screenshot pixels to screen pixels:
/// every number times `k`, then points shifted by `(dx, dy)` (where a cropped screenshot starts).
pub fn to_screen(arg: &str, k: f64, (dx, dy): (f64, f64)) -> Option<String> {
    let x = |v: f64| (v * k + dx).round().to_string();
    let y = |v: f64| (v * k + dy).round().to_string();
    let with = |kind: &str, nums: Vec<String>, label: &str| {
        let nums = nums.join(",");
        if label.is_empty() { format!("{kind}:{nums}") } else { format!("{kind}:{nums}:{label}") }
    };
    Some(match parse(arg).ok()? {
        Shape::Circle { x: cx, y: cy, r, label } => with("circle", vec![x(cx), y(cy), (r * k).round().to_string()], &label),
        Shape::Box { x1, y1, x2, y2, label } => with("box", vec![x(x1), y(y1), x(x2), y(y2)], &label),
        Shape::Arrow { x1, y1, x2, y2, label } => with("arrow", vec![x(x1), y(y1), x(x2), y(y2)], &label),
        Shape::Text { x: tx, y: ty, label } => with("text", vec![x(tx), y(ty)], &label),
    })
}

/// A part of one screen the user outlined: the screen's name and x, y, width, height on it.
pub type Region = (String, (i32, i32, i32, i32));

/// Read `slurp -f "%o %X %Y %W %H"` output, like "DP-4 10 20 300 400".
pub fn parse_region(s: &str) -> Option<Region> {
    let mut parts = s.split_whitespace();
    let screen = parts.next()?.to_string();
    let n: Vec<i32> = parts.map(|p| p.parse().ok()).collect::<Option<_>>()?;
    match n[..] {
        [x, y, w, h] if w > 0 && h > 0 => Some((screen, (x, y, w, h))),
        _ => None,
    }
}

// ---- overlay windows ------------------------------------------------------------------------

/// Make `win` an overlay above every normal window (a "layer shell" surface).
pub fn make_overlay(win: &gtk::ApplicationWindow) {
    win.init_layer_shell();
    win.set_layer(Layer::Overlay);
}

/// Put an overlay window on the screen called `name` (like "DP-4"). Returns false if no such screen.
pub fn put_on_screen(win: &gtk::ApplicationWindow, name: &str) -> bool {
    let Some(display) = gdk::Display::default() else { return false };
    let monitors = display.monitors();
    for i in 0..monitors.n_items() {
        let Some(m) = monitors.item(i).and_downcast::<gdk::Monitor>() else { continue };
        if m.connector().as_deref() == Some(name) {
            win.set_monitor(Some(&m));
            return true;
        }
    }
    false
}

/// The screen niri says you are working on, like "DP-5".
pub fn focused_screen() -> Option<String> {
    let out = std::process::Command::new("niri").args(["msg", "-j", "focused-output"]).output().ok()?;
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    v["name"].as_str().map(str::to_string)
}

/// Load a style sheet for every window of this program.
pub fn add_css(css: &str) {
    let provider = gtk::CssProvider::new();
    provider.load_from_string(css);
    if let Some(display) = gdk::Display::default() {
        gtk::style_context_add_provider_for_display(&display, &provider, 800);
    }
}

// ---- pid files -----------------------------------------------------------------------------

/// A file in this login's private run folder, like /run/user/1000/screen-ink.region.
pub fn run_file(name: &str) -> PathBuf {
    let uid = std::fs::metadata("/proc/self").map(|m| std::os::unix::fs::MetadataExt::uid(&m)).unwrap_or(1000);
    PathBuf::from(format!("/run/user/{uid}/{name}"))
}

/// Where a program keeps its pid, like /run/user/1000/screen-ink.pid.
pub fn pid_file(name: &str) -> PathBuf {
    run_file(&format!("{name}.pid"))
}

/// The pid in `file`, but only if that process is still a copy of `program`
/// (a pid can be reused by something else after the program exits).
pub fn running_pid(file: &PathBuf, program: &str) -> Option<i32> {
    let pid: i32 = std::fs::read_to_string(file).ok()?.trim().parse().ok()?;
    let cmdline = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    let argv0 = String::from_utf8_lossy(cmdline.split(|b| *b == 0).next()?).to_string();
    let name = argv0.rsplit('/').next()?; // "/path/to/ink" -> "ink"
    let me = std::process::id() as i32;
    (pid != me && name == program).then_some(pid)
}

/// Send a signal to a process (SIGTERM = 15, SIGUSR1 = 10).
pub fn signal(pid: i32, sig: i32) -> bool {
    std::process::Command::new("kill").args([format!("-{sig}"), pid.to_string()]).status().is_ok_and(|s| s.success())
}

// ---- start-up --------------------------------------------------------------------------------

/// The layer-shell library has to load before libwayland-client, or windows come up as
/// ordinary windows. Re-run this program once with it preloaded.
pub fn preload_layer_shell() {
    const LIB: &str = "/usr/lib64/libgtk4-layer-shell.so";
    if std::env::var("LD_PRELOAD").unwrap_or_default().contains(LIB) {
        return;
    }
    use std::os::unix::process::CommandExt;
    let mut args = std::env::args();
    let me = args.next().unwrap_or_default();
    let exe = std::env::current_exe().map(|p| p.into_os_string()).unwrap_or(me.into());
    let err = std::process::Command::new(exe).args(args).env("LD_PRELOAD", LIB).exec();
    eprintln!("could not restart with the layer-shell library: {err}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_shapes() {
        assert_eq!(parse("circle:1,2,3:Object tab").unwrap(),
                   Shape::Circle { x: 1.0, y: 2.0, r: 3.0, label: "Object tab".into() });
        assert_eq!(parse("box:1,2,3,4").unwrap(),
                   Shape::Box { x1: 1.0, y1: 2.0, x2: 3.0, y2: 4.0, label: String::new() });
        assert_eq!(parse("text:5,6:hi:there").unwrap(),
                   Shape::Text { x: 5.0, y: 6.0, label: "hi:there".into() });
    }

    #[test]
    fn rejects_bad_shapes() {
        for bad in ["circle:1,2", "blob:1,2,3", "box:1,x,3,4"] {
            assert!(parse(bad).is_err(), "{bad} should fail");
        }
    }

    #[test]
    fn moves_shapes_to_the_screen() {
        assert_eq!(to_screen("circle:10,20,5:Overlays", 2.0, (0.0, 0.0)).as_deref(), Some("circle:20,40,10:Overlays"));
        assert_eq!(to_screen("box:1,2,3,4", 2.0, (0.0, 0.0)).as_deref(), Some("box:2,4,6,8"));
        assert_eq!(to_screen("blob:1,2", 2.0, (0.0, 0.0)), None);
        // from a crop at (100, 50): points move, a radius only scales
        assert_eq!(to_screen("circle:10,20,5:x", 2.0, (100.0, 50.0)).as_deref(), Some("circle:120,90,10:x"));
        assert_eq!(to_screen("arrow:1,2,3,4", 1.0, (100.0, 50.0)).as_deref(), Some("arrow:101,52,103,54"));
    }

    #[test]
    fn reads_a_region() {
        assert_eq!(parse_region("DP-4 10 20 300 400\n"), Some(("DP-4".into(), (10, 20, 300, 400))));
        assert_eq!(parse_region("DP-4 10 20 0 400"), None); // a click, not a drag
        assert_eq!(parse_region("DP-4 10 20"), None);
        assert_eq!(parse_region(""), None);
    }
}
