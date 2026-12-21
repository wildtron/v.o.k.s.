//! screen-ink: a Spotlight-style ask box. Press Mod+/ (niri runs `screen-ink --toggle`), type a
//! question about anything, press Enter. The bar morphs into a small "Thinking" pill with turning
//! gears, then grows back with the answer. If the answer points at something on screen, `ink`
//! circles it. Esc or Mod+/ closes the box.
//!
//!   screen-ink [--output DP-4]   run hidden in the background (niri starts it at login);
//!                                without --output it opens on the screen you are working on
//!   screen-ink --toggle          open or close it; starts it, already open, if it isn't running
//!                                (GTK app id: a second run talks to the first over D-Bus)
//!   screen-ink --region          (Mod+Shift+/) drag over part of a screen first, like a screenshot
//!                                tool: the rest stays dimmed while you ask about that part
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
use screen_ink::{focused_screen, make_overlay, parse_region, put_on_screen, run_file, to_screen, ACCENT};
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
const REGION_FILE: &str = "screen-ink.region"; // `--region` leaves the outlined part here for the running copy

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

fn prompt(shot_w: u32, region: bool) -> String {
    let what = if region {
        "the part of the user's screen they outlined (their question is most likely about it)"
    } else {
        "the user's screen"
    };
    format!(
        "You are a helpful assistant answering any question, on any topic. You also get a {shot_w}px-wide
screenshot of {what}: use it only when the question is about something on screen.
Answer in plain, everyday words, usually 1-3 short sentences; longer only if the question needs it.
When pointing helps, add shapes in screenshot pixels: circle:X,Y,R:label | box:X1,Y1,X2,Y2:label |
arrow:X1,Y1,X2,Y2:label (labels 2-5 words). Otherwise leave shapes empty."
    )
}

fn main() -> glib::ExitCode {
    let args: Vec<String> = std::env::args().collect();
    let region = args.iter().any(|a| a == "--region");
    let start_open = region || args.iter().any(|a| a == "--toggle");
    let output = args.iter().position(|a| a == "--output").and_then(|i| args.get(i + 1)).cloned();
    screen_ink::preload_layer_shell(); // restarts this program once, so pick the region after it

    if region {
        // Outline part of a screen the way screenshot tools do: dark outside, clear inside.
        let (r, g, b) = ACCENT;
        let border = format!("{:02x}{:02x}{:02x}ff", (r * 255.0) as u8, (g * 255.0) as u8, (b * 255.0) as u8);
        let picked = Command::new("slurp")
            .args(["-f", "%o %X %Y %W %H", "-b", "00000080", "-s", "00000000", "-w", "2", "-c", &border])
            .env_remove("LD_PRELOAD") // the layer-shell library is for our windows, not slurp's
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
            .unwrap_or_default();
        if parse_region(&picked).is_none() {
            return glib::ExitCode::SUCCESS; // Esc, or a click instead of a drag
        }
        // The running copy picks it up when it opens (see `open` in build()).
        if let Err(e) = std::fs::write(run_file(REGION_FILE), picked) {
            eprintln!("screen-ink: could not save the region: {e}");
            return glib::ExitCode::FAILURE;
        }
    }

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
    region: Option<(i32, i32, i32, i32)>, // the outlined part of the screen, if any: x, y, width, height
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
    let st = Rc::new(RefCell::new(State { screen: first, shot: None, busy: false, history: vec![], region: None }));

    // The veil: dims everything outside the outlined region while you ask about it. Clicks pass through.
    let veil = gtk::ApplicationWindow::new(app);
    make_overlay(&veil);
    for edge in [Edge::Left, Edge::Right, Edge::Top, Edge::Bottom] {
        veil.set_anchor(edge, true);
    }
    veil.set_exclusive_zone(-1);
    veil.set_keyboard_mode(KeyboardMode::None);
    let veil_area = gtk::DrawingArea::new();
    {
        let st = st.clone();
        veil_area.set_draw_func(move |_, cr, w, h| {
            if let Some(r) = st.borrow().region {
                draw_veil(cr, w as f64, h as f64, r);
            }
        });
    }
    veil.set_child(Some(&veil_area));
    veil.connect_map(|veil| {
        if let Some(surface) = veil.surface() {
            surface.set_input_region(Some(&cairo::Region::create())); // empty: every click goes through
        }
    });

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
        let (veil, veil_area) = (veil.clone(), veil_area.clone());
        move || {
            // `--region` left an outlined part of a screen: open there, and dim the rest.
            let file = run_file(REGION_FILE);
            let region = std::fs::read_to_string(&file).ok().and_then(|s| parse_region(&s));
            let _ = std::fs::remove_file(&file);
            let target = match &region {
                Some((name, _)) => Some(name.clone()),
                None if pinned.is_none() => focused_screen(),
                None => None,
            };
            if let Some(name) = target {
                if put_on_screen(&win, &name) {
                    st.borrow_mut().screen = name;
                }
            }
            let screen = st.borrow().screen.clone();
            st.borrow_mut().shot = grab(&screen); // before the veil and the box show up
            st.borrow_mut().region = region.map(|(_, r)| r);
            let screen_h = st.borrow().shot.as_deref().and_then(png_size).map_or(1440, |(_, h)| h);
            win.set_margin(Edge::Top, box_top(st.borrow().region, screen_h));
            win.set_visible(false); // shown again after the veil, so the box stays on top of it
            if st.borrow().region.is_some() {
                put_on_screen(&veil, &screen);
                veil.set_visible(true);
                veil_area.queue_draw();
            } else {
                veil.set_visible(false);
            }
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
        let (win, panel, drop, entry, veil, st) = (win.clone(), panel.clone(), drop.clone(), entry.clone(), veil.clone(), st.clone());
        move || {
            panel.add_css_class("hidden");
            veil.set_visible(false);
            st.borrow_mut().region = None;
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
        let (win, panel, veil, open, close) = (win.clone(), panel.clone(), veil.clone(), open.clone(), close.clone());
        move || {
            let shown = win.is_visible() && !panel.has_css_class("hidden");
            if !run_file(REGION_FILE).exists() {
                if shown { close() } else { open() }
            } else if shown {
                // Mod+Shift+/ while open: open on the new region, once the old veil is off the screenshot.
                veil.set_visible(false);
                win.set_visible(false);
                let open = open.clone();
                glib::timeout_add_local_once(std::time::Duration::from_millis(120), move || open());
            } else {
                open()
            }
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
            let (shot, screen, history, region) = {
                let s = st.borrow();
                (s.shot.clone(), s.screen.clone(), s.history.clone(), s.region)
            };
            let (panel, stack, drop, reply, st, entry) =
                (panel.clone(), stack.clone(), drop.clone(), reply.clone(), st.clone(), entry.clone());
            glib::spawn_future_local(async move {
                let q2 = q.clone();
                // The slow part runs on another thread so the animation keeps going.
                let result = gtk::gio::spawn_blocking(move || ask(&q2, &history, shot.as_deref(), region))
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
    veil.present();
    veil.set_visible(false);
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

/// Dim the whole screen except the region, and trace the region's edge.
fn draw_veil(cr: &cairo::Context, w: f64, h: f64, (x, y, rw, rh): (i32, i32, i32, i32)) {
    let (x, y, rw, rh) = (x as f64, y as f64, rw as f64, rh as f64);
    cr.set_fill_rule(cairo::FillRule::EvenOdd); // the inner rectangle cuts a hole in the outer one
    cr.rectangle(0.0, 0.0, w, h);
    cr.rectangle(x, y, rw, rh);
    cr.set_source_rgba(0.0, 0.0, 0.0, 0.5);
    let _ = cr.fill();
    let (r, g, b) = ACCENT;
    cr.set_source_rgb(r, g, b);
    cr.set_line_width(2.0);
    cr.rectangle(x - 1.0, y - 1.0, rw + 2.0, rh + 2.0); // just outside, so the region itself stays clear
    let _ = cr.stroke();
}

/// Where the box's window goes (its top margin), so the box never hides the outlined region:
/// just under it, or just over it when there's no room under it. 220 without a region.
fn box_top(region: Option<(i32, i32, i32, i32)>, screen_h: i32) -> i32 {
    const CSS_MARGIN: i32 = 70; // .panel's margin: the bar starts this far into the window
    const BAR: i32 = 76; // the bar's height
    const ROOM: i32 = 360; // the bar plus a few lines of answer
    let Some((_, y, _, h)) = region else { return 220 };
    if y + h + ROOM <= screen_h {
        y + h + 16 - CSS_MARGIN
    } else if y - 16 - BAR - CSS_MARGIN >= 0 {
        y - 16 - BAR - CSS_MARGIN
    } else {
        220
    }
}

// ---- asking Claude ------------------------------------------------------------------------------

/// A PNG's width and height: stored in bytes 16..24.
fn png_size(png: &[u8]) -> Option<(i32, i32)> {
    let at = |i: usize| png.get(i..i + 4).map(|b| u32::from_be_bytes(b.try_into().unwrap()) as i32);
    Some((at(16)?, at(20)?))
}

/// Screenshot of one screen, as PNG bytes.
fn grab(screen: &str) -> Option<Vec<u8>> {
    let out = Command::new("grim").args(["-o", screen, "-"]).output().ok()?;
    out.status.success().then_some(out.stdout)
}

/// Cut a PNG down to `crop` (x, y, width, height), shrink it to `out_w` wide and turn it into a
/// JPEG (fewer tokens than a full screenshot).
fn shrink(png: &[u8], (x, y, w, h): (i32, i32, i32, i32), out_w: u32) -> Result<Vec<u8>, String> {
    let mut child = Command::new("magick")
        .args(["-", "-crop", &format!("{w}x{h}+{x}+{y}"), "+repage", "-resize", &format!("{out_w}x")])
        .args(["-quality", "80", "jpg:-"])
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

/// One claude call, about the whole screen or just the outlined `region` of it.
/// Returns the answer and shapes already in screen pixels.
fn ask(question: &str, history: &[(String, String)], png: Option<&[u8]>, region: Option<(i32, i32, i32, i32)>)
    -> Result<(String, Vec<String>), String> {
    let png = png.ok_or("no screenshot")?;
    let (w, h) = png_size(png).ok_or("bad screenshot")?;
    // ponytail: assumes screen scale 1 (slurp gives logical pixels, grim real ones); scale both if that changes.
    let crop = region.unwrap_or((0, 0, w, h));
    let out_w = (crop.2 as u32).min(SHOT_W); // a small region goes at full sharpness: better pointing
    let jpg = base64::engine::general_purpose::STANDARD.encode(shrink(png, crop, out_w)?);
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
        .args(["--system-prompt", &prompt(out_w, region.is_some()), "--json-schema", schema])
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
    let (k, at) = (crop.2 as f64 / out_w as f64, (crop.0 as f64, crop.1 as f64));
    let shapes = o["shapes"].as_array().into_iter().flatten()
        .filter_map(|s| s.as_str().and_then(|s| to_screen(s, k, at)))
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
    fn the_box_never_hides_the_region() {
        use super::box_top;
        assert_eq!(box_top(None, 1440), 220);
        // room under the region: the bar's top (window top + 70px CSS margin) sits 16px under it
        assert_eq!(box_top(Some((100, 100, 400, 300)), 1440), 400 + 16 - 70);
        // region near the bottom: the bar's bottom sits 16px over it
        assert_eq!(box_top(Some((100, 900, 400, 500)), 1440), 900 - 16 - 76 - 70);
        // region fills the screen: nowhere to go, keep the usual spot
        assert_eq!(box_top(Some((0, 0, 2560, 1440)), 1440), 220);
    }

    #[test]
    fn claude_goes_through_the_pool() {
        let c = super::claude();
        let url = c.get_envs().find(|(k, _)| *k == "ANTHROPIC_BASE_URL").and_then(|(_, v)| v);
        assert_eq!(url.and_then(|v| v.to_str()), Some("http://127.0.0.1:8790"));
    }
}
