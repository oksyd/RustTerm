use super::super::linux_locks::{INDICATOR_NAMES, from_indicators};
use rustrdp::KeyboardLocks;
use std::{
    fs::File,
    os::{fd::OwnedFd, unix::fs::FileExt},
};
use wayland_client::{WEnum, protocol::wl_keyboard::KeymapFormat};
use xkbcommon::xkb;

#[derive(Default)]
pub(crate) struct KeyboardIndicators {
    pub(crate) focused: bool,
    layout: Option<(xkb::State, [xkb::LedIndex; 4])>,
    snapshot: Option<KeyboardLocks>,
}

impl KeyboardIndicators {
    pub(crate) fn keymap(&mut self, format: WEnum<KeymapFormat>, fd: OwnedFd, size: u32) {
        self.snapshot = None;
        self.layout = read_keymap(format, fd, size).map(|map| {
            let indices = INDICATOR_NAMES.map(|name| map.led_get_index(name));
            (xkb::State::new(&map), indices)
        });
    }

    pub(crate) fn focus(&mut self, focused: bool) {
        self.focused = focused;
        // After every enter, Wayland sends fresh modifiers for that seat.
        self.snapshot = None;
    }

    pub(crate) fn modifiers(&mut self, depressed: u32, latched: u32, locked: u32, group: u32) {
        if self.focused
            && let Some((state, indices)) = &mut self.layout
        {
            state.update_mask(depressed, latched, locked, 0, 0, group);
            self.snapshot =
                Some(from_indicators(indices.map(|i| {
                    i != xkb::LED_INVALID && state.led_index_is_active(i)
                })));
        }
    }

    pub(crate) fn key_repeats(&self, evdev: u32) -> bool {
        self.layout.as_ref().is_some_and(|(state, _)| {
            evdev
                .checked_add(8)
                .is_some_and(|code| state.get_keymap().key_repeats(code.into()))
        })
    }

    pub(crate) fn snapshot(&self) -> Option<KeyboardLocks> {
        self.snapshot
    }
}

fn read_keymap(format: WEnum<KeymapFormat>, fd: OwnedFd, size: u32) -> Option<xkb::Keymap> {
    if format != WEnum::Value(KeymapFormat::XkbV1) || !(1..=4 * 1024 * 1024).contains(&size) {
        return None;
    }
    let file = File::from(fd);
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() || metadata.len() < u64::from(size) {
        return None;
    }
    let mut bytes = vec![0; size as usize];
    file.read_exact_at(&mut bytes, 0).ok()?;
    if bytes.pop() != Some(0) || bytes.contains(&0) {
        return None;
    }
    let context =
        xkb::Context::new(xkb::CONTEXT_NO_DEFAULT_INCLUDES | xkb::CONTEXT_NO_ENVIRONMENT_NAMES);
    xkb::Keymap::new_from_string(
        &context,
        String::from_utf8(bytes).ok()?,
        xkb::KEYMAP_FORMAT_TEXT_V1,
        xkb::KEYMAP_COMPILE_NO_FLAGS,
    )
}
