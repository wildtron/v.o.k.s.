//! screen-ink: a Spotlight-style ask box. Press Mod+/ (niri runs `screen-ink --toggle`), type a
//! question about anything, press Enter. The bar morphs into a small "Thinking" pill with turning
//! gears, then grows back with the answer. If the answer points at something on screen, `ink`
//! circles it. Esc or Mod+/ closes the box.
//!
//!   screen-ink [--output DP-4]   run hidden in the background (niri starts it at login);
//!                                without --output it opens on the screen you are working on
//!   screen-ink --toggle          open or close it; starts it, already open, if it isn't running
//!                                (GTK app id: a second run talks to the first over D-Bus)
//!
//! Each question goes to a fresh, small `claude` run on the personal profile: a short prompt,
//! no tools, no thinking and one shrunk screenshot, about 2,100 tokens.

use base64::Engine;
use gtk4 as gtk;
use gtk::cairo;
use gtk::gdk;
use gtk::glib;
use gtk::prelude::*;
use gtk4_layer_shell::{Edge, KeyboardMode, LayerShell};
use screen_ink::{focused_screen, make_overlay, put_on_screen, scaled};
use std::cell::RefCell;
use std::f64::consts::PI;
use std::io::Write;
use std::process::{Command, Stdio};
use std::rc::Rc;

const MODEL: &str = "sonnet";
const SHOT_W: u32 = 960; // screenshot width sent: keeps pointing accurate at ~700 image tokens
const HISTORY: usize = 3; // earlier questions and answers sent along, for follow-ups
const EASE_MS: u32 = 420; // length of the morph; matches the CSS below
const APP_ID: &str = "gdn.sjf.ScreenInk"; // one copy per login: running it again pokes that copy

const CSS: &str = "
window { background: transparent; }
.panel { background: rgba(28,30,38,.96); border-radius: 26px; padding: 12px 18px;
         margin: 70px; /* room for the whole shadow: margin > offset + blur */
         border: 1px solid rgba(255,255,255,.12); box-shadow: 0 10px 36px rgba(0,0,0,.38);
         min-width: 760px; opacity: 1;
         /* Mac-like easing: quick start, soft landing, a touch of overshoot */
         transition: min-width 420ms cubic-bezier(.2,.9,.25,1.12), border-radius 420ms ease,
                     padding 420ms ease, opacity 200ms ease-out; }
.panel.thinking { min-width: 230px; border-radius: 30px; padding: 10px 22px; }
.panel.hidden { opacity: 0; }
.panel entry { font-size: 26px; min-height: 52px; background: transparent; border: none;
               box-shadow: none; outline: none; color: #fff; }
.think { color: #d8d8e0; font-size: 20px; animation: pulse 1.4s ease-in-out infinite; }
@keyframes pulse { 0% { opacity: .45; } 50% { opacity: 1; } 100% { opacity: .45; } }
.reply { color: #e8e8ee; font-size: 18px; margin: 4px 4px 6px; }
";

fn prompt() -> String {
    format!(
        "You are a helpful assistant answering any question, on any topic. You also get a {SHOT_W}px-wide
screenshot of the user's screen: use it only when the question is about something on screen.
Answer in plain, everyday words, usually 1-3 short sentences; longer only if the question needs it.
When pointing helps, add shapes in screenshot pixels: circle:X,Y,R:label | box:X1,Y1,X2,Y2:label |
arrow:X1,Y1,X2,Y2:label (labels 2-5 words). Otherwise leave shapes empty."
    )
}

fn main() -> glib::ExitCode {
    let args: Vec<String> = std::env::args().collect();
    let start_open = args.iter().any(|a| a == "--toggle");
    let output = args.iter().position(|a| a == "--output").and_then(|i| args.get(i + 1)).cloned();
    screen_ink::preload_layer_shell();

    // GTK keeps one copy per app id. Starting it again (Mod+/ runs `screen-ink --toggle`)
    // just sends "activate" to the copy already running, and this new one exits.
    let app = gtk::Application::builder().application_id(APP_ID).build();
    let toggle: Rc<RefCell<Option<Rc<dyn Fn()>>>> = Rc::new(RefCell::new(None));
    app.connect_activate(move |app| {
        let built = toggle.borrow().clone();
        match built {
            Some(t) => t(), // already built: open or close it
            None => *toggle.borrow_mut() = Some(build(app, output.clone(), start_open)),
        }
    });
    app.run_with_args::<&str>(&[])
}

/// Everything the box needs to remember between events.
struct State {
    screen: String,               // which screen the box is on, like "DP-4"
    shot: Option<Vec<u8>>,        // screenshot taken when the box opened
    busy: bool,                   // waiting for an answer
    history: Vec<(String, String)>,
}

/// Make the (hidden) box. Returns the function that opens or closes it.
fn build(app: &gtk::Application, pinned: Option<String>, start_open: bool) -> Rc<dyn Fn()> {
    let win = gtk::ApplicationWindow::new(app);
    make_overlay(&win);
    win.set_anchor(Edge::Top, true); // top only: centered left-right, like Spotlight
    win.set_margin(Edge::Top, 220);
    screen_ink::add_css(CSS);

    let first = pinned.clone().or_else(focused_screen).unwrap_or_else(|| "DP-4".into());
    put_on_screen(&win, &first);
    let st = Rc::new(RefCell::new(State { screen: first, shot: None, busy: false, history: vec![] }));

    // The widgets: a bar that swaps between the text entry and the "Thinking" pill,
    // and an answer that slides down under it.
    let entry = gtk::Entry::builder().placeholder_text("Ask anything…").hexpand(true).build();
    entry.set_icon_from_icon_name(gtk::EntryIconPosition::Primary, Some("system-search-symbolic"));
    let gears = gtk::DrawingArea::builder().content_width(58).content_height(40).build();
    gears.set_draw_func(|area, cr, w, h| draw_gears(cr, w as f64, h as f64, seconds(area)));
    gears.add_tick_callback(|area, _| {
        area.queue_draw(); // redraw every frame so the gears turn
        glib::ControlFlow::Continue
    });
    let label = gtk::Label::new(Some("Thinking…"));
    label.add_css_class("think");
    let think = gtk::Box::builder().spacing(12).halign(gtk::Align::Center).valign(gtk::Align::Center).build();
    think.append(&gears);
    think.append(&label);
    let stack = gtk::Stack::builder()
        .transition_type(gtk::StackTransitionType::Crossfade)
        .transition_duration(220)
        .interpolate_size(true)
        .hhomogeneous(false)
        .build();
    stack.add_named(&entry, Some("ask"));
    stack.add_named(&think, Some("think"));
    let reply = gtk::Label::builder().wrap(true).xalign(0.0).max_width_chars(64).build();
    reply.add_css_class("reply");
    let drop = gtk::Revealer::builder()
        .transition_type(gtk::RevealerTransitionType::SlideDown)
        .transition_duration(EASE_MS)
        .child(&reply)
        .build();
    let panel = gtk::Box::builder().orientation(gtk::Orientation::Vertical).halign(gtk::Align::Center).build();
    panel.add_css_class("panel");
    panel.append(&stack);
    panel.append(&drop);
    win.set_child(Some(&panel));

    // Open: screenshot first (so the box never hides what you ask about), then fade in.
    let open = {
        let (win, panel, entry, st, pinned) = (win.clone(), panel.clone(), entry.clone(), st.clone(), pinned.clone());
        move || {
            if pinned.is_none() {
                if let Some(name) = focused_screen() {
                    if put_on_screen(&win, &name) {
                        st.borrow_mut().screen = name;
                    }
                }
            }
            let screen = st.borrow().screen.clone();
            st.borrow_mut().shot = grab(&screen);
            panel.add_css_class("hidden");
            win.set_keyboard_mode(KeyboardMode::Exclusive); // type right away
            win.set_visible(true);
            let p = panel.clone();
            glib::timeout_add_local_once(std::time::Duration::from_millis(16), move || p.remove_css_class("hidden"));
            entry.grab_focus();
        }
    };
    // Close: fade out, then really hide and give the keyboard back.
    let close = {
        let (win, panel, drop, entry) = (win.clone(), panel.clone(), drop.clone(), entry.clone());
        move || {
            panel.add_css_class("hidden");
            win.set_keyboard_mode(KeyboardMode::None);
            let (win, drop, entry) = (win.clone(), drop.clone(), entry.clone());
            glib::timeout_add_local_once(std::time::Duration::from_millis(210), move || {
                win.set_visible(false);
                drop.set_reveal_child(false);
                entry.set_text("");
            });
        }
    };
    let toggle = {
        let (win, panel, open, close) = (win.clone(), panel.clone(), open.clone(), close.clone());
        move || {
            if win.is_visible() && !panel.has_css_class("hidden") { close() } else { open() }
        }
    };

    // Enter: morph the bar into the Thinking pill, ask in the background, then morph back.
    {
        let (panel, stack, drop, reply, st) = (panel.clone(), stack.clone(), drop.clone(), reply.clone(), st.clone());
        entry.connect_activate(move |entry| {
            let q = entry.text().trim().to_string();
            if q.is_empty() || st.borrow().busy {
                return;
            }
            st.borrow_mut().busy = true;
            entry.set_text("");
            drop.set_reveal_child(false);
            stack.set_visible_child_name("think");
            panel.add_css_class("thinking");
            let (shot, screen, history) = {
                let s = st.borrow();
                (s.shot.clone(), s.screen.clone(), s.history.clone())
            };
            let (panel, stack, drop, reply, st, entry) =
                (panel.clone(), stack.clone(), drop.clone(), reply.clone(), st.clone(), entry.clone());
            glib::spawn_future_local(async move {
                let q2 = q.clone();
                // The slow part runs on another thread so the animation keeps going.
                let result = gtk::gio::spawn_blocking(move || ask(&q2, &history, shot.as_deref()))
                    .await
                    .unwrap_or_else(|_| Err("the question thread crashed".into()));
                let text = match result {
                    Ok((text, shapes)) => {
                        if !shapes.is_empty() {
                            draw_on_screen(&screen, &shapes);
                        }
                        st.borrow_mut().history.push((q.clone(), text.clone()));
                        text
                    }
                    Err(e) => format!("Sorry, that failed: {e}"),
                };
                st.borrow_mut().busy = false;
                panel.remove_css_class("thinking"); // the pill grows back to the full bar…
                stack.set_visible_child_name("ask");
                reply.set_text(&format!("{q}\n→ {text}"));
                let drop = drop.clone();
                glib::timeout_add_local_once(std::time::Duration::from_millis(EASE_MS as u64 / 2), move || {
                    drop.set_reveal_child(true) // …then the answer slides down
                });
                entry.grab_focus();
            });
        });
    }

    let keys = gtk::EventControllerKey::new();
    let close2 = close.clone();
    keys.connect_key_pressed(move |_, key, _, _| {
        if key == gdk::Key::Escape {
            close2();
            return glib::Propagation::Stop;
        }
        glib::Propagation::Proceed
    });
    win.add_controller(keys);
    win.present();
    win.set_visible(false);
    if start_open {
        open();
    }
    Rc::new(toggle)
}

/// Seconds since the program started, from the frame clock: drives the gear animation.
fn seconds(area: &gtk::DrawingArea) -> f64 {
    area.frame_clock().map(|c| c.frame_time() as f64 / 1e6).unwrap_or(0.0)
}

// ---- the gears -------------------------------------------------------------------------------

/// Two meshed gears that stay in place; each turns on its own axle, in opposite directions.
fn draw_gears(cr: &cairo::Context, w: f64, h: f64, t: f64) {
    let m = 2.7; // tooth size ("module"): the same on both gears, or they could not mesh
    let (n1, n2) = (10.0, 7.0); // teeth
    let (r1, r2) = (n1 * m / 2.0, n2 * m / 2.0); // pitch radius: where the teeth touch
    let phi = -0.45f64; // direction from the big gear to the small one (tilted up a little)
    let c1 = (r1 + m + 1.0, h - (r1 + m + 1.0)); // big gear sits bottom-left
    let c2 = (c1.0 + (r1 + r2) * phi.cos(), c1.1 + (r1 + r2) * phi.sin());
    let a1 = t * 2.0 * PI / 3.0; // big gear: one turn every 3 seconds
    // Small gear: turns the other way, faster by n1/n2, offset half a tooth so teeth fit gaps.
    let a2 = phi + PI + PI / n2 - (a1 - phi) * n1 / n2;
    cr.set_source_rgb(0.85, 0.85, 0.88);
    gear(cr, c1, r1, m, n1 as usize, a1);
    gear(cr, c2, r2, m, n2 as usize, a2);
    let _ = (w, cr.fill());
}

/// One gear outline with a hole in the middle, added to the current path.
fn gear(cr: &cairo::Context, (cx, cy): (f64, f64), r: f64, m: f64, teeth: usize, angle: f64) {
    let (tip, root) = (r + 0.85 * m, r - m); // short, sturdy teeth
    let step = 2.0 * PI / teeth as f64;
    let pt = |rad: f64, a: f64| (cx + rad * a.cos(), cy + rad * a.sin());
    for k in 0..teeth {
        let c = angle + k as f64 * step; // middle of this tooth
        let (wr, wt) = (step * 0.3, step * 0.2); // half-width at the root and at the tip
        let p = [pt(root, c - wr), pt(tip, c - wt), pt(tip, c + wt), pt(root, c + wr)];
        if k == 0 { cr.move_to(p[0].0, p[0].1) } else { cr.line_to(p[0].0, p[0].1) }
        for q in &p[1..] {
            cr.line_to(q.0, q.1);
        }
        cr.arc(cx, cy, root, c + wr, c + step - wr); // along the root to the next tooth
    }
    cr.close_path();
    cr.new_sub_path();
    cr.arc_negative(cx, cy, r * 0.35, 0.0, -2.0 * PI); // the axle hole (drawn the other way = cut out)
}

// ---- asking Claude ------------------------------------------------------------------------------

/// Screenshot of one screen, as PNG bytes.
fn grab(screen: &str) -> Option<Vec<u8>> {
    let out = Command::new("grim").args(["-o", screen, "-"]).output().ok()?;
    out.status.success().then_some(out.stdout)
}

/// Shrink a PNG to SHOT_W wide and turn it into a JPEG (fewer tokens than a full screenshot).
fn shrink(png: &[u8]) -> Result<Vec<u8>, String> {
    let mut child = Command::new("magick")
        .args(["-", "-resize", &format!("{SHOT_W}x"), "-quality", "80", "jpg:-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| format!("magick: {e}"))?;
    child.stdin.take().ok_or("magick: no stdin")?.write_all(png).map_err(|e| e.to_string())?;
    Ok(child.wait_with_output().map_err(|e| e.to_string())?.stdout)
}

/// Start a program without blocking, and collect it when it ends: a finished child nobody waits for
/// stays as a zombie, and the Waybar gear (any child = busy) then spins forever.
fn spawn_reaped(cmd: &mut Command) {
    if let Ok(mut child) = cmd.spawn() {
        std::thread::spawn(move || child.wait());
    }
}

/// The claude command on the personal profile (never work), through claude-pool.
fn claude() -> Command {
    let mut c = Command::new("claude");
    c.args(["--as", "personal"]);
    // --setting-sources "" skips personal/shared/settings.json, which sets the same address for every other
    // session: claude-pool (~/.claude-profiles/common/bin/claude-pool.py) picks whichever account has quota.
    c.env("ANTHROPIC_BASE_URL", "http://127.0.0.1:8790");
    c
}

/// One claude call. Returns the answer and shapes already in screen pixels.
fn ask(question: &str, history: &[(String, String)], png: Option<&[u8]>) -> Result<(String, Vec<String>), String> {
    let png = png.ok_or("no screenshot")?;
    // A PNG stores its width in bytes 16..20.
    let width = u32::from_be_bytes(png.get(16..20).ok_or("bad screenshot")?.try_into().unwrap());
    let jpg = base64::engine::general_purpose::STANDARD.encode(shrink(png)?);
    let past: String = history.iter().rev().take(HISTORY).rev()
        .map(|(q, a)| format!("Earlier Q: {q}\nEarlier A: {a}\n"))
        .collect();
    let msg = serde_json::json!({"type": "user", "message": {"role": "user", "content": [
        {"type": "image", "source": {"type": "base64", "media_type": "image/jpeg", "data": jpg}},
        {"type": "text", "text": format!("{past}{question}")}]}});
    let schema = r#"{"type":"object","required":["reply","shapes"],"properties":{
        "reply":{"type":"string"},"shapes":{"type":"array","items":{"type":"string"}}}}"#;

    let mut child = claude()
        .args(["-p", "--verbose", "--model", MODEL, "--input-format", "stream-json",
               "--output-format", "stream-json", "--tools", "", "--setting-sources", "",
               "--strict-mcp-config", "--no-session-persistence", "--disable-slash-commands"])
        .args(["--system-prompt", &prompt(), "--json-schema", schema])
        .env("MAX_THINKING_TOKENS", "0") // no thinking: fewer output tokens
        .current_dir(std::env::temp_dir())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("claude: {e}"))?;
    child.stdin.take().ok_or("claude: no stdin")?.write_all(msg.to_string().as_bytes()).map_err(|e| e.to_string())?;
    let out = child.wait_with_output().map_err(|e| e.to_string())?;

    // The last "result" line holds the answer, shaped by the schema.
    let result = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter(|v| v["type"] == "result")
        .last();
    let Some(res) = result.filter(|r| r["is_error"] != true && r["structured_output"].is_object()) else {
        let err = String::from_utf8_lossy(&out.stderr).trim().replace('\n', " ");
        let last: String = err.chars().skip(err.chars().count().saturating_sub(200)).collect(); // last 200 chars
        return Err(if last.is_empty() { "no answer".into() } else { last });
    };
    let o = &res["structured_output"];
    let k = width as f64 / SHOT_W as f64;
    let shapes = o["shapes"].as_array().into_iter().flatten()
        .filter_map(|s| s.as_str().and_then(|s| scaled(s, k)))
        .collect();
    Ok((o["reply"].as_str().unwrap_or("").to_string(), shapes))
}

/// Ask `ink` (next to this program) to circle things on that screen.
fn draw_on_screen(screen: &str, shapes: &[String]) {
    let ink = std::env::current_exe().map(|p| p.with_file_name("ink")).unwrap_or_else(|_| "ink".into());
    spawn_reaped(Command::new(ink).args(["--output", screen, "--secs", "40"]).args(shapes));
}

#[cfg(test)]
mod tests {
    #[test]
    fn finished_children_are_collected() {
        // a finished child that nobody waits for stays as a zombie, and the Waybar gear spins forever
        super::spawn_reaped(&mut std::process::Command::new("true"));
        std::thread::sleep(std::time::Duration::from_millis(300));
        let me = std::process::id().to_string();
        let zombies = std::fs::read_dir("/proc").unwrap().flatten().filter(|e| {
            let stat = std::fs::read_to_string(e.path().join("stat")).unwrap_or_default();
            let f: Vec<&str> = stat.rsplit(") ").next().unwrap_or("").split(' ').collect();
            f.len() > 1 && f[0] == "Z" && f[1] == me
        }).count();
        assert_eq!(zombies, 0);
    }

    #[test]
    fn claude_goes_through_the_pool() {
        let c = super::claude();
        let url = c.get_envs().find(|(k, _)| *k == "ANTHROPIC_BASE_URL").and_then(|(_, v)| v);
        assert_eq!(url.and_then(|v| v.to_str()), Some("http://127.0.0.1:8790"));
    }
}
