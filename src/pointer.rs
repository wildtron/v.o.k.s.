//! A second, make-believe mouse, to click where voks wants to.
//!
//! Wayland doesn't let programs move your mouse, but the desktop (niri) offers a "virtual pointer"
//! for this. Each click opens its own short connection to it: ask what's there (the "registry"),
//! find the right screen, move, press, done.

use crate::hands::Button;
use std::collections::HashMap;
use std::time::Duration;
use wayland_client::protocol::{wl_output, wl_pointer, wl_registry};
use wayland_client::{delegate_noop, Connection, Dispatch, EventQueue, QueueHandle};
use wayland_protocols_wlr::virtual_pointer::v1::client::{
    zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1, zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1,
};

/// What the desktop told us about itself.
#[derive(Default)]
struct Desktop {
    manager: Option<ZwlrVirtualPointerManagerV1>,
    screens: Vec<wl_output::WlOutput>,
    names: HashMap<usize, String>,       // by position in `screens`
    sizes: HashMap<usize, (u32, u32)>, // in pixels
}

/// One line per thing the desktop offers: take the pointer maker and the screens.
impl Dispatch<wl_registry::WlRegistry, ()> for Desktop {
    fn event(desktop: &mut Self, registry: &wl_registry::WlRegistry, event: wl_registry::Event, _: &(), _: &Connection, queue: &QueueHandle<Self>) {
        let wl_registry::Event::Global { name, interface, version } = event else { return };
        match interface.as_str() {
            "zwlr_virtual_pointer_manager_v1" => desktop.manager = Some(registry.bind(name, version.min(2), queue, ())),
            "wl_output" => desktop.screens.push(registry.bind(name, version.min(4), queue, desktop.screens.len())),
            _ => {}
        }
    }
}

/// Each screen tells its name and size.
impl Dispatch<wl_output::WlOutput, usize> for Desktop {
    fn event(desktop: &mut Self, _: &wl_output::WlOutput, event: wl_output::Event, at: &usize, _: &Connection, _: &QueueHandle<Self>) {
        match event {
            wl_output::Event::Name { name } => drop(desktop.names.insert(*at, name)),
            wl_output::Event::Mode { width, height, .. } => drop(desktop.sizes.insert(*at, (width as u32, height as u32))),
            _ => {}
        }
    }
}

delegate_noop!(Desktop: ignore ZwlrVirtualPointerManagerV1);
delegate_noop!(Desktop: ignore ZwlrVirtualPointerV1);

/// Move to a spot on `screen` and let `act` do something there.
fn at(screen: &str, (x, y): (f64, f64), act: impl Fn(&ZwlrVirtualPointerV1, &dyn Fn())) -> Result<(), String> {
    let problem = |problem: &dyn std::fmt::Display| format!("can't use the mouse: {problem}");
    let connection = Connection::connect_to_env().map_err(|error| problem(&error))?;
    let mut queue: EventQueue<Desktop> = connection.new_event_queue();
    let mut desktop = Desktop::default();
    connection.display().get_registry(&queue.handle(), ());
    // Twice: first come the things on offer, then what the screens say about themselves.
    for _ in 0..2 {
        queue.roundtrip(&mut desktop).map_err(|error| problem(&error))?;
    }
    let manager = desktop.manager.as_ref().ok_or_else(|| problem(&"this desktop doesn't allow it"))?;
    let index = desktop.names.iter().find(|(_, name)| *name == screen).map(|(at, _)| *at).ok_or_else(|| problem(&"no such screen"))?;
    let (width, height) = *desktop.sizes.get(&index).ok_or_else(|| problem(&"the screen has no size"))?;
    let pointer = manager.create_virtual_pointer_with_output(None, Some(&desktop.screens[index]), &queue.handle(), ());
    // "frame" = that's one complete movement or press; the pause lets the app under it react.
    let done = || {
        pointer.frame();
        let _ = connection.flush();
        std::thread::sleep(Duration::from_millis(40));
    };
    pointer.motion_absolute(0, x.max(0.0) as u32, y.max(0.0) as u32, width, height);
    done();
    act(&pointer, &done);
    pointer.destroy();
    queue.roundtrip(&mut desktop).map(drop).map_err(|error| problem(&error))
}

/// Click there, once or twice.
pub fn click(screen: &str, spot: (f64, f64), button: Button, times: u32) -> Result<(), String> {
    let code = match button {
        Button::Left => 0x110, // the numbers Linux gives mouse buttons
        Button::Right => 0x111,
    };
    at(screen, spot, |pointer, done| {
        for _ in 0..times {
            for state in [wl_pointer::ButtonState::Pressed, wl_pointer::ButtonState::Released] {
                pointer.button(0, code, state);
                done();
            }
        }
    })
}

/// Turn the wheel there, about half a page.
pub fn scroll(screen: &str, spot: (f64, f64), down: bool) -> Result<(), String> {
    let step = if down { 1 } else { -1 };
    at(screen, spot, |pointer, done| {
        for _ in 0..5 {
            pointer.axis_source(wl_pointer::AxisSource::Wheel);
            pointer.axis_discrete(0, wl_pointer::Axis::VerticalScroll, 15.0 * step as f64, step);
            done();
        }
    })
}
