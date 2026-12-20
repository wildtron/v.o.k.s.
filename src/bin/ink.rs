//! ink: draw circles, boxes, arrows and labels on top of a screen for a few seconds.
//! Clicks go through to the apps underneath, except on the red "X close" button.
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
use screen_ink::{make_overlay, parse, pid_file, put_on_screen, running_pid, signal, Shape};
use std::f64::consts::PI;

/// The close button: x, y, width, height. It is the only spot that takes clicks.
const CLOSE: (i32, i32, i32, i32) = (1200, 170, 160, 56);
const COLORS: [(f64, f64, f64); 4] = [(1.0, 0.13, 0.31), (0.0, 0.88, 0.38), (1.0, 0.9, 0.0), (0.2, 0.7, 1.0)];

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
    screen_ink::add_css("window { background: transparent; }");

    let area = gtk::DrawingArea::new();
    area.set_draw_func(move |_, cr, _, _| draw(cr, &shapes));
    let click = gtk::GestureClick::new();
    let app2 = app.clone();
    click.connect_pressed(move |_, _, _, _| app2.quit()); // only the close button gets clicks
    area.add_controller(click);
    win.set_child(Some(&area));
    win.present();

    // Clicks pass through everything except the close button.
    if let Some(surface) = win.surface() {
        let (x, y, w, h) = CLOSE;
        surface.set_input_region(Some(&cairo::Region::create_rectangle(&cairo::RectangleInt::new(x, y, w, h))));
    }
    let app2 = app.clone();
    glib::timeout_add_seconds_local_once(secs, move || app2.quit());
}

fn draw(cr: &cairo::Context, shapes: &[Shape]) {
    draw_close_button(cr);
    cr.set_line_width(8.0);
    cr.select_font_face("Sans", cairo::FontSlant::Normal, cairo::FontWeight::Bold);
    cr.set_font_size(40.0);
    for (i, shape) in shapes.iter().enumerate() {
        let (r, g, b) = COLORS[i % COLORS.len()];
        cr.new_path();
        cr.set_source_rgb(r, g, b);
        // Draw the shape, and work out where its label goes (just above it).
        let (lx, ly, label) = match shape {
            Shape::Circle { x, y, r, label } => {
                cr.arc(*x, *y, *r, 0.0, 2.0 * PI);
                let _ = cr.stroke();
                (x - r, y - r - 14.0, label)
            }
            Shape::Box { x1, y1, x2, y2, label } => {
                cr.rectangle(*x1, *y1, x2 - x1, y2 - y1);
                let _ = cr.stroke();
                (*x1, y1 - 14.0, label)
            }
            Shape::Arrow { x1, y1, x2, y2, label } => {
                cr.move_to(*x1, *y1);
                cr.line_to(*x2, *y2);
                let a = (y2 - y1).atan2(x2 - x1);
                for d in [2.6, -2.6] {
                    // two short strokes back from the tip make the arrow head
                    cr.move_to(*x2, *y2);
                    cr.line_to(x2 + 40.0 * (a + d).cos(), y2 + 40.0 * (a + d).sin());
                }
                let _ = cr.stroke();
                (*x1, y1 - 14.0, label)
            }
            Shape::Text { x, y, label } => (*x, *y, label),
        };
        if !label.is_empty() {
            draw_label(cr, lx, ly.max(50.0), label, (r, g, b));
        }
    }
}

/// Text on a dark box so it reads on any background.
fn draw_label(cr: &cairo::Context, x: f64, y: f64, text: &str, (r, g, b): (f64, f64, f64)) {
    let Ok(ext) = cr.text_extents(text) else { return };
    cr.set_source_rgba(0.0, 0.0, 0.0, 0.75);
    cr.rectangle(x - 8.0, y - ext.height() - 8.0, ext.width() + 16.0, ext.height() + 16.0);
    let _ = cr.fill();
    cr.set_source_rgb(r, g, b);
    cr.move_to(x, y);
    let _ = cr.show_text(text);
    cr.new_path();
}

fn draw_close_button(cr: &cairo::Context) {
    let (x, y, w, h) = CLOSE;
    let (x, y, w, h) = (x as f64, y as f64, w as f64, h as f64);
    cr.set_source_rgba(0.85, 0.1, 0.2, 0.9);
    cr.rectangle(x, y, w, h);
    let _ = cr.fill();
    cr.set_source_rgb(1.0, 1.0, 1.0);
    cr.select_font_face("Sans", cairo::FontSlant::Normal, cairo::FontWeight::Bold);
    cr.set_font_size(30.0);
    cr.move_to(x + 18.0, y + 39.0);
    let _ = cr.show_text("X  close");
    cr.new_path();
}
