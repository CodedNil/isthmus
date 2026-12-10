//! Pointer and touch events in the render buffer's coordinate space.
use super::Wayland;
use crate::client::App;
use isthmus::glam::{Vec2, vec2};
use std::time::Instant;
use wayland_client::{
    Proxy as _, WEnum, delegate_noop,
    protocol::{
        wl_pointer::{self, WlPointer},
        wl_seat::{self, WlSeat},
        wl_touch::{self, WlTouch},
    },
};
use wayland_protocols::wp::cursor_shape::v1::client::{
    wp_cursor_shape_device_v1::{Shape, WpCursorShapeDeviceV1},
    wp_cursor_shape_manager_v1::WpCursorShapeManagerV1,
};

#[derive(Default)]
pub(super) struct Input {
    pub(super) cursors: Option<WpCursorShapeManagerV1>,
    pub(super) cursor: Option<WpCursorShapeDeviceV1>,
    pub(super) pointer: Option<WlPointer>,
    pub(super) touch: Option<WlTouch>,
    pub(super) touch_id: Option<i32>,
    pub(super) pointer_focus: Option<(u32, Option<Shape>)>,
    pub(super) pointer_position: (f64, f64),
}

impl Wayland {
    pub(super) fn update_cursor(&mut self) {
        let (Some((serial, current)), Some(cursor)) = (&mut self.input.pointer_focus, &self.input.cursor) else {
            return;
        };
        let over_control = self.input.touch_id.is_none()
            && self.runtime.as_ref().is_some_and(|runtime| runtime.app.hovering_control());
        let shape = if over_control { Shape::Pointer } else { Shape::Default };
        if *current != Some(shape) {
            cursor.set_shape(*serial, shape);
            *current = Some(shape);
        }
    }

    fn move_pointer(&mut self, x: f64, y: f64, hover: bool) {
        if hover {
            self.input.pointer_position = (x, y);
        }
        let size = Vec2::from_array(self.pixel_size().map(|pixels| pixels as f32));
        let logical = Vec2::from_array(self.logical.map(|points| points as f32));
        self.with_input(|app| {
            app.resize(size);
            app.pointer_moved(vec2(x as f32, y as f32) * (size / logical));
            if !hover {
                app.pointer_left();
            }
        });
        self.update_cursor();
    }

    pub(super) fn update_pointer_mapping(&mut self) {
        if self.input.pointer_focus.is_some() && self.input.touch_id.is_none() {
            let (x, y) = self.input.pointer_position;
            self.move_pointer(x, y, true);
        }
    }

    fn press_pointer(&mut self, pressed: bool) {
        let touch = self.input.touch_id.is_some();
        self.with_input(
            |app| if pressed { app.press(Instant::now(), touch) } else { app.release(Instant::now(), true) },
        );
        if let Some(runtime) = &mut self.runtime {
            runtime.send_commands();
        }
        self.update_cursor();
    }

    fn pointer_unfocused(&mut self) {
        self.input.pointer_focus = None;
        if self.input.touch_id.is_none() {
            self.release_input();
        }
    }

    pub(super) fn release_input(&mut self) {
        self.input.touch_id = None;
        self.with_input(|app| {
            app.pointer_left();
            app.release(Instant::now(), false);
        });
        self.update_cursor();
    }

    fn with_input(&mut self, action: impl FnOnce(&mut App)) {
        if let Some(runtime) = &mut self.runtime {
            action(&mut runtime.app);
            runtime.redraw();
        }
    }
}

dispatch!(WlSeat, |state, proxy, event, queue| {
    if let wl_seat::Event::Capabilities { capabilities: WEnum::Value(capabilities) } = event {
        if capabilities.contains(wl_seat::Capability::Pointer) {
            if state.input.pointer.is_none() {
                let pointer = proxy.get_pointer(queue, ());
                state.input.cursor =
                    state.input.cursors.as_ref().map(|manager| manager.get_pointer(&pointer, queue, ()));
                state.input.pointer = Some(pointer);
            }
        } else if let Some(pointer) = state.input.pointer.take() {
            if let Some(cursor) = state.input.cursor.take() {
                cursor.destroy();
            }
            if pointer.version() >= 3 {
                pointer.release();
            }
            state.pointer_unfocused();
        }
        if capabilities.contains(wl_seat::Capability::Touch) {
            state.input.touch.get_or_insert_with(|| proxy.get_touch(queue, ()));
        } else if let Some(touch) = state.input.touch.take() {
            if touch.version() >= 3 {
                touch.release();
            }
            if state.input.touch_id.is_some() {
                state.release_input();
            }
        }
    }
});

dispatch!(WlPointer, |state, _proxy, event, _queue| {
    match event {
        wl_pointer::Event::Enter { serial, surface, surface_x, surface_y } if surface == state.window.wl => {
            state.input.pointer_focus = Some((serial, None));
            if state.input.touch_id.is_none() {
                state.move_pointer(surface_x, surface_y, true);
            } else {
                state.update_cursor();
            }
        }
        wl_pointer::Event::Leave { .. } => state.pointer_unfocused(),
        event if state.input.pointer_focus.is_some() && state.input.touch_id.is_none() => match event {
            wl_pointer::Event::Motion { surface_x, surface_y, .. } => state.move_pointer(surface_x, surface_y, true),
            wl_pointer::Event::Button { button: 0x110, state: WEnum::Value(button), .. } => {
                state.press_pointer(button == wl_pointer::ButtonState::Pressed);
            }
            _ => {}
        },
        _ => {}
    }
});

dispatch!(WlTouch, |state, _proxy, event, _queue| {
    match event {
        wl_touch::Event::Down { id, surface, x, y, .. }
            if state.input.touch_id.is_none()
                && surface == state.window.wl
                && state.runtime.as_ref().is_some_and(|runtime| !runtime.app.is_pressing()) =>
        {
            state.input.touch_id = Some(id);
            state.move_pointer(x, y, false);
            state.press_pointer(true);
        }
        wl_touch::Event::Motion { id, x, y, .. } if state.input.touch_id == Some(id) => state.move_pointer(x, y, false),
        wl_touch::Event::Up { id, .. } if state.input.touch_id == Some(id) => {
            state.input.touch_id = None;
            state.press_pointer(false);
        }
        wl_touch::Event::Cancel if state.input.touch_id.is_some() => state.release_input(),
        _ => {}
    }
});

delegate_noop!(Wayland: ignore WpCursorShapeDeviceV1);
