//! The size of the Wayland desktop in logical units. The portals report only
//! the monitor that was shared, while a screenshot shows all of them.

use std::collections::HashMap;

use wayland_client::{
    Connection, Dispatch, QueueHandle, delegate_noop,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{wl_output::WlOutput, wl_registry::WlRegistry},
};
use wayland_protocols::xdg::xdg_output::zv1::client::{
    zxdg_output_manager_v1::ZxdgOutputManagerV1,
    zxdg_output_v1::{Event, ZxdgOutputV1},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

#[derive(Default)]
struct Outputs(HashMap<u32, Rect>);

/// The rectangle around every monitor, or `None` when the compositor does not
/// say. Without a socket this is the desktop the person is logged in to.
pub(crate) fn desktop_bounds(socket: Option<&std::path::Path>) -> Option<Rect> {
    let connection = match socket {
        Some(path) => {
            let stream = std::os::unix::net::UnixStream::connect(path).ok()?;
            Connection::from_socket(stream).ok()?
        }
        None => Connection::connect_to_env().ok()?,
    };
    let (globals, mut events) = registry_queue_init::<Outputs>(&connection).ok()?;
    let queue = events.handle();
    let manager: ZxdgOutputManagerV1 = globals.bind(&queue, 1..=3, ()).ok()?;
    for global in globals.contents().clone_list() {
        if global.interface == "wl_output" {
            let output: WlOutput = globals.registry().bind(global.name, 1, &queue, ());
            manager.get_xdg_output(&output, &queue, global.name);
        }
    }
    let mut outputs = Outputs::default();
    events.roundtrip(&mut outputs).ok()?;
    union(outputs.0.into_values())
}

fn union(outputs: impl Iterator<Item = Rect>) -> Option<Rect> {
    outputs
        .filter(|output| output.width > 0 && output.height > 0)
        .reduce(|all, output| {
            let (x, y) = (all.x.min(output.x), all.y.min(output.y));
            Rect {
                x,
                y,
                width: (all.x + all.width).max(output.x + output.width) - x,
                height: (all.y + all.height).max(output.y + output.height) - y,
            }
        })
}

impl Dispatch<WlRegistry, GlobalListContents> for Outputs {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: <WlRegistry as wayland_client::Proxy>::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZxdgOutputV1, u32> for Outputs {
    fn event(
        outputs: &mut Self,
        _: &ZxdgOutputV1,
        event: Event,
        name: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let output = outputs.0.entry(*name).or_default();
        match event {
            Event::LogicalPosition { x, y } => (output.x, output.y) = (x, y),
            Event::LogicalSize { width, height } => {
                (output.width, output.height) = (width, height);
            }
            _ => {}
        }
    }
}

delegate_noop!(Outputs: ignore WlOutput);
delegate_noop!(Outputs: ignore ZxdgOutputManagerV1);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_desktop_surrounds_every_monitor() {
        let rect = |x, y, width, height| Rect {
            x,
            y,
            width,
            height,
        };
        assert_eq!(
            union([rect(0, 0, 854, 534), rect(-1280, 100, 1280, 800)].into_iter()),
            Some(rect(-1280, 0, 2134, 900))
        );
        assert_eq!(union([rect(0, 0, 0, 0)].into_iter()), None);
    }
}
