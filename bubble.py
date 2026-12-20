#!/usr/bin/env python3
"""A Spotlight-style box (Mod+/). Ask anything, press Enter: a fresh, small Claude answers,
looking at a screenshot when the question is about the screen, and circles things with ink.py.

  bubble.py [--output DP-4]   run it hidden in the background (niri starts it at login);
                              without --output it opens on the screen you are working on
  bubble.py --toggle          open/close it (niri: Mod+/); starts it if it is not running
"""
import base64, json, os, signal, subprocess, sys, tempfile, threading

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
from ink import LIB, parse, ptr  # noqa: E402

MODEL = "sonnet"        # fewer tokens than this session: short prompt, no tools, one small screenshot
SHOT_W = 960            # screenshot width sent; 960 keeps pointing accurate at ~700 image tokens
PIDFILE = f"/run/user/{os.getuid()}/screen-ink-bubble.pid"
HISTORY = 3             # past questions/answers sent along, as text, for follow-ups
PROMPT = f"""You are a helpful assistant answering any question, on any topic. You also get a {SHOT_W}px-wide
screenshot of the user's screen: use it only when the question is about something on screen.
Answer in plain, everyday words, usually 1-3 short sentences; longer only if the question needs it.
When pointing helps, add shapes in screenshot pixels: circle:X,Y,R:label | box:X1,Y1,X2,Y2:label |
arrow:X1,Y1,X2,Y2:label (labels 2-5 words). Otherwise leave shapes empty."""
SCHEMA = json.dumps({"type": "object", "required": ["reply", "shapes"], "properties": {
    "reply": {"type": "string"}, "shapes": {"type": "array", "items": {"type": "string"}}}})


def scale_shape(s, k):
    """Shape string from screenshot pixels to screen pixels. Bad shapes give None."""
    try:
        kind, vals, label = parse(s)
    except ValueError:
        return None
    nums = ",".join(str(round(v * k)) for v in vals)
    return f"{kind}:{nums}:{label}" if label else f"{kind}:{nums}"


def grab(output):
    return subprocess.run(["grim", "-o", output, "-"], capture_output=True, check=True).stdout


def ask(question, history, png):
    """Screenshot, one claude call. Returns (reply, shapes in screen pixels)."""
    width = int.from_bytes(png[16:20], "big")
    jpg = subprocess.run(["magick", "-", "-resize", f"{SHOT_W}x", "-quality", "80", "jpg:-"],
                         input=png, capture_output=True, check=True).stdout
    past = "".join(f"Earlier Q: {q}\nEarlier A: {a}\n" for q, a in history[-HISTORY:])
    msg = {"type": "user", "message": {"role": "user", "content": [
        {"type": "image", "source": {"type": "base64", "media_type": "image/jpeg",
                                     "data": base64.b64encode(jpg).decode()}},
        {"type": "text", "text": past + question}]}}
    out = subprocess.run(
        ["claude", "--as", "personal",   # personal profile only, never work
         "-p", "--verbose", "--model", MODEL, "--input-format", "stream-json",
         "--output-format", "stream-json", "--tools", "", "--setting-sources", "", "--strict-mcp-config",
         "--no-session-persistence", "--disable-slash-commands", "--system-prompt", PROMPT,
         "--json-schema", SCHEMA],
        input=json.dumps(msg), capture_output=True, text=True, timeout=120, cwd=tempfile.gettempdir(),
        env={**os.environ, "MAX_THINKING_TOKENS": "0"})   # no thinking: fewer output tokens
    lines = [json.loads(l) for l in out.stdout.splitlines() if l.startswith("{")]
    res = next((l for l in reversed(lines) if l.get("type") == "result"), None)
    if not res or res.get("is_error") or not res.get("structured_output"):
        raise RuntimeError((res or {}).get("result") or out.stderr.strip()[-200:] or "no answer")
    o, k = res["structured_output"], width / SHOT_W
    return o["reply"], [x for x in (scale_shape(s, k) for s in o["shapes"]) if x]


def focused_output():
    try:
        return json.loads(subprocess.run(["niri", "msg", "-j", "focused-output"],
                                         capture_output=True, text=True, timeout=2).stdout)["name"]
    except Exception:
        return None


CSS = b"""
window { background: transparent; }
.panel { background: rgba(28,30,38,.96); border-radius: 26px; padding: 12px 18px; margin: 70px;   /* room for the whole shadow: margin > offset + blur */
         border: 1px solid rgba(255,255,255,.12); box-shadow: 0 10px 36px rgba(0,0,0,.38);
         min-width: 760px; opacity: 1;
         transition: min-width 420ms cubic-bezier(.2,.9,.25,1.12), border-radius 420ms ease,
                     padding 420ms ease, opacity 200ms ease-out; }
.panel.thinking { min-width: 190px; border-radius: 30px; padding: 10px 22px; }
.panel.hidden { opacity: 0; }
.panel entry { font-size: 26px; min-height: 52px; background: transparent; border: none;
               box-shadow: none; outline: none; color: #fff; }
.think { color: #d8d8e0; font-size: 20px; min-height: 52px; animation: pulse 1.4s ease-in-out infinite; }
.gear { color: #d8d8e0; -gtk-icon-size: 22px; animation: spin 1.6s linear infinite; }
@keyframes spin { from { -gtk-icon-transform: rotate(0deg); } to { -gtk-icon-transform: rotate(360deg); } }
@keyframes pulse { 0% { opacity: .35; } 50% { opacity: 1; } 100% { opacity: .35; } }
.reply { color: #e8e8ee; font-size: 18px; margin: 4px 4px 6px; }
"""
EASE_MS = 420   # matches the CSS morph


def run(output, start_open=False):
    import gi
    gi.require_version("Gtk", "4.0")
    gi.require_version("GLibUnix", "2.0")
    from gi.repository import Gtk, Gdk, GLib, GLibUnix
    ls = __import__("ctypes").CDLL(LIB)
    app = Gtk.Application()
    history = []

    def activate(app):
        win = Gtk.ApplicationWindow(application=app)
        w = ptr(win)
        ls.gtk_layer_init_for_window(w)
        ls.gtk_layer_set_layer(w, 3)               # OVERLAY
        ls.gtk_layer_set_anchor(w, 2, True)        # TOP, centered left-right: like Spotlight
        ls.gtk_layer_set_margin(w, 2, 220)   # 260 minus the extra 40px of CSS margin
        css = Gtk.CssProvider()
        css.load_from_data(CSS)
        Gtk.StyleContext.add_provider_for_display(Gdk.Display.get_default(), css, 800)
        st = {"out": None, "png": None, "busy": False}

        def use_screen(name):
            """Put the box on that screen; it is hidden whenever this runs, so it just moves."""
            mons = Gdk.Display.get_default().get_monitors()
            for i in range(mons.get_n_items()):
                if mons.get_item(i).get_connector() == name:
                    ls.gtk_layer_set_monitor(w, ptr(mons.get_item(i)))
                    st["out"] = name
        use_screen(output or focused_output() or "DP-4")

        entry = Gtk.Entry(placeholder_text="Ask anything…", hexpand=True)
        entry.set_icon_from_icon_name(Gtk.EntryIconPosition.PRIMARY, "system-search-symbolic")
        gear = Gtk.Image(icon_name="emblem-system-symbolic")   # spins while it waits
        gear.add_css_class("gear")
        label = Gtk.Label(label="Thinking…")
        label.add_css_class("think")
        think = Gtk.Box(spacing=10, halign=Gtk.Align.CENTER)
        think.append(gear); think.append(label)
        stack = Gtk.Stack(transition_type=Gtk.StackTransitionType.CROSSFADE, transition_duration=220,
                          interpolate_size=True, hhomogeneous=False)
        stack.add_named(entry, "ask"); stack.add_named(think, "think")
        reply = Gtk.Label(wrap=True, xalign=0, max_width_chars=64)
        reply.add_css_class("reply")
        drop = Gtk.Revealer(transition_type=Gtk.RevealerTransitionType.SLIDE_DOWN, transition_duration=EASE_MS)
        drop.set_child(reply)
        panel = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, halign=Gtk.Align.CENTER)
        panel.add_css_class("panel")
        panel.append(stack); panel.append(drop)
        win.set_child(panel)

        def open_box():
            if not output:
                use_screen(focused_output() or st["out"])
            st["png"] = grab(st["out"])                # before the box shows, so it never hides anything
            panel.add_css_class("hidden")
            ls.gtk_layer_set_keyboard_mode(w, 1)       # EXCLUSIVE while open: type right away
            win.set_visible(True)
            GLib.timeout_add(16, lambda: panel.remove_css_class("hidden") or False)   # fade in
            entry.grab_focus()

        def close_box():
            panel.add_css_class("hidden")              # fade out, then really hide
            ls.gtk_layer_set_keyboard_mode(w, 0)

            def gone():
                win.set_visible(False)
                drop.set_reveal_child(False); entry.set_text("")
                return False
            GLib.timeout_add(210, gone)

        def toggle(*_):
            close_box() if win.get_visible() and not panel.has_css_class("hidden") else open_box()
            return True

        def answered(q, text):
            st["busy"] = False
            panel.remove_css_class("thinking")         # pill grows back to the full bar…
            stack.set_visible_child_name("ask")
            reply.set_text(f"{q}\n→ {text}")
            GLib.timeout_add(EASE_MS // 2, lambda: drop.set_reveal_child(True) or False)   # …then the answer drops in
            entry.grab_focus()
            return False

        def send(*_):
            q = entry.get_text().strip()
            if not q or st["busy"]:
                return
            st["busy"] = True
            entry.set_text("")
            drop.set_reveal_child(False)
            stack.set_visible_child_name("think")      # morph the bar into a small "Thinking…" pill
            panel.add_css_class("thinking")
            png, out = st["png"], st["out"]

            def work():
                try:
                    text, shapes = ask(q, history, png)
                    history.append((q, text))
                    if shapes:
                        subprocess.Popen([sys.executable, os.path.join(HERE, "ink.py"), "--output", out,
                                          "--secs", "40", *shapes])
                except Exception as e:   # show it in the box; never crash
                    text = f"Sorry, that failed: {e}"
                GLib.idle_add(answered, q, text)
            threading.Thread(target=work, daemon=True).start()

        keys = Gtk.EventControllerKey()
        keys.connect("key-pressed", lambda c, kv, kc, s_: kv == Gdk.KEY_Escape and (close_box() or True))
        win.add_controller(keys)
        GLibUnix.signal_add(GLib.PRIORITY_DEFAULT, signal.SIGUSR1, toggle)   # --toggle / Mod+/
        entry.connect("activate", send)
        win.present()
        win.set_visible(False)
        if start_open:
            open_box()

    app.connect("activate", activate)
    app.run([])


def check():
    assert scale_shape("circle:10,20,5:Overlays", 2) == "circle:20,40,10:Overlays"
    assert scale_shape("box:1,2,3,4", 2) == "box:2,4,6,8"
    assert scale_shape("blob:1,2", 2) is None and scale_shape("circle:1,2", 2) is None
    print("ok")


if __name__ == "__main__":
    if sys.argv[1:] == ["--check"]:
        check(); sys.exit()
    if "--toggle" in sys.argv:
        try:
            pid = int(open(PIDFILE).read())
            if "bubble.py" in open(f"/proc/{pid}/cmdline").read():   # never signal a reused pid
                os.kill(pid, signal.SIGUSR1); sys.exit()
        except (OSError, ValueError):
            pass                                          # not running: start it, already open
    output = sys.argv[sys.argv.index("--output") + 1] if "--output" in sys.argv else None
    if LIB not in os.environ.get("LD_PRELOAD", ""):      # must load before libwayland-client
        os.environ["LD_PRELOAD"] = LIB
        os.execv(sys.executable, [sys.executable] + sys.argv)
    open(PIDFILE, "w").write(str(os.getpid()))
    run(output, start_open="--toggle" in sys.argv)
