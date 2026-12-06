use super::{INDICATOR_NAMES, from_indicators};
use crate::app::x11_connection::{self, CancellableStream};
use anyhow::{Context as _, Result, ensure};
use rustrdp::KeyboardLocks;
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::sync::watch;
use x11rb::{
    connection::Connection,
    protocol::{
        Event,
        xkb::{ConnectionExt as _, EventType, ID, NameDetail, SelectEventsAux},
        xproto::ConnectionExt as _,
    },
    rust_connection::RustConnection,
};

pub(super) struct Observer {
    stopped: Arc<AtomicBool>,
    locks: watch::Receiver<Option<KeyboardLocks>>,
}

impl Observer {
    #[cfg(test)]
    pub(super) fn for_test(state: KeyboardLocks) -> (Self, watch::Sender<Option<KeyboardLocks>>) {
        let (tx, locks) = watch::channel(Some(state));
        (
            Self {
                stopped: Arc::new(AtomicBool::new(false)),
                locks,
            },
            tx,
        )
    }

    pub(super) fn is_running(&self) -> bool {
        self.locks.has_changed().is_ok()
    }

    pub(super) fn new() -> Option<Self> {
        let stopped = Arc::new(AtomicBool::new(false));
        let worker_stop = stopped.clone();
        let (updates, locks) = watch::channel(None);
        std::thread::Builder::new()
            .name("rustterm-x11-keyboard".into())
            .spawn(move || {
                let _ = observe(&worker_stop, &updates);
                updates.send_replace(None);
            })
            .ok()?;
        Some(Self { stopped, locks })
    }

    pub(super) fn subscribe(&self) -> watch::Receiver<Option<KeyboardLocks>> {
        self.locks.clone()
    }

    pub(super) fn snapshot(&self) -> Option<KeyboardLocks> {
        *self.locks.borrow()
    }
}

impl Drop for Observer {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);
    }
}

fn observe(
    stopped: &Arc<AtomicBool>,
    updates: &watch::Sender<Option<KeyboardLocks>>,
) -> Result<()> {
    let connection = x11_connection::connect(stopped)?;
    ensure!(
        connection.xkb_use_extension(1, 0)?.reply()?.supported,
        "XKB unavailable"
    );
    let device = u16::from(ID::USE_CORE_KBD);
    connection
        .xkb_select_events(
            device,
            Default::default(),
            EventType::NEW_KEYBOARD_NOTIFY
                | EventType::NAMES_NOTIFY
                | EventType::INDICATOR_MAP_NOTIFY
                | EventType::INDICATOR_STATE_NOTIFY,
            Default::default(),
            Default::default(),
            &SelectEventsAux::default(),
        )?
        .check()?;
    let mut atoms = [0; 4];
    for (atom, name) in atoms.iter_mut().zip(INDICATOR_NAMES) {
        *atom = connection
            .intern_atom(false, name.as_bytes())?
            .reply()?
            .atom;
    }
    let mut masks = indicator_masks(&connection, device, atoms)?;
    let mut refresh = true;
    loop {
        x11_connection::check_stopped(stopped)?;
        let mut remapped = false;
        // Read the current state after the queued notifications, so events from
        // before the initial sample or a keymap change cannot regress it.
        while let Some(event) = connection.poll_for_event()? {
            match event {
                Event::XkbNewKeyboardNotify(_)
                | Event::XkbNamesNotify(_)
                | Event::XkbIndicatorMapNotify(_) => remapped = true,
                Event::XkbIndicatorStateNotify(_) => refresh = true,
                _ => {}
            }
            x11_connection::check_stopped(stopped)?;
        }
        if remapped {
            masks = indicator_masks(&connection, device, atoms)?;
        }
        if remapped || refresh {
            let bits = connection.xkb_get_indicator_state(device)?.reply()?.state;
            updates.send_replace(Some(from_indicators(masks.map(|mask| mask & bits != 0))));
            refresh = false;
            // Reading the reply can already have queued more notifications.
            continue;
        }
        connection.stream().wait_readable(Duration::from_secs(60))?;
    }
}

fn indicator_masks(
    conn: &RustConnection<CancellableStream>,
    device: u16,
    atoms: [u32; 4],
) -> Result<[u32; 4]> {
    let names = conn
        .xkb_get_names(device, NameDetail::INDICATOR_NAMES)?
        .reply()?;
    let indicators = names
        .value_list
        .indicator_names
        .context("XKB omitted indicator names")?;
    Ok(named_masks(names.indicators, &indicators, atoms))
}

fn named_masks(named: u32, indicators: &[u32], atoms: [u32; 4]) -> [u32; 4] {
    let mut masks = [0; 4];
    let mut bits = named;
    for atom in indicators {
        let bit = bits.isolate_lowest_one();
        if let Some(i) = atoms.iter().position(|name| name == atom) {
            masks[i] |= bit;
        }
        bits ^= bit;
    }
    masks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_xkb_led_positions_are_resolved_by_name() {
        let masks = named_masks(0x8010_0022, &[80, 45, 12, 73], [45, 73, 12, 99]);
        assert_eq!(masks, [0x20, 0x8000_0000, 0x10_0000, 0]);
        assert_eq!(
            from_indicators(masks.map(|m| m & 0x8000_0002 != 0)),
            KeyboardLocks {
                num_lock: true,
                ..Default::default()
            }
        );
    }
}
