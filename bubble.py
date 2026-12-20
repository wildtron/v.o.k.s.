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


def ask(question, history, output):
    """Screenshot, one claude call. Returns (reply, shapes in screen pixels)."""
    png = subprocess.run(["grim", "-o", output, "-"], capture_output=True, check=True).stdout
    width = int.from_bytes(png[16:20], "big")
    jpg = subprocess.run(["magick", "-", "-resize", f"{SHOT_W}x", "-quality", "80", "jpg:-"],
                         input=png, capture_output=True, check=True).stdout
    past = "".join(f"Earlier Q: {q}\nEarlier A: {a}\n" for q, a in history[-HISTORY:])
    msg = {"type": "user", "message": {"role": "user", "content": [
        {"type": "image", "source": {"type": "base64", "media_type": "image/jpeg",
                                     "data": base64.b64encode(jpg).decode()}},
        {"type": "text", "text": past + question}]}}
    out = subprocess.run(
        ["claude", "-p", "--verbose", "--model", MODEL, "--input-format", "stream-json",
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


def run(output, start_open=False):
    import gi
    gi.require_version("Gtk", "4.0")
    from gi.repository import Gtk, Gdk, GLib
    ls = __import__("ctypes").CDLL(LIB)
    app = Gtk.Application()
    history = []

    def activate(app):
        win = Gtk.ApplicationWindow(application=app)
        w = ptr(win)
        ls.gtk_layer_init_for_window(w)
        ls.gtk_layer_set_layer(w, 3)               # OVERLAY
        ls.gtk_layer_set_anchor(w, 2, True)        # TOP, centered left-right: like Spotlight
        ls.gtk_layer_set_margin(w, 2, 260)
        screen = {"out": None}

        def use_screen(name):
            """Put the box on that screen; it is hidden whenever this runs, so it just moves."""
            mons = Gdk.Display.get_default().get_monitors()
            for i in range(mons.get_n_items()):
                if mons.get_item(i).get_connector() == name:
                    ls.gtk_layer_set_monitor(w, ptr(mons.get_item(i)))
                    screen["out"] = name
        use_screen(output or focused_output() or "DP-4")
        css = Gtk.CssProvider()
        css.load_from_data(b"""
            window { background: transparent; }
            .panel { background: rgba(28,30,38,.96); border-radius: 22px; padding: 14px 18px;
                     border: 1px solid rgba(255,255,255,.12); box-shadow: 0 12px 40px rgba(0,0,0,.5); margin: 30px; }
            .panel entry { font-size: 26px; min-width: 720px; min-height: 52px; background: transparent;
                           border: none; box-shadow: none; color: #fff; }
            .reply { color: #e8e8ee; font-size: 18px; margin: 6px 4px 2px; }""")
        Gtk.StyleContext.add_provider_for_display(Gdk.Display.get_default(), css, 800)

        entry = Gtk.Entry(placeholder_text="Ask anything…")
        entry.set_icon_from_icon_name(Gtk.EntryIconPosition.PRIMARY, "system-search-symbolic")
        reply = Gtk.Label(wrap=True, xalign=0, max_width_chars=60, visible=False)
        reply.add_css_class("reply")
        panel = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=4)
        panel.add_css_class("panel")
        panel.append(entry); panel.append(reply)
        rev = Gtk.Revealer(transition_type=Gtk.RevealerTransitionType.CROSSFADE, transition_duration=150)
        rev.set_child(panel)
        win.set_child(rev)

        def set_open(opening):
            rev.set_reveal_child(opening)
            ls.gtk_layer_set_keyboard_mode(w, 1 if opening else 0)   # EXCLUSIVE while open, NONE when hidden
            win.set_visible(opening)
            if opening:
                entry.grab_focus()

        def toggle(*_):
            if not win.get_visible() and not output:
                use_screen(focused_output() or screen["out"])
            set_open(not win.get_visible())
            return True

        def show(text):
            reply.set_text(text); reply.set_visible(True)
            entry.set_sensitive(True); set_open(True)

        def send(*_):
            q = entry.get_text().strip()
            if not q:
                return
            entry.set_text(""); entry.set_sensitive(False)
            set_open(False)                      # out of the way, so the screenshot shows what's behind it

            def work():
                try:
                    text, shapes = ask(q, history, screen["out"])
                    history.append((q, text))
                    if shapes:
                        subprocess.Popen([sys.executable, os.path.join(HERE, "ink.py"), "--output", screen["out"],
                                          "--secs", "40", *shapes])
                except Exception as e:   # show it in the box; never crash
                    text = f"Sorry, that failed: {e}"
                GLib.idle_add(show, f"{q}\n→ {text}")
            GLib.timeout_add(150, lambda: threading.Thread(target=work, daemon=True).start() and False)

        keys = Gtk.EventControllerKey()
        keys.connect("key-pressed", lambda c, kv, kc, st: kv == Gdk.KEY_Escape and (set_open(False) or True))
        win.add_controller(keys)
        gi.require_version("GLibUnix", "2.0")
        from gi.repository import GLibUnix
        GLibUnix.signal_add(GLib.PRIORITY_DEFAULT, signal.SIGUSR1, toggle)   # --toggle / Mod+/
        entry.connect("activate", send)
        win.present()
        set_open(start_open)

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
