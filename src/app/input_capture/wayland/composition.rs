//! GPUI 0.2 enables text-input-v3 for the whole window, even when the
//! focused element is a remote desktop. Mutter shares text-input focus
//! between resources of the same client on a seat. Other compositors can
//! keep per-resource state, where a second enable would be inappropriate.
use super::{KeyboardMode, QueueHandle, Seat, State, ZwpTextInputManagerV3};
use wayland_client::{Connection, Dispatch};
use wayland_protocols::wp::text_input::zv3::client::zwp_text_input_v3::{
    ContentHint, ContentPurpose, Event, ZwpTextInputV3,
};

pub(super) fn supported(desktop: &str) -> bool {
    desktop
        .split(':')
        .any(|name| name.eq_ignore_ascii_case("GNOME"))
}

enum Focus {
    Outside,
    Here,
    Paused,
}

pub(super) struct Composition {
    input: ZwpTextInputV3,
    focus: Focus,
}

impl Seat {
    pub(super) fn update_composition(
        &mut self,
        id: u32,
        mode: KeyboardMode,
        manager: Option<&(u32, ZwpTextInputManagerV3)>,
        handle: &QueueHandle<State>,
    ) {
        let Some((_, manager)) = manager.filter(|_| {
            self.has_keyboard && matches!(mode, KeyboardMode::Remote | KeyboardMode::Password)
        }) else {
            self.composition = None;
            return;
        };
        let composition = self.composition.get_or_insert_with(|| Composition {
            input: manager.get_text_input(&self.proxy, handle, id),
            focus: Focus::Outside,
        });
        if matches!(composition.focus, Focus::Here) {
            composition.input.disable();
            composition.input.commit();
            composition.focus = Focus::Paused;
        }
    }
}

impl Composition {
    pub(super) fn paused(&self) -> bool {
        matches!(self.focus, Focus::Paused)
    }
}

impl Drop for Composition {
    fn drop(&mut self) {
        // A leave invalidates text input. On a different surface GPUI's own
        // enter handler is responsible for enabling it again.
        if matches!(self.focus, Focus::Paused) {
            self.input.enable();
            self.input
                .set_content_type(ContentHint::None, ContentPurpose::Normal);
            self.input.commit();
        }
        self.input.destroy();
    }
}

wayland_client::delegate_noop!(State: ignore ZwpTextInputManagerV3);

impl Dispatch<ZwpTextInputV3, u32> for State {
    fn event(
        state: &mut Self,
        proxy: &ZwpTextInputV3,
        event: Event,
        id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(composition) = state.seats.get_mut(id).and_then(|s| s.composition.as_mut()) else {
            return;
        };
        if *proxy != composition.input {
            return;
        }
        match event {
            Event::Enter { surface } if surface == state.surface => composition.focus = Focus::Here,
            Event::Enter { .. } | Event::Leave { .. } => composition.focus = Focus::Outside,
            _ => {}
        }
    }
}
