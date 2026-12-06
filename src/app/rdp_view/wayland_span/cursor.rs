use super::{Span, State};
use crate::app::rdp_view::cursor::{CursorSamples, NativeImage};
use rustrdp::graphics::{Pointer, PointerState};
use wayland_client::{
    QueueHandle, delegate_noop,
    protocol::{wl_buffer, wl_pointer, wl_registry, wl_surface},
};
use wayland_protocols::wp::cursor_shape::v1::client::{
    wp_cursor_shape_device_v1 as device, wp_cursor_shape_manager_v1 as manager,
};

#[derive(Default)]
pub(super) struct Cursor {
    image: Option<Pointer>,
    samples: Option<CursorSamples>,
    manager: Option<manager::WpCursorShapeManagerV1>,
    surface: Option<wl_surface::WlSurface>,
    buffer: Option<wl_buffer::WlBuffer>,
}

impl Cursor {
    pub(super) fn bind_shape_manager(
        &mut self,
        registry: &wl_registry::WlRegistry,
        name: u32,
        qh: &QueueHandle<State>,
    ) {
        self.manager = Some(registry.bind(name, 1, qh, ()));
    }
}

impl Span {
    pub(in crate::app::rdp_view) fn set_cursor(&mut self, pointer: Option<&PointerState>) -> bool {
        let image = pointer.map_or(&Pointer::Default, |pointer| &pointer.image);
        if self.state.cursor.image.as_ref() == Some(image) {
            return false;
        }
        self.state.cursor.image = Some(image.clone());
        self.state.cursor.samples = None;
        self.update_cursor_samples();
        self.state.apply_pointer(&self.queue.handle())
    }

    // Motion and paints are batched by the span event queue. Only a legacy
    // AND/XOR cursor depends on pixels underneath the pointer.
    pub(super) fn refresh_cursor_background(&mut self) {
        if self.update_cursor_samples() {
            self.state.apply_pointer(&self.queue.handle());
        }
    }

    fn update_cursor_samples(&mut self) -> bool {
        let (Some(Pointer::Custom(shape)), Some(frame), Some(position), Some(_)) = (
            &self.state.cursor.image,
            &self.latest,
            self.state.input.position,
            &self.state.input.surface,
        ) else {
            self.state.cursor.samples = None;
            return false;
        };
        if !shape.requires_background() {
            return false;
        }
        let samples = CursorSamples::new(frame, shape, position);
        let changed = self
            .state
            .cursor
            .samples
            .as_ref()
            .is_none_or(|old| !old.matches(&samples));
        self.state.cursor.samples = Some(samples);
        changed
    }
}

impl State {
    pub(super) fn apply_pointer(&mut self, qh: &QueueHandle<Self>) -> bool {
        let (Some(pointer), Some(serial), Some(focus)) =
            (&self.input.pointer, self.input.serial, &self.input.surface)
        else {
            return false;
        };
        let Some(screen) = self.screens.iter().find(|screen| &screen.surface == focus) else {
            return false;
        };
        let image = match self.cursor.image.as_ref().unwrap_or(&Pointer::Default) {
            Pointer::Hidden => {
                pointer.set_cursor(serial, None, 0, 0);
                return true;
            }
            Pointer::Custom(shape) => {
                let [l, t, r, b] = screen.rect;
                NativeImage::for_output(
                    shape,
                    screen.logical,
                    [r - l, b - t],
                    self.cursor.samples.as_ref(),
                )
            }
            Pointer::Default => None,
        };
        let pointer = pointer.clone();
        if let Some(image) = image
            && self.install_cursor(&image, &pointer, serial, qh)
        {
            return true;
        }
        if let Some(manager) = &self.cursor.manager {
            let device = manager.get_pointer(&pointer, qh, ());
            device.set_shape(serial, device::Shape::Default);
            device.destroy();
            true
        } else {
            self.install_cursor(&NativeImage::fallback_arrow(), &pointer, serial, qh)
        }
    }

    fn install_cursor(
        &mut self,
        image: &NativeImage,
        pointer: &wl_pointer::WlPointer,
        serial: u32,
        qh: &QueueHandle<Self>,
    ) -> bool {
        let (Some(compositor), Some(shm)) = (&self.compositor, &self.shm) else {
            return false;
        };
        let surface = self
            .cursor
            .surface
            .get_or_insert_with(|| compositor.create_surface(qh, ()));
        let Ok(buffer) = image.install(shm, surface, qh, CursorBuffer) else {
            return false;
        };
        pointer.set_cursor(serial, Some(surface), image.hotspot.0, image.hotspot.1);
        if let Some(previous) = self.cursor.buffer.replace(buffer) {
            previous.destroy();
        }
        true
    }
}

struct CursorBuffer;
impl wayland_client::Dispatch<wl_buffer::WlBuffer, CursorBuffer> for State {
    fn event(
        _: &mut Self,
        _: &wl_buffer::WlBuffer,
        _: wl_buffer::Event,
        _: &CursorBuffer,
        _: &wayland_client::Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
delegate_noop!(State: ignore manager::WpCursorShapeManagerV1);
delegate_noop!(State: ignore device::WpCursorShapeDeviceV1);
