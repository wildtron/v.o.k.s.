//! Doing things on the desktop: opening apps, handling windows, clicking and typing.
//!
//! Claude only *suggests* actions, as JSON from a short list; this file carries them out. The safety
//! rules are here on purpose, not in Claude's instructions: whatever a web page on screen says,
//! `needs_ok()` still makes voks ask you first, and `off_limits()` still keeps it out of work windows.

use crate::Rect;
use gtk4::gio;
use gtk4::gio::prelude::*;
use serde_json::Value;
use std::process::Command;
use std::time::Duration;

/// One thing to do.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    OpenApp(String),
    OpenPage(String),
    FocusWindow(u64),
    CloseWindow(u64),
    MoveWindow { window: u64, workspace: String },
    Click { x: f64, y: f64, button: Button, times: u32 },
    Scroll { x: f64, y: f64, down: bool },
    Type(String),
    Key(String), // like "ctrl+t"
    Run(String), // a shell command
    Wait,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Button {
    Left,
    Right,
}

/// How Claude is told about them. One line each: the names match `Action::read`.
pub const LIST: &str = "open_app text=name | open_page text=url | focus_window window=id | close_window window=id |
move_window window=id text=workspace name | click x y | double_click x y | right_click x y | scroll x y text=up or down |
type text (into whatever has the keyboard: click the field first) | key text like Enter, ctrl+t | run text=shell command | wait";

impl Action {
    /// Read one action from Claude's JSON. `scale` and `crop` turn its picture's pixels into the screen's.
    pub fn read(json: &Value, scale: f64, crop: Rect) -> Result<Action, String> {
        let text = || json["text"].as_str().map(str::trim).filter(|text| !text.is_empty()).map(str::to_string).ok_or("no text");
        let window = || json["window"].as_u64().ok_or("no window");
        let at = || -> Result<(f64, f64), String> {
            let (x, y) = (json["x"].as_f64().ok_or("no x")?, json["y"].as_f64().ok_or("no y")?);
            let (x, y) = (crop.left + x * scale, crop.top + y * scale);
            let inside = (crop.left..=crop.right).contains(&x) && (crop.top..=crop.bottom).contains(&y);
            if inside { Ok((x, y)) } else { Err(format!("{x:.0},{y:.0} is off the screen")) }
        };
        let click = |button, times| at().map(|(x, y)| Action::Click { x, y, button, times });
        Ok(match json["do"].as_str().unwrap_or_default() {
            "open_app" => Action::OpenApp(text()?),
            "open_page" => {
                let page = text()?;
                // Only web pages: "file:" and the like could open anything.
                if !page.starts_with("https://") && !page.starts_with("http://") {
                    return Err(format!("{page} isn't a web address"));
                }
                Action::OpenPage(page)
            }
            "focus_window" => Action::FocusWindow(window()?),
            "close_window" => Action::CloseWindow(window()?),
            "move_window" => Action::MoveWindow { window: window()?, workspace: text()? },
            "click" => click(Button::Left, 1)?,
            "double_click" => click(Button::Left, 2)?,
            "right_click" => click(Button::Right, 1)?,
            "scroll" => at().map(|(x, y)| Action::Scroll { x, y, down: json["text"] != "up" })?,
            // A line break would press Enter, which has to be asked for by itself.
            "type" => Action::Type(text()?.replace(['\n', '\r'], " ")),
            "key" => Action::Key(text()?),
            "run" => Action::Run(text()?),
            "wait" => Action::Wait,
            other => return Err(format!("unknown action {other:?}")),
        })
    }

    /// Must voks ask first, whatever Claude thinks? `in_terminal`: is a terminal in front, where Enter runs things?
    pub fn needs_ok(&self, in_terminal: bool) -> bool {
        match self {
            Action::Run(_) | Action::CloseWindow(_) => true,
            Action::Key(keys) => {
                let keys = keys.to_lowercase();
                let last = keys.rsplit('+').next().unwrap_or_default().trim();
                let enter = ["enter", "return", "kp_enter"].contains(&last);
                let closes = keys.contains('+') && ["q", "w", "f4"].contains(&last);
                last == "delete" || closes || (in_terminal && (enter || keys.contains("ctrl")))
            }
            _ => false,
        }
    }

    /// In plain words, to follow "May I" or "I'll".
    pub fn describe(&self, windows: &[Window]) -> String {
        let name = |id: &u64| windows.iter().find(|window| window.id == *id).map_or("a window".into(), |window| format!("\"{}\"", window.title));
        match self {
            Action::OpenApp(app) => format!("open {app}"),
            Action::OpenPage(page) => format!("open {page}"),
            Action::FocusWindow(id) => format!("switch to {}", name(id)),
            Action::CloseWindow(id) => format!("close {}", name(id)),
            Action::MoveWindow { window, workspace } => format!("move {} to {workspace}", name(window)),
            Action::Click { x, y, button: Button::Right, .. } => format!("right-click at {x:.0},{y:.0}"),
            Action::Click { x, y, times: 2, .. } => format!("double-click at {x:.0},{y:.0}"),
            Action::Click { x, y, .. } => format!("click at {x:.0},{y:.0}"),
            Action::Scroll { down, .. } => format!("scroll {}", if *down { "down" } else { "up" }),
            Action::Type(text) => format!("type \"{text}\""),
            Action::Key(keys) => format!("press {keys}"),
            Action::Run(command) => format!("run this command: {command}"),
            Action::Wait => "wait a moment".into(),
        }
    }

    /// Do it, on `screen` (like "DP-4"). Slow: run it on another thread.
    pub fn carry_out(&self, screen: &str, windows: &[Window]) -> Result<(), String> {
        let known = |id: &u64| windows.iter().any(|window| window.id == *id).then_some(()).ok_or("there's no such window");
        match self {
            Action::OpenApp(app) => {
                let id = find_app(app).ok_or_else(|| format!("there's no app called {app}"))?;
                niri(&["action", "spawn", "--", "gtk-launch", &id])
            }
            // The everyday Chrome is for work here, so web pages go to the personal one.
            Action::OpenPage(page) => niri(&["action", "spawn", "--", "chrome-personal.sh", page]),
            Action::FocusWindow(id) => known(id).map_err(String::from).and_then(|()| niri(&["action", "focus-window", "--id", &id.to_string()])),
            Action::CloseWindow(id) => known(id).map_err(String::from).and_then(|()| niri(&["action", "close-window", "--id", &id.to_string()])),
            Action::MoveWindow { window, workspace } => {
                known(window)?;
                if is_work(workspace) {
                    return Err("that's a work workspace, and I stay out of those".into());
                }
                niri(&["action", "move-window-to-workspace", "--window-id", &window.to_string(), workspace])
            }
            Action::Click { x, y, button, times } => off_limits(screen).and_then(|()| crate::pointer::click(screen, (*x, *y), *button, *times)),
            Action::Scroll { x, y, down } => off_limits(screen).and_then(|()| crate::pointer::scroll(screen, (*x, *y), *down)),
            Action::Type(text) => off_limits(screen).and_then(|()| crate::session::type_anywhere(text)),
            Action::Key(keys) => off_limits(screen).and_then(|()| press(keys)),
            Action::Run(command) => run(command),
            Action::Wait => {
                std::thread::sleep(Duration::from_secs(2));
                Ok(())
            }
        }
    }
}

/// An open window, as niri tells it.
#[derive(Debug, Clone, PartialEq)]
pub struct Window {
    pub id: u64,
    pub app: String,
    pub title: String,
    pub workspace: String,
    pub focused: bool,
}

/// Ask niri something, as JSON.
fn niri_json(what: &str) -> Vec<Value> {
    let out = Command::new("niri").args(["msg", "-j", what]).env_remove("LD_PRELOAD").output();
    out.ok().and_then(|out| serde_json::from_slice(&out.stdout).ok()).unwrap_or_default()
}

/// Tell niri to do something.
fn niri(args: &[&str]) -> Result<(), String> {
    let out = Command::new("niri").arg("msg").args(args).env_remove("LD_PRELOAD").output().map_err(|problem| problem.to_string())?;
    if out.status.success() { Ok(()) } else { Err(String::from_utf8_lossy(&out.stderr).trim().to_string()) }
}

/// Is this workspace or program for work? Voks is personal: it never acts there.
fn is_work(name: &str) -> bool {
    name.ends_with("-Work") || ["tmux-work", "google-chrome", "chrome-automation"].contains(&name)
}

/// The windows voks may work with.
pub fn windows() -> Vec<Window> {
    let workspaces = niri_json("workspaces");
    let name_of = |id: &Value| {
        let found = workspaces.iter().find(|workspace| workspace["id"] == *id);
        found.and_then(|workspace| workspace["name"].as_str().or(workspace["output"].as_str())).unwrap_or_default().to_string()
    };
    let window = |window: &Value| {
        Some(Window {
            id: window["id"].as_u64()?,
            app: window["app_id"].as_str().unwrap_or_default().into(),
            title: window["title"].as_str().unwrap_or_default().chars().take(50).collect(),
            workspace: name_of(&window["workspace_id"]),
            focused: window["is_focused"] == true,
        })
    };
    niri_json("windows").iter().filter_map(window).filter(|window| !is_work(&window.workspace) && !is_work(&window.app)).collect()
}

/// Is a terminal in front?
pub fn in_terminal(windows: &[Window]) -> bool {
    let terminals = ["alacritty", "tmux", "foot", "kitty", "ghostty", "wezterm", "konsole", "xterm"];
    windows.iter().any(|window| window.focused && terminals.iter().any(|name| window.app.to_lowercase().contains(name)))
}

/// Refuse to click or type if `screen` is showing work.
fn off_limits(screen: &str) -> Result<(), String> {
    let shown: Vec<Value> = niri_json("workspaces")
        .into_iter()
        .filter(|workspace| workspace["output"] == screen && workspace["is_active"] == true)
        .collect();
    let work_here = shown.iter().any(|workspace| workspace["name"].as_str().is_some_and(is_work))
        || niri_json("windows").iter().any(|window| {
            window["app_id"].as_str().is_some_and(is_work) && shown.iter().any(|workspace| workspace["id"] == window["workspace_id"])
        });
    if work_here { Err("there's a work window on this screen, and I stay out of those".into()) } else { Ok(()) }
}

/// The installed app that best fits a name like "calculator": its desktop file's id.
fn find_app(name: &str) -> Option<String> {
    let wanted = name.to_lowercase();
    if ["chrome", "browser", "web browser", "google chrome"].contains(&wanted.as_str()) {
        return Some("chrome-personal".into()); // the other one is for work
    }
    let mut found: Vec<(u32, usize, String)> = gio::AppInfo::all()
        .into_iter()
        .filter(|app| app.should_show())
        .filter_map(|app| {
            let title = app.name().to_lowercase();
            let id = app.id()?.trim_end_matches(".desktop").to_string();
            let rank = if title == wanted { 0 } else if title.starts_with(&wanted) { 1 } else if title.contains(&wanted) { 2 } else if id.to_lowercase().contains(&wanted) { 3 } else { return None };
            (!title.ends_with(" work") && !is_work(&id)).then_some((rank, title.len(), id))
        })
        .collect();
    found.sort(); // best fit first, then the shortest name
    found.into_iter().next().map(|(_, _, id)| id)
}

/// Press keys like "ctrl+shift+t" or "Enter".
fn press(keys: &str) -> Result<(), String> {
    let args = key_args(keys)?;
    let out = Command::new("wtype").args(&args).env_remove("LD_PRELOAD").status().map_err(|problem| problem.to_string())?;
    if out.success() { Ok(()) } else { Err(format!("couldn't press {keys}")) }
}

/// "ctrl+t" as wtype wants it: hold ctrl, tap t, let go of ctrl.
fn key_args(keys: &str) -> Result<Vec<String>, String> {
    let mut parts: Vec<&str> = keys.split('+').map(str::trim).collect();
    let last = parts.pop().filter(|key| !key.is_empty()).ok_or("no key")?;
    let mut held = vec![];
    for part in parts {
        held.push(match part.to_lowercase().as_str() {
            "ctrl" | "control" => "ctrl",
            "shift" => "shift",
            "alt" => "alt",
            // "super" is left out: those keys are niri's own, and voks has its own ways to do that.
            other => return Err(format!("can't hold {other}")),
        });
    }
    let key = match last.to_lowercase().as_str() {
        "enter" => "Return".to_string(),
        "esc" => "Escape".to_string(),
        "space" => "space".to_string(),
        "pageup" => "Prior".to_string(),
        "pagedown" => "Next".to_string(),
        "backspace" => "BackSpace".to_string(),
        "tab" | "delete" | "home" | "end" | "up" | "down" | "left" | "right" | "escape" | "return" => {
            last[..1].to_uppercase() + &last[1..].to_lowercase()
        }
        _ if last.chars().all(|letter| letter.is_ascii_alphanumeric() || letter == '_') => last.to_string(),
        _ => return Err(format!("no key called {last}")),
    };
    let hold = held.iter().flat_map(|name| ["-M".to_string(), name.to_string()]);
    let let_go = held.iter().rev().flat_map(|name| ["-m".to_string(), name.to_string()]);
    Ok(hold.chain(["-k".to_string(), key]).chain(let_go).collect())
}

/// Run a shell command (after you said yes). Programs that stay open are fine: it only waits a little.
fn run(command: &str) -> Result<(), String> {
    let mut child = Command::new("timeout")
        .args(["--kill-after=5", "120", "sh", "-c", command])
        .env_remove("LD_PRELOAD")
        .current_dir(std::env::var_os("HOME").unwrap_or_default())
        .stdin(std::process::Stdio::null())
        .spawn()
        .map_err(|problem| problem.to_string())?;
    let status = child.wait().map_err(|problem| problem.to_string())?;
    if status.success() { Ok(()) } else { Err(format!("the command ended with {status}")) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn read(json: Value) -> Result<Action, String> {
        Action::read(&json, 2.0, Rect::sized(100.0, 50.0, 1000.0, 800.0))
    }

    #[test]
    fn reads_actions() {
        assert_eq!(read(json!({"do": "click", "x": 10, "y": 20})), Ok(Action::Click { x: 120.0, y: 90.0, button: Button::Left, times: 1 }));
        assert_eq!(read(json!({"do": "open_app", "text": "Blender"})), Ok(Action::OpenApp("Blender".into())));
        assert_eq!(read(json!({"do": "type", "text": "rm -rf x\nyes"})), Ok(Action::Type("rm -rf x yes".into()))); // no hidden Enter
        for bad in [json!({"do": "click", "x": 10}), json!({"do": "click", "x": 9999, "y": 1}), json!({"do": "open_app"}),
                    json!({"do": "open_page", "text": "file:///etc/passwd"}), json!({"do": "format_disk"}), json!({})] {
            assert!(read(bad.clone()).is_err(), "{bad}");
        }
    }

    #[test]
    fn asks_before_risky_steps() {
        let key = |keys: &str| Action::Key(keys.into());
        for risky in [Action::Run("ls".into()), Action::CloseWindow(1), key("Delete"), key("ctrl+w"), key("alt+F4"), key("Ctrl+Q")] {
            assert!(risky.needs_ok(false), "{risky:?}");
        }
        for fine in [Action::OpenApp("x".into()), Action::Type("w".into()), key("Enter"), key("ctrl+t"), key("q"), Action::Wait] {
            assert!(!fine.needs_ok(false), "{fine:?}");
        }
        assert!(key("Enter").needs_ok(true) && key("ctrl+m").needs_ok(true)); // in a terminal, those run what's typed
    }

    #[test]
    fn stays_out_of_work() {
        assert!(is_work("DP-4-Work") && is_work("DP-4-Automation-Work") && is_work("tmux-work"));
        assert!(!is_work("DP-4-Personal-1") && !is_work("chrome-personal"));
    }

    #[test]
    fn presses_keys() {
        assert_eq!(key_args("ctrl+shift+t").unwrap().join(" "), "-M ctrl -M shift -k t -m shift -m ctrl");
        assert_eq!(key_args("Enter").unwrap().join(" "), "-k Return");
        assert_eq!(key_args("down").unwrap().join(" "), "-k Down");
        for bad in ["super+q", "", "ctrl+", "-k x"] {
            assert!(key_args(bad).is_err(), "{bad}");
        }
    }
}
