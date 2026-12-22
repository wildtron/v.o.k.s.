//! voks (V.O.K.S., "very open knowledge screener"): a Spotlight-style ask box. Press Mod+/ (niri runs `voks --toggle`), type a
//! question about anything, press Enter. The bar morphs into a small "Thinking" pill with turning
//! gears, then grows back with the answer. If the answer points at something on screen, `ink`
//! circles it. Esc or Mod+/ closes the box.
//!
//! To talk instead of type, tap Space in the empty box (or click the microphone). Your words show up
//! as you speak. Say "okay, that's all" (or tap Space again) to send; Esc cancels. See src/voice.rs.
//!
//!   voks [--output DP-4]   run hidden in the background (niri starts it at login);
//!                                without --output it opens on the screen you are working on
//!   voks --toggle          open or close it; starts it, already open, if it isn't running
//!                                (GTK app id: a second run talks to the first over D-Bus)
//!   voks --region          (Mod+Shift+/) drag over part of a screen first, like a screenshot
//!                                tool: the rest stays dimmed while you ask about that part
//!
//!   voks --mute                  stop listening for "Hey Voks", or start again
//!
//! Say "Hey Voks" (or "Voks, …") and it opens by itself and takes down your question the same way. Listening
//! happens on this machine only (src/listen.py); Claude is asked only once there's a question.
//!
//! Each question goes to a fresh, small `claude` run on the personal profile: a short prompt,
//! no tools, no thinking and one shrunk screenshot, about 2,100 tokens.
//!
//! How the pieces fit: GTK runs an *event loop*. `build()` makes the windows once and hooks up
//! closures ("when Enter is pressed, do this"); after that, GTK calls them as things happen.
//! Many closures need the same widgets and the same `State`, which is why you'll see a lot of
//! `.clone()`: each closure gets its own handle to the same thing (see `build()`).

use base64::Engine;
use gtk4 as gtk;
use gtk::cairo;
use gtk::gdk;
use gtk::glib;
use gtk::prelude::*;
use gtk4_layer_shell::{Edge, KeyboardMode, LayerShell};
use voks::session::{focused_place, type_anywhere, type_into, Place};
use voks::voice::{enough_words, off_switch, toggle_mute, Ears, Listen};
use voks::{focused_screen, make_overlay, parse_region, put_on_screen, run_file, set_color, to_screen};
use voks::{Rect, ACCENT, BLACK};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::f64::consts::PI;
use std::io::Write;
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::time::{Duration, Instant};

const MODEL: &str = "sonnet";
const SHOT_WIDTH: u32 = 960; // screenshot width sent: keeps pointing accurate at ~700 image tokens
const HISTORY: usize = 20; // at most this many earlier questions and answers are sent along, for follow-ups
const NEW_TALK: Duration = Duration::from_secs(10 * 60); // after this long without a question, start afresh
const EASE_MS: u32 = 420; // length of the morph; matches the CSS below
const APP_ID: &str = "gdn.sjf.Voks"; // one copy per login: running it again pokes that copy
const BARS: usize = 14; // how many sound bars show while you talk
const REGION_FILE: &str = "voks.region"; // `--region` leaves the outlined part here for the running copy
const HINT: &str = "Ask anything… or tap Space to talk"; // shown in the empty box
const LISTENING: &str = "Listening… say \"that's all\" to send"; // …and while you talk,
const TO_CLAUDE: &str = "To Claude Code… say \"that's all\" to send"; // depending on where it goes
const TO_TERMINAL: &str = "To the terminal… say \"that's all\""; // (typed, but Enter is up to you)
const BOX_TOP: i32 = 220; // where the box's window sits when there's no region to dodge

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
.panel.listening { border-color: rgb(217,120,87); } /* the microphone is on: ACCENT, in lib.rs */
.panel.listening entry image.right { color: rgb(217,120,87); }
.think { color: #d8d8e0; font-size: 20px; animation: pulse 1.4s ease-in-out infinite; }
@keyframes pulse { 0% { opacity: .45; } 50% { opacity: 1; } 100% { opacity: .45; } }
.reply { color: #e8e8ee; font-size: 18px; margin: 4px 4px 6px; }
";

/// The instructions Claude gets before every question.
fn prompt(shot_width: u32, of_region: bool) -> String {
    let what = if of_region {
        "the part of the user's screen they outlined (their question is most likely about it)"
    } else {
        "the user's screen"
    };
    format!(
        "You are a helpful assistant answering any question, on any topic. You also get a {shot_width}px-wide
screenshot of {what}: use it only when the question is about something on screen.
Earlier questions and answers, if any, are the same conversation: a short question is likely a follow-up.
Answer in plain, everyday words, usually 1-3 short sentences; longer only if the question needs it.
When pointing helps, add shapes in screenshot pixels: circle:X,Y,R:label | box:X1,Y1,X2,Y2:label |
arrow:X1,Y1,X2,Y2:label (labels 2-5 words). Otherwise leave shapes empty."
    )
}

fn main() -> glib::ExitCode {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|arg| arg == "--mute") {
        return match toggle_mute() {
            Ok(()) => glib::ExitCode::SUCCESS,
            Err(problem) => {
                eprintln!("voks: could not change the mute switch: {problem}");
                glib::ExitCode::FAILURE
            }
        };
    }
    let pick_region = args.iter().any(|arg| arg == "--region");
    let start_open = pick_region || args.iter().any(|arg| arg == "--toggle");
    // The word after "--output", if there is one.
    let output = args.iter().position(|arg| arg == "--output").and_then(|at| args.get(at + 1)).cloned();
    voks::preload_layer_shell(); // restarts this program once, so pick the region after it

    if pick_region {
        // Outline part of a screen the way screenshot tools do: dark outside, clear inside.
        // slurp wants colors as hex "rrggbbaa", so turn the 0.0-1.0 coral into 0-255.
        let (red, green, blue) = ACCENT;
        let hex = |part: f64| format!("{:02x}", (part * 255.0) as u8);
        let border = format!("{}{}{}ff", hex(red), hex(green), hex(blue));
        let picked = Command::new("slurp")
            .args(["-f", "%o %X %Y %W %H", "-b", "00000080", "-s", "00000000", "-w", "2", "-c", &border])
            .env_remove("LD_PRELOAD") // the layer-shell library is for our windows, not slurp's
            .output()
            .map(|out| String::from_utf8_lossy(&out.stdout).to_string())
            .unwrap_or_default();
        if parse_region(&picked).is_none() {
            return glib::ExitCode::SUCCESS; // Esc, or a click instead of a drag
        }
        // The running copy picks it up when it opens (see `open` in build()).
        if let Err(problem) = std::fs::write(run_file(REGION_FILE), picked) {
            eprintln!("voks: could not save the region: {problem}");
            return glib::ExitCode::FAILURE;
        }
    }

    // GTK keeps one copy per app id. Starting it again (Mod+/ runs `voks --toggle`)
    // just sends "activate" to the copy already running, and this new one exits.
    let app = gtk::Application::builder().application_id(APP_ID).build();
    // The toggle function, once the box is built. Read inside out: a function (`dyn Fn()`),
    // shared (`Rc`), maybe not made yet (`Option`), that we fill in later (`RefCell`), shared again.
    let toggle: Rc<RefCell<Option<Rc<dyn Fn()>>>> = Rc::new(RefCell::new(None));
    app.connect_activate(move |app| {
        let built = toggle.borrow().clone();
        match built {
            Some(open_or_close) => open_or_close(), // already built: open or close it
            None => *toggle.borrow_mut() = Some(build(app, output.clone(), start_open)),
        }
    });
    app.run_with_args::<&str>(&[])
}

/// Everything the box needs to remember between events.
///
/// It's shared as `Rc<RefCell<State>>`: `Rc` lets many closures hold it, `RefCell` lets them
/// change it. `.borrow()` reads it, `.borrow_mut()` changes it (one at a time, checked as it runs).
struct State {
    screen: String,                 // which screen the box is on, like "DP-4"
    screenshot: Option<Vec<u8>>,    // PNG taken when the box opened
    busy: bool,                     // waiting for an answer
    history: Vec<(String, String)>, // this conversation so far: (question, answer) pairs
    last_answer: Option<Instant>,   // when the last answer came
    asked_about_shot: bool,         // the screenshot was used already: the screen may look different now
    follow_up: Option<Ears>,        // the question came by "Hey Voks": listen for a follow-up after the answer
    region: Option<Rect>,           // the outlined part of the screen, if any
    message: Option<Message>,       // the message being spoken, if any
}

/// A message being spoken.
struct Message {
    place: Option<Place>, // where to type it; None means it's a question for voks itself
    ears: Ears,      // who is listening
    by_name: bool,   // started by "Hey Voks" (else by Space or the microphone button)
    opened: bool,    // did that open the box? Then it closes again if nothing is said
    typed: bool,     // words of it are showing under the bar
    finishing: bool, // Space was tapped: the last words are on their way
}

/// Make the (hidden) box. Returns the function that opens or closes it.
fn build(app: &gtk::Application, pinned: Option<String>, start_open: bool) -> Rc<dyn Fn()> {
    let window = gtk::ApplicationWindow::new(app);
    make_overlay(&window);
    window.set_anchor(Edge::Top, true); // top only: centered left-right, like Spotlight
    window.set_margin(Edge::Top, BOX_TOP);
    voks::add_css(CSS);

    let first = pinned.clone().or_else(focused_screen).unwrap_or_else(|| "DP-4".into());
    put_on_screen(&window, &first);
    let state = Rc::new(RefCell::new(State {
        screen: first,
        screenshot: None,
        busy: false,
        history: vec![],
        last_answer: None,
        asked_about_shot: false,
        follow_up: None,
        region: None,
        message: None,
    }));

    // The veil: a second, full-screen window under the box. It dims everything outside the
    // outlined region while you ask about it. Clicks pass through it.
    let veil = gtk::ApplicationWindow::new(app);
    make_overlay(&veil);
    for edge in [Edge::Left, Edge::Right, Edge::Top, Edge::Bottom] {
        veil.set_anchor(edge, true);
    }
    veil.set_exclusive_zone(-1);
    veil.set_keyboard_mode(KeyboardMode::None);
    let veil_canvas = gtk::DrawingArea::new();
    {
        let state = state.clone();
        veil_canvas.set_draw_func(move |_, pen, width, height| {
            if let Some(region) = state.borrow().region {
                draw_veil(pen, width as f64, height as f64, region);
            }
        });
    }
    veil.set_child(Some(&veil_canvas));
    veil.connect_map(|veil| {
        // "map" = the window just got a real surface on screen, so its click area can be set now.
        if let Some(surface) = veil.surface() {
            surface.set_input_region(Some(&cairo::Region::create())); // empty: every click goes through
        }
    });

    // The widgets: a bar that swaps between the text entry and the "Thinking" pill,
    // and an answer that slides down under it.
    let entry = gtk::Entry::builder().placeholder_text(HINT).hexpand(true).build();
    entry.set_icon_from_icon_name(gtk::EntryIconPosition::Primary, Some("system-search-symbolic"));
    entry.set_icon_from_icon_name(gtk::EntryIconPosition::Secondary, Some("audio-input-microphone-symbolic"));
    entry.set_icon_tooltip_text(gtk::EntryIconPosition::Secondary, Some("Talk instead of typing (Space)"));
    let gears = gtk::DrawingArea::builder().content_width(58).content_height(40).build();
    gears.set_draw_func(|canvas, pen, _width, height| draw_gears(pen, height as f64, seconds(canvas)));
    gears.add_tick_callback(|canvas, _| {
        canvas.queue_draw(); // redraw every frame so the gears turn
        glib::ControlFlow::Continue
    });
    // Sound bars next to the entry while the microphone takes down a message: they move with your
    // voice, so you can see it hears you. `levels` holds loudness from 0 to 100, newest last.
    let levels = Rc::new(RefCell::new(VecDeque::from([0.0; BARS])));
    let bars = gtk::DrawingArea::builder().content_width(BARS as i32 * 7).content_height(40).visible(false).build();
    {
        let levels = levels.clone();
        bars.set_draw_func(move |_, pen, _width, height| draw_bars(pen, height as f64, &levels.borrow()));
    }
    bars.add_tick_callback({
        let levels = levels.clone();
        let last_step = Cell::new(0.0);
        move |canvas, _| {
            // Four levels come at once, each for 1/16 second of sound: play them back one at a time.
            let now = seconds(canvas);
            if now - last_step.get() >= 1.0 / 17.0 && levels.borrow().len() > BARS {
                last_step.set(now);
                levels.borrow_mut().pop_front();
                canvas.queue_draw();
            }
            glib::ControlFlow::Continue
        }
    });
    let ask_row = gtk::Box::builder().spacing(8).build();
    ask_row.append(&entry);
    ask_row.append(&bars);
    let label = gtk::Label::new(Some("Thinking…"));
    label.add_css_class("think");
    let thinking = gtk::Box::builder().spacing(12).halign(gtk::Align::Center).valign(gtk::Align::Center).build();
    thinking.append(&gears);
    thinking.append(&label);
    // A Stack shows one of its children at a time: the entry ("ask") or the pill ("think").
    let bar = gtk::Stack::builder()
        .transition_type(gtk::StackTransitionType::Crossfade)
        .transition_duration(220)
        .interpolate_size(true)
        .hhomogeneous(false)
        .build();
    bar.add_named(&ask_row, Some("ask"));
    bar.add_named(&thinking, Some("think"));
    let reply = gtk::Label::builder().wrap(true).xalign(0.0).max_width_chars(64).build();
    reply.add_css_class("reply");
    // A Revealer slides its child in and out: here, the answer under the bar.
    let answer = gtk::Revealer::builder()
        .transition_type(gtk::RevealerTransitionType::SlideDown)
        .transition_duration(EASE_MS)
        .child(&reply)
        .build();
    let panel = gtk::Box::builder().orientation(gtk::Orientation::Vertical).halign(gtk::Align::Center).build();
    panel.add_css_class("panel");
    panel.append(&bar);
    panel.append(&answer);
    window.set_child(Some(&panel));

    // Open: screenshot first (so the box never hides what you ask about), then fade in.
    // Each closure below starts with a line of clones: its own handles to the widgets it uses.
    let open = {
        let (window, panel, entry, state, pinned) =
            (window.clone(), panel.clone(), entry.clone(), state.clone(), pinned.clone());
        let (veil, veil_canvas) = (veil.clone(), veil_canvas.clone());
        move || {
            // `--region` left an outlined part of a screen: open there, and dim the rest.
            // The file is used once, then removed, so a later Mod+/ asks about the whole screen.
            let file = run_file(REGION_FILE);
            let picked = std::fs::read_to_string(&file).ok().and_then(|text| parse_region(&text));
            let _ = std::fs::remove_file(&file);
            let target_screen = match &picked {
                Some((name, _)) => Some(name.clone()),
                None if pinned.is_none() => focused_screen(),
                None => None, // --output pinned it to one screen
            };
            if let Some(name) = target_screen {
                if put_on_screen(&window, &name) {
                    state.borrow_mut().screen = name;
                }
            }
            let screen = state.borrow().screen.clone();
            state.borrow_mut().screenshot = grab(&screen); // before the veil and the box show up
            state.borrow_mut().asked_about_shot = false;
            state.borrow_mut().region = picked.map(|(_, region)| region);
            let screen_height = state.borrow().screenshot.as_deref().and_then(png_size).map_or(1440, |(_, height)| height);
            window.set_margin(Edge::Top, box_top(state.borrow().region, screen_height));
            window.set_visible(false); // shown again after the veil, so the box stays on top of it
            if state.borrow().region.is_some() {
                put_on_screen(&veil, &screen);
                veil.set_visible(true);
                veil_canvas.queue_draw();
            } else {
                veil.set_visible(false);
            }
            panel.add_css_class("hidden");
            window.set_keyboard_mode(KeyboardMode::Exclusive); // type right away
            window.set_visible(true);
            // One frame later, drop "hidden" so the CSS fades the box in.
            let fading_in = panel.clone();
            glib::timeout_add_local_once(Duration::from_millis(16), move || fading_in.remove_css_class("hidden"));
            entry.grab_focus();
        }
    };
    // Show something under the bar: an answer, a problem, or the words being said.
    let tell = {
        let (answer, reply) = (answer.clone(), reply.clone());
        move |text: &str| {
            reply.set_text(text);
            answer.set_reveal_child(true);
        }
    };
    // The message is over, one way or another: put the bar back to normal. Gives the message, if any.
    let message_over = {
        let (panel, entry, bars, state) = (panel.clone(), entry.clone(), bars.clone(), state.clone());
        move || {
            panel.remove_css_class("listening");
            bars.set_visible(false);
            entry.set_placeholder_text(Some(HINT));
            state.borrow_mut().message.take()
        }
    };
    // Drop whatever is being said. Returns whether there was anything to drop.
    let hush = {
        let (answer, message_over) = (answer.clone(), message_over.clone());
        move || {
            let Some(message) = message_over() else { return false };
            message.ears.forget();
            if message.typed {
                answer.set_reveal_child(false); // the words so far; without any, it's still the last answer
            }
            true
        }
    };
    // Close: fade out, then really hide and give the keyboard back.
    let close = {
        let (window, panel, answer, entry, veil, state) =
            (window.clone(), panel.clone(), answer.clone(), entry.clone(), veil.clone(), state.clone());
        let hush = hush.clone();
        move || {
            hush(); // never go on taking down words behind a closed box
            panel.add_css_class("hidden");
            veil.set_visible(false);
            state.borrow_mut().region = None;
            window.set_keyboard_mode(KeyboardMode::None);
            let (window, answer, entry) = (window.clone(), answer.clone(), entry.clone());
            glib::timeout_add_local_once(Duration::from_millis(210), move || {
                window.set_visible(false);
                answer.set_reveal_child(false);
                entry.set_text("");
            });
        }
    };
    let toggle = {
        let (window, panel, veil, open, close) = (window.clone(), panel.clone(), veil.clone(), open.clone(), close.clone());
        move || {
            let showing = window.is_visible() && !panel.has_css_class("hidden");
            let new_region = run_file(REGION_FILE).exists(); // Mod+Shift+/ always opens, never closes
            if !new_region {
                if showing { close() } else { open() }
            } else if showing {
                // Mod+Shift+/ while open: open on the new region, once the old veil is off the screenshot.
                veil.set_visible(false);
                window.set_visible(false);
                let open = open.clone();
                glib::timeout_add_local_once(Duration::from_millis(120), move || open());
            } else {
                open()
            }
        }
    };

    // Show that the microphone is taking down a message, and where it will go.
    let show_listening = {
        let (panel, entry, bars, levels) = (panel.clone(), entry.clone(), bars.clone(), levels.clone());
        move |hint: &str| {
            levels.replace(VecDeque::from([0.0; BARS]));
            bars.set_visible(true);
            panel.add_css_class("listening");
            entry.set_placeholder_text(Some(hint));
        }
    };
    // Show the box as a note only: the keyboard stays with the window you're in.
    let open_note = {
        let (window, panel, veil) = (window.clone(), panel.clone(), veil.clone());
        move || {
            window.set_visible(false);
            veil.set_visible(false);
            if let Some(screen) = focused_screen() {
                put_on_screen(&window, &screen);
            }
            window.set_margin(Edge::Top, BOX_TOP);
            window.set_keyboard_mode(KeyboardMode::None);
            window.set_visible(true);
            panel.remove_css_class("hidden");
        }
    };
    // Type a finished message somewhere else, and say so if that didn't work.
    let deliver = {
        let (open_note, close, tell, panel, window) =
            (open_note.clone(), close.clone(), tell.clone(), panel.clone(), window.clone());
        move |place: Option<Place>, words: String| {
            close();
            let (open_note, close, tell, panel, window) =
                (open_note.clone(), close.clone(), tell.clone(), panel.clone(), window.clone());
            glib::spawn_future_local(async move {
                glib::timeout_future(Duration::from_millis(300)).await; // let the box go, and give the keyboard back
                let typed = words.clone();
                let result = gtk::gio::spawn_blocking(move || match place {
                    Some(place) => type_into(&place, &typed),
                    None => type_anywhere(&typed),
                });
                let Err(problem) = result.await.unwrap_or_else(|_| Err("typing crashed".into())) else { return };
                if window.is_visible() && !panel.has_css_class("hidden") {
                    return; // the box is in use again: don't write over it
                }
                open_note();
                tell(&format!("{problem}:\n{words}"));
                glib::timeout_future_seconds(10).await;
                if window.keyboard_mode() == KeyboardMode::None {
                    close(); // still that note
                }
            });
        }
    };
    // What to do with each line that listen.py prints. `ears` says which one it came from.
    let heard = {
        let (window, panel, entry, state) = (window.clone(), panel.clone(), entry.clone(), state.clone());
        let (answer, open, close, tell) = (answer.clone(), open.clone(), close.clone(), tell.clone());
        let (open_note, deliver, show_listening, levels) =
            (open_note.clone(), deliver.clone(), show_listening.clone(), levels.clone());
        move |ears: &Ears, line: &str| {
            let (event, words) = line.split_once(' ').unwrap_or((line, ""));
            if event == "wake" {
                if state.borrow().busy || state.borrow().message.is_some() {
                    ears.forget(); // already answering or listening
                    return;
                }
                // (A note, like "I didn't type this", doesn't count as the box being open.)
                let opened = !window.is_visible()
                    || panel.has_css_class("hidden")
                    || window.keyboard_mode() == KeyboardMode::None;
                // The window you're in decides: a Claude session or a terminal gets your words typed in,
                // anywhere else (or with the box already open) it's a question for voks.
                let place = if opened { focused_place() } else { None };
                let hint = match &place {
                    Some(Place::Claude(_)) => TO_CLAUDE,
                    _ if words == "claude" => {
                        ears.forget(); // there's no Claude session here to talk to
                        return;
                    }
                    Some(Place::Terminal(_)) => TO_TERMINAL,
                    None => LISTENING,
                };
                match &place {
                    Some(_) => open_note(),
                    None if opened => open(),
                    None => {}
                }
                show_listening(hint);
                state.borrow_mut().message =
                    Some(Message { place, ears: ears.clone(), by_name: true, opened, typed: false, finishing: false });
                return;
            }
            // Everything else is about a message: only wanted if it's still the one being spoken.
            if !state.borrow().message.as_ref().is_some_and(|message| message.ears == *ears) {
                return;
            }
            if event == "level" {
                levels.borrow_mut().extend(words.split(' ').filter_map(|level| level.parse::<f64>().ok()));
                return;
            }
            if event == "typed" {
                if let Some(message) = &mut state.borrow_mut().message {
                    message.typed = true;
                }
                tell(words); // under the bar, where there's room to see all of it
                return;
            }
            let Some(message) = message_over() else { return };
            // A message to type somewhere: into the place you were in, or "Hey Voks, type …" anywhere.
            // "Question, …" is for voks after all.
            let question = after_word(words, "question");
            let to_type = after_word(words, "type").filter(|_| message.by_name && message.place.is_none());
            match (event, &message.place, to_type) {
                ("ask", Some(_), _) if question.is_none() => {
                    deliver(message.place, words.to_string());
                    return;
                }
                ("ask", None, Some(to_type)) => {
                    deliver(None, to_type.to_string());
                    return;
                }
                ("ask", Some(_), _) => open(), // the real box, with the keyboard and a screenshot
                _ => {}
            }
            let words = question.filter(|_| message.place.is_some()).unwrap_or(words);
            match event {
                "ask" => {
                    answer.set_reveal_child(false);
                    state.borrow_mut().follow_up = message.by_name.then(|| ears.clone());
                    add_words(&entry, words);
                    // Saying "that's all" is clear. A tap of Space may be a slip, so then it takes a few words.
                    if !message.finishing || message.by_name || enough_words(words) {
                        entry.emit_activate(); // the same as pressing Enter
                    }
                }
                "nothing" if message.opened => close(), // it opened by itself, so it leaves by itself
                "dismiss" => close(), // "never mind", "close", "no thanks"
                "nothing" if message.by_name => {}
                "nothing" => tell("I didn't hear any words."),
                _ => tell(&format!("Sorry, I can't listen: {words}")),
            }
        }
    };
    // Read lines from listen.py until it ends. `.await` waits for each one without freezing the window.
    let follow = {
        let heard = heard.clone();
        move |ears: Ears| {
            let heard = heard.clone();
            async move {
                if let Some(lines) = ears.lines() {
                    while let Ok(Some(line)) = lines.read_line_utf8_future(glib::Priority::DEFAULT).await {
                        heard(&ears, &line);
                    }
                }
                // Only matters if it ended halfway through a message.
                heard(&ears, "problem the speech program stopped");
            }
        }
    };
    // Space or the microphone button: start a message, or finish the one being spoken.
    let talk = {
        let (panel, entry, bars, state, follow, tell, show_listening) = (
            panel.clone(), entry.clone(), bars.clone(), state.clone(), follow.clone(), tell.clone(), show_listening.clone(),
        );
        move || {
            if state.borrow().busy {
                return; // still answering the last question
            }
            if let Some(message) = &mut state.borrow_mut().message {
                if !message.finishing {
                    message.finishing = true;
                    message.ears.finish();
                    panel.remove_css_class("listening");
                    bars.set_visible(false);
                    entry.set_placeholder_text(Some("Writing it down…"));
                }
                return;
            }
            match Ears::open(Listen::ToDictation) {
                Ok(ears) => {
                    state.borrow_mut().message =
                        Some(Message { place: None, ears: ears.clone(), by_name: false, opened: false, typed: false, finishing: false });
                    show_listening(LISTENING);
                    glib::spawn_future_local(follow(ears));
                }
                Err(problem) => tell(&format!("Sorry, I {problem}")),
            }
        }
    };
    // Keep one listening for the name, unless that's switched off.
    glib::spawn_future_local(async move {
        loop {
            if off_switch().exists() {
                glib::timeout_future_seconds(1).await;
                continue;
            }
            match Ears::open(Listen::ForName) {
                Ok(ears) => follow(ears).await,
                Err(problem) => eprintln!("voks: {problem}"),
            }
            if !off_switch().exists() {
                glib::timeout_future_seconds(30).await; // it broke (no microphone?): try again in a while
            }
        }
    });

    // Enter: morph the bar into the Thinking pill, ask in the background, then morph back.
    {
        let (window, panel, bar, answer, reply, state) =
            (window.clone(), panel.clone(), bar.clone(), answer.clone(), reply.clone(), state.clone());
        let show_listening = show_listening.clone();
        entry.connect_activate(move |entry| {
            let question = entry.text().trim().to_string();
            if question.is_empty() || state.borrow().busy {
                return;
            }
            state.borrow_mut().busy = true;
            if state.borrow().last_answer.is_some_and(|when| when.elapsed() > NEW_TALK) {
                state.borrow_mut().history.clear(); // that was another conversation
            }
            entry.set_text("");
            answer.set_reveal_child(false);
            bar.set_visible_child_name("think");
            panel.add_css_class("thinking");
            // Copy out what the question needs, so the other thread doesn't touch `state`.
            let (screen, history, region) = {
                let now = state.borrow();
                (now.screen.clone(), now.history.clone(), now.region)
            };
            let window = window.clone();
            let (panel, bar, answer, reply, state, entry) =
                (panel.clone(), bar.clone(), answer.clone(), reply.clone(), state.clone(), entry.clone());
            // An async block: code that can pause at `.await` without freezing the window.
            let show_listening = show_listening.clone();
            glib::spawn_future_local(async move {
                // A follow-up: the screen may have changed since the last question ("I clicked it, now
                // what?"), so look again. Our own box blinks out for a moment to stay off the picture.
                if state.borrow().asked_about_shot {
                    window.set_opacity(0.0);
                    glib::timeout_future(Duration::from_millis(60)).await;
                    let screenshot = grab(&screen);
                    window.set_opacity(1.0);
                    state.borrow_mut().screenshot = screenshot;
                }
                state.borrow_mut().asked_about_shot = true;
                let screenshot = state.borrow().screenshot.clone();
                let asked = question.clone();
                // The slow part runs on another thread so the animation keeps going.
                let result = gtk::gio::spawn_blocking(move || ask(&asked, &history, screenshot.as_deref(), region))
                    .await
                    .unwrap_or_else(|_| Err("the question thread crashed".into()));
                let text = match result {
                    Ok((text, shapes)) => {
                        if !shapes.is_empty() {
                            draw_on_screen(&screen, &shapes);
                        }
                        state.borrow_mut().history.push((question.clone(), text.clone()));
                        text
                    }
                    Err(problem) => format!("Sorry, that failed: {problem}"),
                };
                state.borrow_mut().busy = false;
                state.borrow_mut().last_answer = Some(Instant::now());
                panel.remove_css_class("thinking"); // the pill grows back to the full bar…
                bar.set_visible_child_name("ask");
                reply.set_text(&format!("{question}\n→ {text}"));
                let answer = answer.clone();
                glib::timeout_add_local_once(Duration::from_millis(EASE_MS as u64 / 2), move || {
                    answer.set_reveal_child(true) // …then the answer slides down
                });
                entry.grab_focus();
                // Asked by voice? Then a follow-up can be spoken right away, without "Hey Voks".
                let follow_up = state.borrow_mut().follow_up.take();
                if let Some(ears) = follow_up.filter(|_| window.is_visible() && !panel.has_css_class("hidden")) {
                    ears.more();
                    state.borrow_mut().message =
                        Some(Message { place: None, ears, by_name: true, opened: false, typed: false, finishing: false });
                    show_listening("Anything else? I'm listening…");
                }
            });
        });
    }

    let on_microphone = talk.clone();
    entry.connect_icon_press(move |_, icon| {
        if icon == gtk::EntryIconPosition::Secondary {
            on_microphone();
        }
    });

    let keys = gtk::EventControllerKey::new();
    // "Capture" = we see each key before the entry does, so a Space that means "talk" isn't typed.
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    let space_held = Rc::new(Cell::new(false)); // a held key repeats; only its first press counts
    {
        let (entry, state, space_held) = (entry.clone(), state.clone(), space_held.clone());
        let close = close.clone();
        keys.connect_key_pressed(move |_, key, _, _| {
            let dictating = state.borrow().message.is_some();
            let no_words_yet = state.borrow().message.as_ref().is_some_and(|message| !message.typed && !message.finishing);
            match key {
                gdk::Key::Escape => {
                    // The first Esc cancels what's being said, the next one closes the box.
                    if !hush() {
                        close();
                    }
                }
                gdk::Key::space if dictating || entry.text().is_empty() => {
                    if !space_held.replace(true) {
                        talk();
                    }
                }
                gdk::Key::Return | gdk::Key::KP_Enter if dictating => talk(),
                // Typing before a word is said means they'd rather type: stop listening, and let the key through.
                _ if dictating && no_words_yet && key.to_unicode().is_some_and(|letter| !letter.is_control()) => {
                    hush();
                    return glib::Propagation::Proceed;
                }
                _ if dictating => {} // no typing in the middle of talking
                _ => return glib::Propagation::Proceed, // not ours: let the entry have it
            }
            glib::Propagation::Stop
        });
    }
    keys.connect_key_released(move |_, key, _, _| {
        if key == gdk::Key::space {
            space_held.set(false);
        }
    });
    window.add_controller(keys);
    // Show each window once so it's set up, then hide it until it's wanted.
    veil.present();
    veil.set_visible(false);
    window.present();
    window.set_visible(false);
    if start_open {
        open();
    }
    Rc::new(toggle)
}

/// If `text` starts with `word`, gives what comes after it: "Question, why?" and "question" give "why?".
fn after_word<'a>(text: &'a str, word: &str) -> Option<&'a str> {
    let rest = text.get(word.len()..).filter(|_| text[..word.len()].eq_ignore_ascii_case(word))?;
    let words = rest.trim_start_matches([' ', ',', ':', '.']);
    (words.len() < rest.len() && !words.is_empty()).then_some(words) // "typed it" doesn't start with "type"
}

/// Sound bars, one per level (0 to 100), centered; a quiet one is a dot.
fn draw_bars(pen: &cairo::Context, height: f64, levels: &VecDeque<f64>) {
    set_color(pen, ACCENT, 1.0);
    pen.set_line_width(4.0);
    pen.set_line_cap(cairo::LineCap::Round);
    for (at, level) in levels.iter().take(BARS).enumerate() {
        let x = at as f64 * 7.0 + 3.5;
        let half = level / 100.0 * (height - 8.0) / 2.0 + 0.1;
        pen.move_to(x, height / 2.0 - half);
        pen.line_to(x, height / 2.0 + half);
    }
    let _ = pen.stroke();
}

/// Put spoken words in the box, after anything already typed there.
fn add_words(entry: &gtk::Entry, words: &str) {
    entry.set_text(format!("{} {words}", entry.text().trim()).trim());
    entry.set_position(-1); // cursor at the end
}

/// Seconds since the program started, from the frame clock: drives the gear animation.
fn seconds(canvas: &gtk::DrawingArea) -> f64 {
    canvas.frame_clock().map(|clock| clock.frame_time() as f64 / 1e6).unwrap_or(0.0) // frame_time is in µs
}

// ---- the gears -------------------------------------------------------------------------------

/// Two meshed gears that stay in place; each turns on its own axle, in opposite directions.
///
/// Gear words: the *pitch radius* is where two gears' teeth meet; the *module* is the tooth size.
/// Two gears only mesh if their modules match, and then pitch radius = teeth × module / 2.
fn draw_gears(pen: &cairo::Context, height: f64, seconds: f64) {
    let module = 2.7;
    let (big_teeth, small_teeth) = (10.0, 7.0);
    let (big_radius, small_radius) = (big_teeth * module / 2.0, small_teeth * module / 2.0);
    let tilt = -0.45f64; // direction from the big gear to the small one: up and to the right a little
    let margin = big_radius + module + 1.0; // room for the big gear's teeth
    let big_center = (margin, height - margin); // big gear sits bottom-left
    // The small gear's center is exactly both pitch radii away, so the teeth just touch.
    let apart = big_radius + small_radius;
    let small_center = (big_center.0 + apart * tilt.cos(), big_center.1 + apart * tilt.sin());
    let big_angle = seconds * 2.0 * PI / 3.0; // one turn every 3 seconds
    // The small gear turns the other way (minus), faster by big_teeth / small_teeth, so the teeth
    // roll together. It starts facing the big gear (tilt + PI), half a tooth over (PI / small_teeth),
    // so its teeth fall into the big gear's gaps instead of hitting its teeth.
    let small_angle = tilt + PI + PI / small_teeth - (big_angle - tilt) * big_teeth / small_teeth;
    pen.set_source_rgb(0.85, 0.85, 0.88);
    gear(pen, big_center, big_radius, module, big_teeth as usize, big_angle);
    gear(pen, small_center, small_radius, module, small_teeth as usize, small_angle);
    let _ = pen.fill();
}

/// One gear outline with a hole in the middle, added to the current path.
fn gear(pen: &cairo::Context, center: (f64, f64), pitch_radius: f64, module: f64, teeth: usize, angle: f64) {
    let (center_x, center_y) = center;
    let (tip, root) = (pitch_radius + 0.85 * module, pitch_radius - module); // short, sturdy teeth
    let step = 2.0 * PI / teeth as f64; // angle from one tooth to the next
    let (half_root, half_tip) = (step * 0.3, step * 0.2); // half a tooth's width at its root and its tip
    // The point `distance` from the center, in the direction `at`.
    let point = |distance: f64, at: f64| (center_x + distance * at.cos(), center_y + distance * at.sin());
    for tooth in 0..teeth {
        let middle = angle + tooth as f64 * step;
        // Each tooth is a trapezoid: up one side, across the tip, down the other side.
        let corners = [
            point(root, middle - half_root),
            point(tip, middle - half_tip),
            point(tip, middle + half_tip),
            point(root, middle + half_root),
        ];
        let (first_x, first_y) = corners[0];
        if tooth == 0 { pen.move_to(first_x, first_y) } else { pen.line_to(first_x, first_y) }
        for &(x, y) in &corners[1..] {
            pen.line_to(x, y);
        }
        // Along the root circle to where the next tooth starts.
        pen.arc(center_x, center_y, root, middle + half_root, middle + step - half_root);
    }
    pen.close_path();
    // The axle hole. Drawn the other way round, so filling leaves it empty (the "nonzero" rule).
    pen.new_sub_path();
    pen.arc_negative(center_x, center_y, pitch_radius * 0.35, 0.0, -2.0 * PI);
}

/// Dim the whole screen except the region, and trace the region's edge.
fn draw_veil(pen: &cairo::Context, width: f64, height: f64, region: Rect) {
    // Even-odd: a spot is painted if it is inside an odd number of the rectangles. The screen is
    // one, the region a second inside it, so the region (inside two) stays clear: a hole.
    pen.set_fill_rule(cairo::FillRule::EvenOdd);
    pen.rectangle(0.0, 0.0, width, height);
    pen.rectangle(region.left, region.top, region.width(), region.height());
    set_color(pen, BLACK, 0.5);
    let _ = pen.fill();
    let edge = region.grown(1.0); // just outside, so the region itself stays clear
    set_color(pen, ACCENT, 1.0);
    pen.set_line_width(2.0);
    pen.rectangle(edge.left, edge.top, edge.width(), edge.height());
    let _ = pen.stroke();
}

/// Where the box's window goes (its top margin), so the box never hides the outlined region:
/// just under it, or just over it when there's no room under it. BOX_TOP without a region.
fn box_top(region: Option<Rect>, screen_height: i32) -> i32 {
    const CSS_MARGIN: i32 = 70; // .panel's margin: the bar starts this far into the window
    const BAR: i32 = 76; // the bar's height
    const ROOM: i32 = 360; // the bar plus a few lines of answer
    const SPACE: i32 = 16; // between the bar and the region
    let Some(region) = region else { return BOX_TOP };
    let (region_top, region_bottom) = (region.top as i32, region.bottom as i32);
    if region_bottom + ROOM <= screen_height {
        region_bottom + SPACE - CSS_MARGIN // under it
    } else if region_top - SPACE - BAR - CSS_MARGIN >= 0 {
        region_top - SPACE - BAR - CSS_MARGIN // over it
    } else {
        BOX_TOP // the region fills the screen: nowhere better
    }
}

// ---- asking Claude ------------------------------------------------------------------------------

/// A PNG's width and height. Every PNG stores them in bytes 16..24, as two big-endian numbers.
fn png_size(png: &[u8]) -> Option<(i32, i32)> {
    let number_at = |start: usize| {
        let bytes = png.get(start..start + 4)?;
        Some(u32::from_be_bytes(bytes.try_into().ok()?) as i32)
    };
    Some((number_at(16)?, number_at(20)?))
}

/// Screenshot of one screen, as PNG bytes.
fn grab(screen: &str) -> Option<Vec<u8>> {
    let out = Command::new("grim").args(["-o", screen, "-"]).output().ok()?;
    out.status.success().then_some(out.stdout)
}

/// Cut a PNG down to `crop`, shrink it to `out_width` wide and turn it into a JPEG (fewer tokens
/// than a full screenshot). ImageMagick reads the PNG on stdin and writes the JPEG to stdout.
fn shrink(png: &[u8], crop: Rect, out_width: u32) -> Result<Vec<u8>, String> {
    let geometry = format!("{}x{}+{}+{}", crop.width(), crop.height(), crop.left, crop.top); // like 300x200+10+20
    let mut child = Command::new("magick")
        .args(["-", "-crop", &geometry, "+repage", "-resize", &format!("{out_width}x")])
        .args(["-quality", "80", "jpg:-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|problem| format!("magick: {problem}"))?;
    // `?` after each step: if it failed, return that error from shrink() right here.
    child.stdin.take().ok_or("magick: no stdin")?.write_all(png).map_err(|problem| problem.to_string())?;
    Ok(child.wait_with_output().map_err(|problem| problem.to_string())?.stdout)
}

/// Start a program without blocking, and collect it when it ends: a finished child nobody waits for
/// stays as a zombie, and the Waybar gear (any child = busy) then spins forever.
fn spawn_reaped(command: &mut Command) {
    if let Ok(mut child) = command.spawn() {
        std::thread::spawn(move || child.wait());
    }
}

/// The claude command on the personal profile (never work), through claude-pool.
fn claude() -> Command {
    let mut command = Command::new("claude");
    command.args(["--as", "personal"]);
    // --setting-sources "" skips personal/shared/settings.json, which sets the same address for every other
    // session: claude-pool (~/.claude-profiles/common/bin/claude-pool.py) picks whichever account has quota.
    command.env("ANTHROPIC_BASE_URL", "http://127.0.0.1:8790");
    command
}

/// One claude call, about the whole screen or just the outlined `region` of it.
/// Returns the answer and shapes already in screen pixels.
fn ask(question: &str, history: &[(String, String)], png: Option<&[u8]>, region: Option<Rect>)
    -> Result<(String, Vec<String>), String> {
    let png = png.ok_or("no screenshot")?;
    let (screen_width, screen_height) = png_size(png).ok_or("bad screenshot")?;
    // ponytail: assumes screen scale 1 (slurp gives logical pixels, grim real ones); scale both if that changes.
    let crop = region.unwrap_or(Rect::sized(0.0, 0.0, screen_width as f64, screen_height as f64));
    let shot_width = (crop.width() as u32).min(SHOT_WIDTH); // a small region goes at full sharpness: better pointing
    let jpg = base64::engine::general_purpose::STANDARD.encode(shrink(png, crop, shot_width)?);
    // The last few questions and answers, oldest first, so follow-ups make sense.
    let earlier: String = history.iter().rev().take(HISTORY).rev()
        .map(|(question, answer)| format!("Earlier Q: {question}\nEarlier A: {answer}\n"))
        .collect();
    // One user message holding the picture and the text, the way `claude --input-format stream-json` reads it.
    let message = serde_json::json!({"type": "user", "message": {"role": "user", "content": [
        {"type": "image", "source": {"type": "base64", "media_type": "image/jpeg", "data": jpg}},
        {"type": "text", "text": format!("{earlier}{question}")}]}});
    // The answer must come back as JSON in this shape: {"reply": "...", "shapes": ["circle:…", …]}.
    let schema = r#"{"type":"object","required":["reply","shapes"],"properties":{
        "reply":{"type":"string"},"shapes":{"type":"array","items":{"type":"string"}}}}"#;

    let mut child = claude()
        .args(["-p", "--verbose", "--model", MODEL, "--input-format", "stream-json",
               "--output-format", "stream-json", "--tools", "", "--setting-sources", "",
               "--strict-mcp-config", "--no-session-persistence", "--disable-slash-commands"])
        .args(["--system-prompt", &prompt(shot_width, region.is_some()), "--json-schema", schema])
        .env("MAX_THINKING_TOKENS", "0") // no thinking: fewer output tokens
        .current_dir(std::env::temp_dir())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|problem| format!("claude: {problem}"))?;
    // Write the message, then let go of stdin (it closes at the end of this line): that's how claude
    // knows the message is complete.
    child.stdin.take().ok_or("claude: no stdin")?
        .write_all(message.to_string().as_bytes()).map_err(|problem| problem.to_string())?;
    let out = child.wait_with_output().map_err(|problem| problem.to_string())?;

    // claude prints one JSON object per line; the last "result" one holds the answer.
    let result = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|line| line["type"] == "result")
        .last();
    let Some(result) = result.filter(|result| result["is_error"] != true && result["structured_output"].is_object()) else {
        let errors = String::from_utf8_lossy(&out.stderr).trim().replace('\n', " ");
        let last_200: String = errors.chars().skip(errors.chars().count().saturating_sub(200)).collect();
        return Err(if last_200.is_empty() { "no answer".into() } else { last_200 });
    };
    let answer = &result["structured_output"];
    // Claude's shapes are in the sent picture's pixels: stretch them back up and move them to the crop.
    let scale = crop.width() / shot_width as f64;
    let shapes = answer["shapes"].as_array().into_iter().flatten()
        .filter_map(|shape| shape.as_str().and_then(|text| to_screen(text, scale, (crop.left, crop.top))))
        .collect();
    Ok((answer["reply"].as_str().unwrap_or("").to_string(), shapes))
}

/// Ask `ink` (next to this program) to circle things on that screen.
fn draw_on_screen(screen: &str, shapes: &[String]) {
    let ink = std::env::current_exe().map(|me| me.with_file_name("ink")).unwrap_or_else(|_| "ink".into());
    spawn_reaped(Command::new(ink).args(["--output", screen, "--secs", "40"]).args(shapes));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finished_children_are_collected() {
        // a finished child that nobody waits for stays as a zombie, and the Waybar gear spins forever
        spawn_reaped(&mut Command::new("true"));
        std::thread::sleep(Duration::from_millis(300));
        let me = std::process::id().to_string();
        // /proc/<pid>/stat: "pid (name) STATE PARENT …". A zombie child of ours has state Z and parent = me.
        let zombies = std::fs::read_dir("/proc").unwrap().flatten().filter(|process| {
            let stat = std::fs::read_to_string(process.path().join("stat")).unwrap_or_default();
            let fields: Vec<&str> = stat.rsplit(") ").next().unwrap_or("").split(' ').collect();
            fields.len() > 1 && fields[0] == "Z" && fields[1] == me
        }).count();
        assert_eq!(zombies, 0);
    }

    #[test]
    fn the_box_never_hides_the_region() {
        assert_eq!(box_top(None, 1440), 220);
        // room under the region: the bar's top (window top + 70px CSS margin) sits 16px under it
        assert_eq!(box_top(Some(Rect::sized(100.0, 100.0, 400.0, 300.0)), 1440), 400 + 16 - 70);
        // region near the bottom: the bar's bottom sits 16px over it
        assert_eq!(box_top(Some(Rect::sized(100.0, 900.0, 400.0, 500.0)), 1440), 900 - 16 - 76 - 70);
        // region fills the screen: nowhere to go, keep the usual spot
        assert_eq!(box_top(Some(Rect::sized(0.0, 0.0, 2560.0, 1440.0)), 1440), 220);
    }

    #[test]
    fn finds_what_comes_after_a_word() {
        assert_eq!(after_word("Question, why?", "question"), Some("why?"));
        assert_eq!(after_word("type hello there", "type"), Some("hello there"));
        assert_eq!(after_word("typed it", "type"), None);
        assert_eq!(after_word("type", "type"), None);
        assert_eq!(after_word("é", "type"), None); // shorter, and not plain letters: no panic
    }

    #[test]
    fn reads_png_size() {
        let mut png = vec![0u8; 24];
        png[16..20].copy_from_slice(&2560u32.to_be_bytes());
        png[20..24].copy_from_slice(&1440u32.to_be_bytes());
        assert_eq!(png_size(&png), Some((2560, 1440)));
        assert_eq!(png_size(&png[..20]), None); // cut short: no panic, just nothing
    }

    #[test]
    fn claude_goes_through_the_pool() {
        let command = claude();
        let url = command.get_envs().find(|(name, _)| *name == "ANTHROPIC_BASE_URL").and_then(|(_, value)| value);
        assert_eq!(url.and_then(|value| value.to_str()), Some("http://127.0.0.1:8790"));
    }
}
