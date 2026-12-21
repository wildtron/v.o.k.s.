//! ink: draw circles, boxes, arrows and labels on top of a screen for a few seconds.
//! Clicks go through to the apps underneath, except on the round coral × button next to the drawing.
//!
//!   ink [--output DP-4] [--secs 20] circle:X,Y,R[:label] box:X1,Y1,X2,Y2[:label]
//!       arrow:X1,Y1,X2,Y2[:label] text:X,Y:label
//!
//! Coordinates are screen pixels (the same as `grim -o DP-4`). A new drawing replaces the old one.

use gtk4 as gtk;
use gtk::cairo;
use gtk::glib;
use gtk::prelude::*;
use gtk4_layer_shell::{Edge, KeyboardMode, LayerShell};
use screen_ink::{make_overlay, parse, pid_file, put_on_screen, running_pid, signal, Shape, ACCENT};
use std::f64::consts::PI;
use std::time::Duration;

const PILL: (f64, f64, f64, f64) = (0.11, 0.12, 0.15, 0.92); // same dark as the ask box
const FONT: &str = "Noto Sans";
const FONT_SIZE: f64 = 22.0;
const EDGE: f64 = 16.0; // labels keep this far from the screen's edges
const TOP: f64 = 30.0 + EDGE; // …and below the 30px Waybar
const GAP: f64 = 12.0; // space between a shape and its label
const CLOSE_R: f64 = 22.0; // radius of the × button
const FADE_MS: u64 = 250; // matches the CSS transition

/// Center of the × button, next to everything drawn (`drawn` = x1, y1, x2, y2 around all of it):
/// beside its top-right corner, or its top-left if the right side is off the screen.
fn close_center(drawn: (f64, f64, f64, f64), screen: (f64, f64)) -> (f64, f64) {
    let (x1, y1, x2, _) = drawn;
    let (sw, sh) = screen;
    let right = x2 + GAP + CLOSE_R;
    let x = if right + CLOSE_R + EDGE <= sw { right } else { x1 - GAP - CLOSE_R };
    let x = x.max(EDGE + CLOSE_R).min(sw - EDGE - CLOSE_R);
    (x, (y1 + CLOSE_R).max(TOP + CLOSE_R).min(sh - EDGE - CLOSE_R))
}

/// Top-left corner of a label `size` big, for a shape whose bounds are `target` (x1, y1, x2, y2):
/// above the shape, or below it if there's no room above; centered on it if it's a point
/// (an arrow's tail, or text). Always fully on the screen, and never under the Waybar.
fn label_pos(target: (f64, f64, f64, f64), size: (f64, f64), screen: (f64, f64)) -> (f64, f64) {
    let (x1, y1, x2, y2) = target;
    let (w, h) = size;
    let (sw, sh) = screen;
    let (x, y) = if (x1, y1) == (x2, y2) {
        (x1 - w / 2.0, y1 - h / 2.0)
    } else if y1 - GAP - h >= TOP {
        (x1, y1 - GAP - h)
    } else {
        (x1, y2 + GAP)
    };
    (x.min(sw - EDGE - w).max(EDGE), y.min(sh - EDGE - h).max(TOP))
}

fn main() -> glib::ExitCode {
    let mut output = "DP-4".to_string();
    let mut secs = 20;
    let mut shapes = Vec::new();
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--output" => output = args.next().unwrap_or(output),
            "--secs" => secs = args.next().and_then(|s| s.parse().ok()).unwrap_or(secs),
            _ => match parse(&a) {
                Ok(s) => shapes.push(s),
                Err(e) => {
                    eprintln!("ink: {e}");
                    return glib::ExitCode::FAILURE;
                }
            },
        }
    }
    if shapes.is_empty() {
        eprintln!("usage: ink [--output DP-4] [--secs 20] circle:X,Y,R:label box:X1,Y1,X2,Y2:label ...");
        return glib::ExitCode::FAILURE;
    }
    screen_ink::preload_layer_shell();

    // A new drawing replaces the old one, so drawings never pile up or linger.
    let pids = pid_file("screen-ink");
    if let Some(old) = running_pid(&pids, "ink") {
        signal(old, 15);
    }
    let _ = std::fs::write(&pids, std::process::id().to_string());

    let app = gtk::Application::builder().build();
    app.connect_activate(move |app| show(app, &output, secs, shapes.clone()));
    app.run_with_args::<&str>(&[])
}

fn show(app: &gtk::Application, output: &str, secs: u32, shapes: Vec<Shape>) {
    let win = gtk::ApplicationWindow::new(app);
    make_overlay(&win);
    for edge in [Edge::Left, Edge::Right, Edge::Top, Edge::Bottom] {
        win.set_anchor(edge, true); // stretch over the whole screen
    }
    win.set_exclusive_zone(-1); // ignore panels: our pixels are the screen's pixels
    win.set_keyboard_mode(KeyboardMode::None); // never take the keyboard
    put_on_screen(&win, output);
    screen_ink::add_css(&format!(
        "window {{ background: transparent; }}
         drawingarea {{ opacity: 1; transition: opacity {FADE_MS}ms ease-out; }}
         drawingarea.hidden {{ opacity: 0; }}"
    ));

    let area = gtk::DrawingArea::new();
    area.add_css_class("hidden");
    area.set_draw_func(move |area, cr, w, h| {
        let (cx, cy) = draw(cr, w as f64, h as f64, &shapes);
        // Clicks pass through everything except the × button (only known once labels are measured).
        let Some(surface) = area.native().and_then(|n| n.surface()) else { return };
        let (x, y, d) = ((cx - CLOSE_R) as i32, (cy - CLOSE_R) as i32, (2.0 * CLOSE_R) as i32);
        surface.set_input_region(Some(&cairo::Region::create_rectangle(&cairo::RectangleInt::new(x, y, d, d))));
    });
    let close = {
        let (app, area) = (app.clone(), area.clone());
        move || {
            area.add_css_class("hidden"); // fade out, then quit
            let app = app.clone();
            glib::timeout_add_local_once(Duration::from_millis(FADE_MS), move || app.quit());
        }
    };
    let click = gtk::GestureClick::new();
    let c = close.clone();
    click.connect_pressed(move |_, _, _, _| c()); // only the × button gets clicks
    area.add_controller(click);
    win.set_child(Some(&area));
    win.present();

    let a = area.clone();
    glib::timeout_add_local_once(Duration::from_millis(16), move || a.remove_css_class("hidden")); // fade in
    glib::timeout_add_seconds_local_once(secs, close);
}

/// Draw every shape and the × button next to them. Returns the button's center.
fn draw(cr: &cairo::Context, w: f64, h: f64, shapes: &[Shape]) -> (f64, f64) {
    let mut drawn = (f64::MAX, f64::MAX, f64::MIN, f64::MIN); // grows around everything drawn
    let mut grow = |(x1, y1, x2, y2): (f64, f64, f64, f64)| {
        drawn = (drawn.0.min(x1), drawn.1.min(y1), drawn.2.max(x2), drawn.3.max(y2));
    };
    cr.set_line_cap(cairo::LineCap::Round);
    cr.set_line_join(cairo::LineJoin::Round);
    cr.select_font_face(FONT, cairo::FontSlant::Normal, cairo::FontWeight::Bold);
    cr.set_font_size(FONT_SIZE);
    let (r, g, b) = ACCENT;
    for shape in shapes {
        cr.new_path();
        // Draw the shape, and note its bounds so the label can sit next to it.
        let (target, label) = match shape {
            Shape::Circle { x, y, r, label } => {
                cr.arc(*x, *y, *r, 0.0, 2.0 * PI);
                ink_stroke(cr, true);
                ((x - r, y - r, x + r, y + r), label)
            }
            Shape::Box { x1, y1, x2, y2, label } => {
                let (x1, y1, x2, y2) = (x1.min(*x2) - 4.0, y1.min(*y2) - 4.0, x1.max(*x2) + 4.0, y1.max(*y2) + 4.0);
                rounded(cr, x1, y1, x2 - x1, y2 - y1, 10.0);
                ink_stroke(cr, true);
                ((x1, y1, x2, y2), label)
            }
            Shape::Arrow { x1, y1, x2, y2, label } => {
                let a = (y2 - y1).atan2(x2 - x1);
                let (len, half) = (22.0, 12.0); // head length and half-width
                let base = (x2 - len * a.cos(), y2 - len * a.sin());
                cr.move_to(*x1, *y1);
                cr.line_to(base.0, base.1); // the shaft stops where the head starts
                ink_stroke(cr, false);
                cr.move_to(*x2, *y2);
                cr.line_to(base.0 + half * a.sin(), base.1 - half * a.cos());
                cr.line_to(base.0 - half * a.sin(), base.1 + half * a.cos());
                cr.close_path();
                cr.set_source_rgba(0.0, 0.0, 0.0, 0.35);
                cr.set_line_width(5.0);
                let _ = cr.stroke_preserve();
                cr.set_source_rgb(r, g, b);
                let _ = cr.fill();
                grow((x1.min(*x2), y1.min(*y2), x1.max(*x2), y1.max(*y2)));
                ((*x1, *y1, *x1, *y1), label)
            }
            Shape::Text { x, y, label } => ((*x, *y, *x, *y), label),
        };
        grow(target);
        if !label.is_empty() {
            if let Some(pill) = draw_label(cr, target, label, (w, h)) {
                grow(pill);
            }
        }
    }
    let center = close_center(drawn, (w, h));
    draw_close_button(cr, center);
    center
}

/// Stroke the current path twice: a soft dark edge, then the color on top, so it reads on any background.
fn ink_stroke(cr: &cairo::Context, tint_inside: bool) {
    let (r, g, b) = ACCENT;
    if tint_inside {
        cr.set_source_rgba(r, g, b, 0.10);
        let _ = cr.fill_preserve();
    }
    cr.set_source_rgba(0.0, 0.0, 0.0, 0.22);
    cr.set_line_width(8.0);
    let _ = cr.stroke_preserve();
    cr.set_source_rgb(r, g, b);
    cr.set_line_width(4.0);
    let _ = cr.stroke();
}

/// A rounded rectangle, added to the current path.
fn rounded(cr: &cairo::Context, x: f64, y: f64, w: f64, h: f64, r: f64) {
    let r = r.min(w / 2.0).min(h / 2.0);
    cr.new_sub_path();
    cr.arc(x + w - r, y + r, r, -PI / 2.0, 0.0);
    cr.arc(x + w - r, y + h - r, r, 0.0, PI / 2.0);
    cr.arc(x + r, y + h - r, r, PI / 2.0, PI);
    cr.arc(x + r, y + r, r, PI, 1.5 * PI);
    cr.close_path();
}

/// A dark pill with a colored dot and white text, like the ask box. Returns where it went.
fn draw_label(cr: &cairo::Context, target: (f64, f64, f64, f64), text: &str, screen: (f64, f64))
    -> Option<(f64, f64, f64, f64)> {
    let (Ok(fe), Ok(te)) = (cr.font_extents(), cr.text_extents(text)) else { return None };
    let (pad_x, pad_y, dot) = (14.0, 8.0, 8.0);
    let h = fe.ascent() + fe.descent() + 2.0 * pad_y; // from the font, so every pill is the same height
    let w = pad_x + dot + 10.0 + te.x_advance() + pad_x;
    let (x, y) = label_pos(target, (w, h), screen);
    rounded(cr, x, y, w, h, h / 2.0);
    let (pr, pg, pb, pa) = PILL;
    cr.set_source_rgba(pr, pg, pb, pa);
    let _ = cr.fill_preserve();
    cr.set_source_rgba(1.0, 1.0, 1.0, 0.14);
    cr.set_line_width(1.0);
    let _ = cr.stroke();
    let (r, g, b) = ACCENT;
    cr.set_source_rgb(r, g, b);
    cr.arc(x + pad_x + dot / 2.0, y + h / 2.0, dot / 2.0, 0.0, 2.0 * PI);
    let _ = cr.fill();
    cr.set_source_rgb(0.96, 0.96, 0.97);
    cr.move_to(x + pad_x + dot + 10.0, y + pad_y + fe.ascent());
    let _ = cr.show_text(text);
    cr.new_path();
    Some((x, y, x + w, y + h))
}

/// A round coral button with a white ×, edged like the shapes so it shows on any background.
fn draw_close_button(cr: &cairo::Context, (cx, cy): (f64, f64)) {
    cr.new_path();
    cr.arc(cx, cy, CLOSE_R, 0.0, 2.0 * PI);
    cr.set_source_rgba(0.0, 0.0, 0.0, 0.22);
    cr.set_line_width(6.0);
    let _ = cr.stroke_preserve();
    let (r, g, b) = ACCENT;
    cr.set_source_rgb(r, g, b);
    let _ = cr.fill();
    let k = 7.0;
    cr.move_to(cx - k, cy - k);
    cr.line_to(cx + k, cy + k);
    cr.move_to(cx + k, cy - k);
    cr.line_to(cx - k, cy + k);
    cr.set_source_rgb(1.0, 1.0, 1.0);
    cr.set_line_width(3.0);
    let _ = cr.stroke();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn close_button_sits_next_to_the_drawing() {
        let screen = (2560.0, 1440.0);
        // right of the top-right corner, its top lined up with the drawing's top
        assert_eq!(close_center((100.0, 500.0, 400.0, 700.0), screen), (400.0 + GAP + CLOSE_R, 500.0 + CLOSE_R));
        // no room on the right: left of the top-left corner
        assert_eq!(close_center((2000.0, 500.0, 2550.0, 700.0), screen), (2000.0 - GAP - CLOSE_R, 500.0 + CLOSE_R));
        // never under the Waybar or off the bottom
        assert_eq!(close_center((100.0, 0.0, 400.0, 10.0), screen).1, TOP + CLOSE_R);
        assert_eq!(close_center((100.0, 1430.0, 400.0, 1440.0), screen).1, 1440.0 - EDGE - CLOSE_R);
    }

    #[test]
    fn labels_stay_on_screen() {
        let screen = (2560.0, 1440.0);
        // room above: sits above the shape, lined up with its left edge
        assert_eq!(label_pos((100.0, 500.0, 200.0, 600.0), (150.0, 40.0), screen), (100.0, 448.0));
        // no room above: goes below
        assert_eq!(label_pos((100.0, 20.0, 200.0, 80.0), (150.0, 40.0), screen), (100.0, 92.0));
        // near the right edge: pulled left so it fits
        assert_eq!(label_pos((2500.0, 500.0, 2550.0, 550.0), (150.0, 40.0), screen), (2394.0, 448.0));
        // near the bottom-left corner: pushed up and right
        assert_eq!(label_pos((-50.0, 10.0, 0.0, 1430.0), (150.0, 40.0), screen), (16.0, 1384.0));
        // never under the Waybar
        assert_eq!(label_pos((100.0, 90.0, 200.0, 100.0), (150.0, 40.0), screen), (100.0, 112.0));
        // a point (arrow tail, text): centered on it, like a callout
        assert_eq!(label_pos((500.0, 500.0, 500.0, 500.0), (150.0, 40.0), screen), (425.0, 480.0));
    }
}
