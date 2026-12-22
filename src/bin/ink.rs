//! ink: draw circles, boxes, arrows and labels on top of a screen for a few seconds.
//! Clicks go through to the apps underneath, except on the round coral × button next to the drawing.
//!
//!   ink [--output DP-4] [--secs 20] circle:X,Y,R[:label] box:X1,Y1,X2,Y2[:label]
//!       arrow:X1,Y1,X2,Y2[:label] text:X,Y:label
//!
//! Coordinates are screen pixels (the same as `grim -o DP-4`). A new drawing replaces the old one.
//!
//! How a drawing is made (cairo): the "pen" (see `set_color` in lib.rs) first builds a *path*
//! (lines, arcs), then paints it. `stroke()` paints along the path and forgets it; `fill()` paints
//! inside it and forgets it. The `_preserve` versions keep the path, so the same shape can be
//! painted twice: that is how every shape gets a soft dark edge under its color, so it shows on
//! light and dark screens alike.
//!
//! Angles are in radians (a full turn is 2π), counted from 3 o'clock and turning clockwise,
//! because y grows downward on a screen.

use gtk4 as gtk;
use gtk::cairo;
use gtk::glib;
use gtk::prelude::*;
use gtk4_layer_shell::{Edge, KeyboardMode, LayerShell};
use screen_ink::{make_overlay, parse, pid_file, put_on_screen, running_pid, set_color, signal};
use screen_ink::{Color, Rect, Shape, ACCENT, BLACK, WHITE};
use std::f64::consts::PI;
use std::time::Duration;

const PILL: Color = (0.11, 0.12, 0.15); // label background: the same dark as the ask box
const LABEL_TEXT: Color = (0.96, 0.96, 0.97); // a soft white
const FONT: &str = "Noto Sans";
const FONT_SIZE: f64 = 22.0;
const EDGE: f64 = 16.0; // labels keep this far from the screen's edges
const TOP: f64 = 30.0 + EDGE; // …and below the 30px Waybar
const GAP: f64 = 12.0; // space between a shape and its label
const CLOSE_RADIUS: f64 = 22.0; // size of the round × button
const FADE_MS: u64 = 250; // matches the CSS transition

/// The screen's size, in pixels.
#[derive(Clone, Copy)]
struct Screen {
    width: f64,
    height: f64,
}

/// Center of the × button, next to everything drawn (`drawn` is the rectangle around all of it):
/// beside its top-right corner, or its top-left if the right side is off the screen.
fn close_center(drawn: Rect, screen: Screen) -> (f64, f64) {
    // It's a circle, so its center sits one radius in from the edge it lines up with.
    let on_the_right = drawn.right + GAP + CLOSE_RADIUS;
    let fits_on_the_right = on_the_right + CLOSE_RADIUS + EDGE <= screen.width;
    let x = if fits_on_the_right { on_the_right } else { drawn.left - GAP - CLOSE_RADIUS };
    let y = drawn.top + CLOSE_RADIUS;
    // `.clamp(low, high)` keeps a number in a range: the last word on staying on the screen.
    (
        x.clamp(EDGE + CLOSE_RADIUS, screen.width - EDGE - CLOSE_RADIUS),
        y.clamp(TOP + CLOSE_RADIUS, screen.height - EDGE - CLOSE_RADIUS),
    )
}

/// Top-left corner of a label `width` × `height` big, for the shape in `target`: above the shape,
/// or below it if there's no room above; centered on it if it's a point (an arrow's tail, or text).
/// Always fully on the screen, and never under the Waybar.
fn label_pos(target: Rect, (width, height): (f64, f64), screen: Screen) -> (f64, f64) {
    // An `if` is an expression in Rust: each branch gives a value, here the (left, top) to use.
    let (left, top) = if target.is_point() {
        (target.left - width / 2.0, target.top - height / 2.0)
    } else if target.top - GAP - height >= TOP {
        (target.left, target.top - GAP - height)
    } else {
        (target.left, target.bottom + GAP)
    };
    // Clamp last, so even a shape half off the screen gets a label you can read.
    // (Not `.clamp()`: that panics if a label is wider than the screen; min-then-max just pins it.)
    (left.min(screen.width - EDGE - width).max(EDGE), top.min(screen.height - EDGE - height).max(TOP))
}

fn main() -> glib::ExitCode {
    let mut output = "DP-4".to_string();
    let mut secs = 20;
    let mut shapes = Vec::new();
    let mut args = std::env::args().skip(1); // skip(1): the first one is the program's own name
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--output" => output = args.next().unwrap_or(output),
            "--secs" => secs = args.next().and_then(|text| text.parse().ok()).unwrap_or(secs),
            _ => match parse(&arg) {
                Ok(shape) => shapes.push(shape),
                Err(problem) => {
                    eprintln!("ink: {problem}");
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
    let window = gtk::ApplicationWindow::new(app);
    make_overlay(&window);
    for edge in [Edge::Left, Edge::Right, Edge::Top, Edge::Bottom] {
        window.set_anchor(edge, true); // stretch over the whole screen
    }
    window.set_exclusive_zone(-1); // ignore panels: our pixels are the screen's pixels
    window.set_keyboard_mode(KeyboardMode::None); // never take the keyboard
    put_on_screen(&window, output);
    // The fade is plain CSS: GTK animates `opacity` whenever the "hidden" class comes or goes.
    // (`{{` in format! is a literal `{`; `{FADE_MS}` drops the constant in.)
    screen_ink::add_css(&format!(
        "window {{ background: transparent; }}
         drawingarea {{ opacity: 1; transition: opacity {FADE_MS}ms ease-out; }}
         drawingarea.hidden {{ opacity: 0; }}"
    ));

    let canvas = gtk::DrawingArea::new();
    canvas.add_css_class("hidden"); // start invisible; removed below to fade in
    // GTK calls this whenever the canvas needs painting. `move` hands `shapes` over to the closure,
    // which keeps them for as long as the window lives.
    canvas.set_draw_func(move |canvas, pen, width, height| {
        let screen = Screen { width: width as f64, height: height as f64 };
        let (center_x, center_y) = draw(pen, screen, &shapes);
        // Clicks pass through everything except the × button. Its spot is only known once the
        // labels are measured, so the clickable square is set here, from the same numbers.
        let Some(surface) = canvas.native().and_then(|native| native.surface()) else { return };
        let side = (2.0 * CLOSE_RADIUS) as i32;
        let (left, top) = ((center_x - CLOSE_RADIUS) as i32, (center_y - CLOSE_RADIUS) as i32);
        let square = cairo::RectangleInt::new(left, top, side, side);
        surface.set_input_region(Some(&cairo::Region::create_rectangle(&square)));
    });
    // A closure that closes. The `{ let … = x.clone(); move || … }` block gives it its own handles:
    // cloning a GTK object is cheap (it's a counted reference to the same widget, not a copy).
    let close = {
        let (app, canvas) = (app.clone(), canvas.clone());
        move || {
            canvas.add_css_class("hidden"); // fade out, then quit
            let app = app.clone();
            glib::timeout_add_local_once(Duration::from_millis(FADE_MS), move || app.quit());
        }
    };
    let click = gtk::GestureClick::new();
    let close_on_click = close.clone();
    click.connect_pressed(move |_, _, _, _| close_on_click()); // only the × button gets clicks
    canvas.add_controller(click);
    window.set_child(Some(&canvas));
    window.present();

    // Wait one frame (16ms) before showing: if the class went at once, there'd be nothing to fade from.
    let fading_in = canvas.clone();
    glib::timeout_add_local_once(Duration::from_millis(16), move || fading_in.remove_css_class("hidden"));
    glib::timeout_add_seconds_local_once(secs, close);
}

/// Draw every shape and the × button next to them. Returns the button's center.
fn draw(pen: &cairo::Context, screen: Screen, shapes: &[Shape]) -> (f64, f64) {
    // The rectangle around everything drawn so far, labels included: the × goes next to it.
    let mut drawn: Option<Rect> = None;
    let mut grow = |part: Rect| drawn = Some(drawn.map_or(part, |so_far| so_far.around(part)));

    pen.set_line_cap(cairo::LineCap::Round); // soft line ends…
    pen.set_line_join(cairo::LineJoin::Round); // …and soft corners: less "computer drawing"
    pen.select_font_face(FONT, cairo::FontSlant::Normal, cairo::FontWeight::Bold);
    pen.set_font_size(FONT_SIZE);
    for shape in shapes {
        pen.new_path();
        // Draw the shape, and note where it is (`target`) so its label can sit next to it.
        let (target, label) = match shape {
            Shape::Circle { center_x, center_y, radius, label } => {
                pen.arc(*center_x, *center_y, *radius, 0.0, 2.0 * PI);
                outline(pen, true);
                let around = Rect::corners(center_x - radius, center_y - radius, center_x + radius, center_y + radius);
                (around, label)
            }
            Shape::Box { left, top, right, bottom, label } => {
                // The corners may come in any order. 4px more on each side gives what's boxed some air.
                let around = Rect::corners(*left, *top, *right, *bottom).grown(4.0);
                rounded(pen, around, 10.0);
                outline(pen, true);
                (around, label)
            }
            Shape::Arrow { from_x, from_y, to_x, to_y, label } => {
                draw_arrow(pen, (*from_x, *from_y), (*to_x, *to_y));
                grow(Rect::corners(*from_x, *from_y, *to_x, *to_y));
                // The label goes on the tail, as a point: the arrow then reads "this label → that thing".
                (Rect::point(*from_x, *from_y), label)
            }
            Shape::Text { center_x, center_y, label } => (Rect::point(*center_x, *center_y), label),
        };
        grow(target);
        if !label.is_empty() {
            if let Some(pill) = draw_label(pen, target, label, screen) {
                grow(pill);
            }
        }
    }
    // No shapes means nothing to sit next to: then the × goes in the top-right corner.
    let drawn = drawn.unwrap_or(Rect::point(screen.width, 0.0));
    let center = close_center(drawn, screen);
    draw_close_button(pen, center);
    center
}

/// An arrow from `tail` to `tip`: a line, then a solid triangle for the head.
fn draw_arrow(pen: &cairo::Context, (tail_x, tail_y): (f64, f64), (tip_x, tip_y): (f64, f64)) {
    // `angle` is the arrow's direction. (cos, sin) of it is one step along the arrow,
    // and (sin, -cos) is one step sideways: that's all the math the head needs.
    let angle = (tip_y - tail_y).atan2(tip_x - tail_x);
    let (along_x, along_y) = (angle.cos(), angle.sin());
    let (side_x, side_y) = (angle.sin(), -angle.cos());
    let (head_length, head_half_width) = (22.0, 12.0);
    // Middle of the head's back edge. The line stops here, so its round end doesn't poke out of the tip.
    let (back_x, back_y) = (tip_x - head_length * along_x, tip_y - head_length * along_y);
    pen.move_to(tail_x, tail_y);
    pen.line_to(back_x, back_y);
    outline(pen, false);

    pen.move_to(tip_x, tip_y);
    pen.line_to(back_x + head_half_width * side_x, back_y + head_half_width * side_y);
    pen.line_to(back_x - head_half_width * side_x, back_y - head_half_width * side_y);
    pen.close_path();
    set_color(pen, BLACK, 0.35);
    pen.set_line_width(5.0);
    let _ = pen.stroke_preserve(); // the dark edge…
    set_color(pen, ACCENT, 1.0);
    let _ = pen.fill(); // …then the color inside it
}

/// Paint the current path twice: a soft dark edge, then the color on top, so it reads on any
/// background. With `tint_inside`, a faint wash of color fills it first.
///
/// (`let _ =` throws away cairo's "did it work?" answer: a failed paint just isn't drawn.)
fn outline(pen: &cairo::Context, tint_inside: bool) {
    if tint_inside {
        set_color(pen, ACCENT, 0.10);
        let _ = pen.fill_preserve();
    }
    set_color(pen, BLACK, 0.22);
    pen.set_line_width(8.0);
    let _ = pen.stroke_preserve();
    set_color(pen, ACCENT, 1.0);
    pen.set_line_width(4.0);
    let _ = pen.stroke();
}

/// A rectangle with rounded corners, added to the current path: four quarter circles, one per
/// corner, going clockwise; cairo joins them with straight lines.
fn rounded(pen: &cairo::Context, rect: Rect, corner_radius: f64) {
    let radius = corner_radius.min(rect.width() / 2.0).min(rect.height() / 2.0); // no rounder than half a side
    let Rect { left, top, right, bottom } = rect; // unpack the four edges into plain names
    let (twelve, three, six, nine) = (-PI / 2.0, 0.0, PI / 2.0, PI); // o'clock, as angles
    pen.new_sub_path(); // start fresh, without a line from wherever the pen was
    pen.arc(right - radius, top + radius, radius, twelve, three); // top-right corner
    pen.arc(right - radius, bottom - radius, radius, three, six); // bottom-right
    pen.arc(left + radius, bottom - radius, radius, six, nine); // bottom-left
    pen.arc(left + radius, top + radius, radius, nine, twelve + 2.0 * PI); // top-left
    pen.close_path();
}

/// A dark pill with a colored dot and white text, like the ask box. Returns where it went.
fn draw_label(pen: &cairo::Context, target: Rect, text: &str, screen: Screen) -> Option<Rect> {
    // `let … else`: take both measurements, or give up on this label if cairo can't measure.
    // font_extents = sizes for the whole font; text_extents = sizes for this exact text.
    let (Ok(font), Ok(words)) = (pen.font_extents(), pen.text_extents(text)) else { return None };
    let (padding_x, padding_y, dot, dot_gap) = (14.0, 8.0, 8.0, 10.0);
    let height = font.ascent() + font.descent() + 2.0 * padding_y; // from the font: every pill is the same height
    let width = padding_x + dot + dot_gap + words.x_advance() + padding_x;
    let (left, top) = label_pos(target, (width, height), screen);
    let pill = Rect::sized(left, top, width, height);

    rounded(pen, pill, height / 2.0); // corners of half the height: round ends, a pill
    set_color(pen, PILL, 0.92);
    let _ = pen.fill_preserve();
    set_color(pen, WHITE, 0.14); // a hairline edge, so the pill shows on dark screens too
    pen.set_line_width(1.0);
    let _ = pen.stroke();

    set_color(pen, ACCENT, 1.0);
    pen.arc(left + padding_x + dot / 2.0, top + height / 2.0, dot / 2.0, 0.0, 2.0 * PI);
    let _ = pen.fill();

    set_color(pen, LABEL_TEXT, 1.0);
    // Text is placed by its baseline (the line letters sit on), which is `ascent` below its top.
    pen.move_to(left + padding_x + dot + dot_gap, top + padding_y + font.ascent());
    let _ = pen.show_text(text);
    pen.new_path();
    Some(pill)
}

/// A round coral button with a white ×, edged like the shapes so it shows on any background.
fn draw_close_button(pen: &cairo::Context, (center_x, center_y): (f64, f64)) {
    pen.new_path();
    pen.arc(center_x, center_y, CLOSE_RADIUS, 0.0, 2.0 * PI);
    set_color(pen, BLACK, 0.22);
    pen.set_line_width(6.0);
    let _ = pen.stroke_preserve();
    set_color(pen, ACCENT, 1.0);
    let _ = pen.fill();

    let arm = 7.0; // how far each stroke of the × reaches from the center
    pen.move_to(center_x - arm, center_y - arm);
    pen.line_to(center_x + arm, center_y + arm);
    pen.move_to(center_x + arm, center_y - arm);
    pen.line_to(center_x - arm, center_y + arm);
    set_color(pen, WHITE, 1.0);
    pen.set_line_width(3.0);
    let _ = pen.stroke();
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: Screen = Screen { width: 2560.0, height: 1440.0 };
    const LABEL: (f64, f64) = (150.0, 40.0); // width, height

    #[test]
    fn close_button_sits_next_to_the_drawing() {
        // right of the top-right corner, its top lined up with the drawing's top
        assert_eq!(close_center(Rect::corners(100.0, 500.0, 400.0, 700.0), SCREEN),
                   (400.0 + GAP + CLOSE_RADIUS, 500.0 + CLOSE_RADIUS));
        // no room on the right: left of the top-left corner
        assert_eq!(close_center(Rect::corners(2000.0, 500.0, 2550.0, 700.0), SCREEN),
                   (2000.0 - GAP - CLOSE_RADIUS, 500.0 + CLOSE_RADIUS));
        // never under the Waybar or off the bottom
        assert_eq!(close_center(Rect::corners(100.0, 0.0, 400.0, 10.0), SCREEN).1, TOP + CLOSE_RADIUS);
        assert_eq!(close_center(Rect::corners(100.0, 1430.0, 400.0, 1440.0), SCREEN).1, 1440.0 - EDGE - CLOSE_RADIUS);
    }

    #[test]
    fn labels_stay_on_screen() {
        // room above: sits above the shape, lined up with its left edge
        assert_eq!(label_pos(Rect::corners(100.0, 500.0, 200.0, 600.0), LABEL, SCREEN), (100.0, 448.0));
        // no room above: goes below
        assert_eq!(label_pos(Rect::corners(100.0, 20.0, 200.0, 80.0), LABEL, SCREEN), (100.0, 92.0));
        // near the right edge: pulled left so it fits
        assert_eq!(label_pos(Rect::corners(2500.0, 500.0, 2550.0, 550.0), LABEL, SCREEN), (2394.0, 448.0));
        // near the bottom-left corner: pushed up and right
        assert_eq!(label_pos(Rect::corners(-50.0, 10.0, 0.0, 1430.0), LABEL, SCREEN), (16.0, 1384.0));
        // never under the Waybar
        assert_eq!(label_pos(Rect::corners(100.0, 90.0, 200.0, 100.0), LABEL, SCREEN), (100.0, 112.0));
        // a point (arrow tail, text): centered on it, like a callout
        assert_eq!(label_pos(Rect::point(500.0, 500.0), LABEL, SCREEN), (425.0, 480.0));
    }
}
