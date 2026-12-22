//! Shared pieces of voks: the shape format, rectangles and colors, putting a window on a
//! screen as an overlay ("layer shell"), outlined regions, and a pid file so only one copy of a
//! program runs.
//!
//! Screen coordinates: x counts pixels from the left edge, y counts pixels down from the top.

pub mod chat;
pub mod hands;
pub mod pointer;
pub mod session;
pub mod voice;

use gtk4 as gtk;
use gtk::cairo;
use gtk::gdk;
use gtk::prelude::*;
use gtk4_layer_shell::{Layer, LayerShell};
use std::path::PathBuf;

// ---- colors ---------------------------------------------------------------------------------

/// A color as (red, green, blue), each from 0.0 to 1.0: the way cairo takes them.
pub type Color = (f64, f64, f64);

/// The one accent color for everything drawn on screen: a warm coral.
pub const ACCENT: Color = (0.85, 0.47, 0.34);
pub const BLACK: Color = (0.0, 0.0, 0.0);
pub const WHITE: Color = (1.0, 1.0, 1.0);

/// Pick up `color` with the pen. `opacity` goes from 0.0 (see-through) to 1.0 (solid).
///
/// The "pen" is cairo's drawing context (cairo calls it `Context`; most examples name it `cr`).
/// It remembers a color, a line width and the path being built, and paints with them.
pub fn set_color(pen: &cairo::Context, (red, green, blue): Color, opacity: f64) {
    pen.set_source_rgba(red, green, blue, opacity);
}

// ---- rectangles -------------------------------------------------------------------------------

/// A rectangle on the screen, by its four edges.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub left: f64,
    pub top: f64,
    pub right: f64,
    pub bottom: f64,
}

impl Rect {
    /// From its top-left corner and its size (how slurp and ImageMagick describe one).
    pub fn sized(left: f64, top: f64, width: f64, height: f64) -> Rect {
        Rect { left, top, right: left + width, bottom: top + height }
    }

    /// From any two opposite corners, in either order.
    pub fn corners(x1: f64, y1: f64, x2: f64, y2: f64) -> Rect {
        Rect { left: x1.min(x2), top: y1.min(y2), right: x1.max(x2), bottom: y1.max(y2) }
    }

    /// A rectangle with no size: just one point.
    pub fn point(x: f64, y: f64) -> Rect {
        Rect { left: x, top: y, right: x, bottom: y }
    }

    pub fn width(&self) -> f64 {
        self.right - self.left
    }

    pub fn height(&self) -> f64 {
        self.bottom - self.top
    }

    pub fn is_point(&self) -> bool {
        self.width() == 0.0 && self.height() == 0.0
    }

    /// The same rectangle, `by` pixels bigger on every side.
    pub fn grown(&self, by: f64) -> Rect {
        Rect { left: self.left - by, top: self.top - by, right: self.right + by, bottom: self.bottom + by }
    }

    /// The smallest rectangle around both this one and `other`.
    pub fn around(&self, other: Rect) -> Rect {
        Rect {
            left: self.left.min(other.left),
            top: self.top.min(other.top),
            right: self.right.max(other.right),
            bottom: self.bottom.max(other.bottom),
        }
    }
}

// ---- shapes -------------------------------------------------------------------------------

/// One thing to draw. Coordinates are screen pixels.
///
/// A Rust `enum` is "one of these kinds", and each kind carries its own fields.
/// `match` on it (see `draw()` in ink.rs) makes you handle every kind.
#[derive(Debug, Clone, PartialEq)]
pub enum Shape {
    Circle { center_x: f64, center_y: f64, radius: f64, label: String },
    Box { left: f64, top: f64, right: f64, bottom: f64, label: String },
    Arrow { from_x: f64, from_y: f64, to_x: f64, to_y: f64, label: String },
    Text { center_x: f64, center_y: f64, label: String },
}

/// Parse "circle:X,Y,R:label", "box:X1,Y1,X2,Y2:label", "arrow:X1,Y1,X2,Y2:label" or
/// "text:X,Y:label". The label is optional (except for text) and may itself contain ':'.
pub fn parse(arg: &str) -> Result<Shape, String> {
    // "circle:10,20,5:Object tab" -> kind "circle", numbers "10,20,5", label "Object tab".
    // split_once cuts at the first ':' only, so a ':' inside the label stays in the label.
    let (kind, rest) = arg.split_once(':').unwrap_or((arg, ""));
    let (number_text, label) = rest.split_once(':').unwrap_or((rest, ""));
    let label = label.to_string();
    // Turn "10,20,5" into [10.0, 20.0, 5.0]. Collecting into a Result stops at the first
    // bad number, and `?` hands that error straight back to whoever called parse().
    let n: Vec<f64> = number_text // short name on purpose: n[0], n[1]… below read like a formula
        .split(',')
        .map(|text| text.trim().parse::<f64>().map_err(|_| format!("{text:?} is not a number")))
        .collect::<Result<_, _>>()?;
    let needed = match kind {
        "circle" => 3,
        "box" | "arrow" => 4,
        "text" => 2,
        _ => return Err(format!("unknown shape {kind:?}")),
    };
    if n.len() != needed {
        return Err(format!("{kind} needs {needed} numbers, got {}", n.len()));
    }
    Ok(match kind {
        "circle" => Shape::Circle { center_x: n[0], center_y: n[1], radius: n[2], label },
        "box" => Shape::Box { left: n[0], top: n[1], right: n[2], bottom: n[3], label },
        "arrow" => Shape::Arrow { from_x: n[0], from_y: n[1], to_x: n[2], to_y: n[3], label },
        _ => Shape::Text { center_x: n[0], center_y: n[1], label },
    })
}

/// Turn a shape back into its text form, moved from screenshot pixels to screen pixels.
///
/// Claude sees a shrunk (and maybe cropped) screenshot, so its numbers are in that picture's
/// pixels. Every number is multiplied by `scale` (how much the picture was shrunk), then points
/// are shifted by `offset` (where the crop starts on the screen). A radius is a length, not a
/// point, so it is only scaled.
pub fn to_screen(arg: &str, scale: f64, offset: (f64, f64)) -> Option<String> {
    let (offset_x, offset_y) = offset;
    let screen_x = |picture_x: f64| (picture_x * scale + offset_x).round().to_string();
    let screen_y = |picture_y: f64| (picture_y * scale + offset_y).round().to_string();
    let length = |picture_length: f64| (picture_length * scale).round().to_string();
    let text = |kind: &str, numbers: Vec<String>, label: &str| {
        let numbers = numbers.join(",");
        if label.is_empty() { format!("{kind}:{numbers}") } else { format!("{kind}:{numbers}:{label}") }
    };
    // `.ok()?` turns a parse error into "nothing": a shape we can't read is skipped.
    Some(match parse(arg).ok()? {
        Shape::Circle { center_x, center_y, radius, label } => {
            text("circle", vec![screen_x(center_x), screen_y(center_y), length(radius)], &label)
        }
        Shape::Box { left, top, right, bottom, label } => {
            text("box", vec![screen_x(left), screen_y(top), screen_x(right), screen_y(bottom)], &label)
        }
        Shape::Arrow { from_x, from_y, to_x, to_y, label } => {
            text("arrow", vec![screen_x(from_x), screen_y(from_y), screen_x(to_x), screen_y(to_y)], &label)
        }
        Shape::Text { center_x, center_y, label } => text("text", vec![screen_x(center_x), screen_y(center_y)], &label),
    })
}

/// Read `slurp -f "%o %X %Y %W %H"` output, like "DP-4 10 20 300 400": the part of one screen the
/// user outlined. Gives the screen's name and the rectangle on it, or None for a click, Esc or junk.
pub fn parse_region(slurp_output: &str) -> Option<(String, Rect)> {
    let mut words = slurp_output.split_whitespace();
    let screen = words.next()?.to_string();
    // Collecting into an Option gives None if any word isn't a number.
    let numbers: Vec<f64> = words.map(|word| word.parse().ok()).collect::<Option<_>>()?;
    match numbers[..] {
        // A slice pattern: exactly four numbers, and a real size (a plain click has none).
        [left, top, width, height] if width > 0.0 && height > 0.0 => {
            Some((screen, Rect::sized(left, top, width, height)))
        }
        _ => None,
    }
}

// ---- overlay windows ------------------------------------------------------------------------

/// Make `window` an overlay above every normal window (a "layer shell" surface).
pub fn make_overlay(window: &gtk::ApplicationWindow) {
    window.init_layer_shell();
    window.set_layer(Layer::Overlay);
}

/// Put an overlay window on the screen called `name` (like "DP-4"). Returns false if no such screen.
pub fn put_on_screen(window: &gtk::ApplicationWindow, name: &str) -> bool {
    let Some(display) = gdk::Display::default() else { return false };
    let monitors = display.monitors();
    for i in 0..monitors.n_items() {
        // The list holds plain objects; `and_downcast` checks each really is a Monitor.
        let Some(monitor) = monitors.item(i).and_downcast::<gdk::Monitor>() else { continue };
        if monitor.connector().as_deref() == Some(name) {
            window.set_monitor(Some(&monitor));
            return true;
        }
    }
    false
}

/// The screen niri says you are working on, like "DP-5".
pub fn focused_screen() -> Option<String> {
    let out = std::process::Command::new("niri").args(["msg", "-j", "focused-output"]).output().ok()?;
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    json["name"].as_str().map(str::to_string)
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

/// A file in this login's private run folder, like /run/user/1000/voks.region.
pub fn run_file(name: &str) -> PathBuf {
    let uid = std::fs::metadata("/proc/self").map(|info| std::os::unix::fs::MetadataExt::uid(&info)).unwrap_or(1000);
    PathBuf::from(format!("/run/user/{uid}/{name}"))
}

/// A file that's kept across restarts, like ~/.local/state/voks-chat.jsonl.
pub fn state_file(name: &str) -> PathBuf {
    let home = || PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/state");
    std::env::var_os("XDG_STATE_HOME").map_or_else(home, PathBuf::from).join(name)
}

/// Where a program keeps its pid, like /run/user/1000/ink.pid.
pub fn pid_file(name: &str) -> PathBuf {
    run_file(&format!("{name}.pid"))
}

/// The pid in `file`, but only if that process is still a copy of `program`
/// (a pid can be reused by something else after the program exits).
pub fn running_pid(file: &PathBuf, program: &str) -> Option<i32> {
    let pid: i32 = std::fs::read_to_string(file).ok()?.trim().parse().ok()?;
    // /proc/<pid>/cmdline holds the command's words, split by zero bytes; the first is the program.
    let cmdline = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    let argv0 = String::from_utf8_lossy(cmdline.split(|byte| *byte == 0).next()?).to_string();
    let name = argv0.rsplit('/').next()?; // "/path/to/ink" -> "ink"
    let me = std::process::id() as i32;
    (pid != me && name == program).then_some(pid)
}

/// Send a signal to a process (SIGTERM = 15, SIGUSR1 = 10).
pub fn signal(pid: i32, sig: i32) -> bool {
    std::process::Command::new("kill").args([format!("-{sig}"), pid.to_string()]).status().is_ok_and(|status| status.success())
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
    let exe = std::env::current_exe().map(|path| path.into_os_string()).unwrap_or(me.into());
    // exec() replaces this program with the new run; it only comes back if that failed.
    let err = std::process::Command::new(exe).args(args).env("LD_PRELOAD", LIB).exec();
    eprintln!("could not restart with the layer-shell library: {err}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_shapes() {
        assert_eq!(parse("circle:1,2,3:Object tab").unwrap(),
                   Shape::Circle { center_x: 1.0, center_y: 2.0, radius: 3.0, label: "Object tab".into() });
        assert_eq!(parse("box:1,2,3,4").unwrap(),
                   Shape::Box { left: 1.0, top: 2.0, right: 3.0, bottom: 4.0, label: String::new() });
        assert_eq!(parse("text:5,6:hi:there").unwrap(),
                   Shape::Text { center_x: 5.0, center_y: 6.0, label: "hi:there".into() });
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
        assert_eq!(parse_region("DP-4 10 20 300 400\n"), Some(("DP-4".into(), Rect::sized(10.0, 20.0, 300.0, 400.0))));
        assert_eq!(parse_region("DP-4 10 20 0 400"), None); // a click, not a drag
        assert_eq!(parse_region("DP-4 10 20"), None);
        assert_eq!(parse_region(""), None);
    }

    #[test]
    fn rects() {
        let r = Rect::corners(30.0, 40.0, 10.0, 20.0); // corners in the "wrong" order
        assert_eq!(r, Rect { left: 10.0, top: 20.0, right: 30.0, bottom: 40.0 });
        assert_eq!((r.width(), r.height()), (20.0, 20.0));
        assert_eq!(r.grown(5.0), Rect { left: 5.0, top: 15.0, right: 35.0, bottom: 45.0 });
        assert_eq!(r.around(Rect::point(50.0, 0.0)), Rect { left: 10.0, top: 0.0, right: 50.0, bottom: 40.0 });
        assert!(Rect::point(1.0, 2.0).is_point() && !r.is_point());
    }
}
