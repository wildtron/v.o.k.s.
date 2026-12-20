#!/usr/bin/env python3
"""Draw circles, boxes, arrows and labels on top of a screen for a few seconds.
Click-through, takes no focus. Coordinates are output pixels (match `grim -o OUTPUT`).

  ink.py [--output DP-4] [--secs 20] circle:X,Y,R[:label] box:X1,Y1,X2,Y2[:label]
         arrow:X1,Y1,X2,Y2[:label] text:X,Y:label
"""
import ctypes, math, os, sys

LIB = "/usr/lib64/libgtk4-layer-shell.so"
COLORS = [(1, .13, .31), (0, .88, .38), (1, .9, 0), (.2, .7, 1)]
ARITY = {"circle": 3, "box": 4, "arrow": 4, "text": 2}
CLOSE = (1200, 170, 160, 56)   # x, y, w, h of the clickable "close" button; the only spot that takes clicks


def parse(arg):
    kind, _, rest = arg.partition(":")
    nums, _, label = rest.partition(":")
    if kind not in ARITY:
        raise ValueError(f"unknown shape {kind!r}")
    vals = [float(v) for v in nums.split(",")]
    if len(vals) != ARITY[kind]:
        raise ValueError(f"{kind} needs {ARITY[kind]} numbers, got {len(vals)}")
    return kind, vals, label


def draw_close(cr):
    x, y, w, h = CLOSE
    cr.set_source_rgba(.85, .1, .2, .9); cr.rectangle(x, y, w, h); cr.fill()
    cr.set_source_rgb(1, 1, 1); cr.select_font_face("Sans", 0, 1); cr.set_font_size(30)
    cr.move_to(x + 18, y + 39); cr.show_text("X  close"); cr.new_path()


def draw_shapes(cr, shapes):
    draw_close(cr)
    cr.set_line_width(8)
    cr.select_font_face("Sans", 0, 1)
    cr.set_font_size(40)
    for i, (kind, v, label) in enumerate(shapes):
        cr.new_path(); cr.set_source_rgb(*COLORS[i % len(COLORS)])
        if kind == "circle":
            x, y, r = v
            cr.arc(x, y, r, 0, 2 * math.pi); cr.stroke()
            lx, ly = x - r, y - r - 14
        elif kind == "box":
            x1, y1, x2, y2 = v
            cr.rectangle(x1, y1, x2 - x1, y2 - y1); cr.stroke()
            lx, ly = x1, y1 - 14
        elif kind == "arrow":
            x1, y1, x2, y2 = v
            cr.move_to(x1, y1); cr.line_to(x2, y2); cr.stroke()
            a = math.atan2(y2 - y1, x2 - x1)
            for d in (2.6, -2.6):
                cr.move_to(x2, y2); cr.line_to(x2 + 40 * math.cos(a + d), y2 + 40 * math.sin(a + d))
            cr.stroke()
            lx, ly = x1, y1 - 14
        else:
            lx, ly = v
        if label:
            ext = cr.text_extents(label)
            ly = max(50, ly)
            cr.set_source_rgba(0, 0, 0, .75)
            cr.rectangle(lx - 8, ly - ext.height - 8, ext.width + 16, ext.height + 16); cr.fill()
            cr.set_source_rgb(*COLORS[i % len(COLORS)])
            cr.move_to(lx, ly); cr.show_text(label)


PIDFILE = f"/run/user/{os.getuid()}/screen-ink.pid"


def replace_previous():
    """A new drawing replaces the old one, so none linger. Only kills the pid we recorded, if it is still ink.py."""
    import signal
    try:
        pid = int(open(PIDFILE).read())
        if pid != os.getpid() and "ink.py" in open(f"/proc/{pid}/cmdline").read():
            os.kill(pid, signal.SIGTERM)
    except (OSError, ValueError):
        pass
    open(PIDFILE, "w").write(str(os.getpid()))


def ptr(obj):
    get = ctypes.pythonapi.PyCapsule_GetPointer
    get.restype, get.argtypes = ctypes.c_void_p, [ctypes.py_object, ctypes.c_char_p]
    return ctypes.c_void_p(get(obj.__gpointer__, None))


def run(output, secs, shapes):
    import gi
    gi.require_version("Gtk", "4.0")
    from gi.repository import Gtk, Gdk, GLib
    import cairo
    ls = ctypes.CDLL(LIB)
    app = Gtk.Application(application_id=None)

    def activate(app):
        win = Gtk.ApplicationWindow(application=app)
        w = ptr(win)
        ls.gtk_layer_init_for_window(w)
        ls.gtk_layer_set_layer(w, 3)                 # OVERLAY
        for edge in range(4):
            ls.gtk_layer_set_anchor(w, edge, True)
        ls.gtk_layer_set_exclusive_zone(w, -1)
        ls.gtk_layer_set_keyboard_mode(w, 0)         # NONE: never takes focus
        mons = Gdk.Display.get_default().get_monitors()
        for i in range(mons.get_n_items()):
            m = mons.get_item(i)
            if m.get_connector() == output:
                ls.gtk_layer_set_monitor(w, ptr(m))
        css = Gtk.CssProvider()
        css.load_from_data(b"window { background: transparent; }")
        Gtk.StyleContext.add_provider_for_display(Gdk.Display.get_default(), css, 800)
        area = Gtk.DrawingArea()
        area.set_draw_func(lambda a, cr, w_, h_: draw_shapes(cr, shapes))
        win.set_child(area)
        win.present()
        x, y, w_, h_ = CLOSE
        win.get_surface().set_input_region(cairo.Region(cairo.RectangleInt(x, y, w_, h_)))   # click-through except the button
        click = Gtk.GestureClick()
        click.connect("pressed", lambda *_: app.quit())
        area.add_controller(click)
        GLib.timeout_add_seconds(secs, app.quit)

    app.connect("activate", activate)
    app.run([])


def main(argv):
    output, secs, shapes = "DP-4", 20, []
    it = iter(argv)
    for a in it:
        if a == "--output": output = next(it)
        elif a == "--secs": secs = int(next(it))
        else: shapes.append(parse(a))
    if not shapes:
        sys.exit(__doc__)
    if LIB not in os.environ.get("LD_PRELOAD", ""):     # must load before libwayland-client
        os.environ["LD_PRELOAD"] = LIB
        os.execv(sys.executable, [sys.executable] + sys.argv)
    replace_previous()
    run(output, secs, shapes)


def check():
    assert parse("circle:1,2,3:Object tab") == ("circle", [1, 2, 3], "Object tab")
    assert parse("box:1,2,3,4") == ("box", [1, 2, 3, 4], "")
    assert parse("text:5,6:hi:there") == ("text", [5, 6], "hi:there")
    for bad in ("circle:1,2", "blob:1,2,3", "box:1,x,3,4"):
        try: parse(bad)
        except ValueError: continue
        raise AssertionError(bad)
    print("ok")


if __name__ == "__main__":
    check() if sys.argv[1:] == ["--check"] else main(sys.argv[1:])
