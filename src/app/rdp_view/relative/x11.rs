//! XI2 raw valuators continue past the screen edge. A separate connection
//! owns the grab, so closing it releases both the pointer and XFixes cursor.
use super::Motion;
use rustrdp::{MouseButton, RelativeMouse};
use x11rb::{
    connection::Connection,
    protocol::{
        Event,
        xfixes::ConnectionExt as _,
        xinput::{self, ConnectionExt as _, DeviceClassData, ValuatorMode},
        xproto::{AtomEnum, ConnectionExt as _, EventMask, GrabMode, GrabStatus},
    },
    rust_connection::RustConnection,
};

pub(super) struct Lock {
    connection: RustConnection,
    sources: Vec<u16>,
    motion: Motion,
}

impl Lock {
    pub(super) fn new() -> Option<Self> {
        let (connection, screen) = x11rb::connect(None).ok()?;
        let root = connection.setup().roots.get(screen)?.root;
        // GPUI cannot return a raw window handle on X11. Require our focused
        // client window, and never grab another process's pointer.
        let window = connection.get_input_focus().ok()?.reply().ok()?.focus;
        let pid = connection
            .intern_atom(true, b"_NET_WM_PID")
            .ok()?
            .reply()
            .ok()?
            .atom;
        let owner = connection
            .get_property(false, window, pid, AtomEnum::CARDINAL, 0, 1)
            .ok()?
            .reply()
            .ok()?;
        if owner.value32()?.next()? != std::process::id() {
            return None;
        }
        let version = connection
            .xinput_xi_query_version(2, 1)
            .ok()?
            .reply()
            .ok()?;
        if (version.major_version, version.minor_version) < (2, 1) {
            return None;
        }
        let devices = connection
            .xinput_xi_query_device(xinput::Device::ALL)
            .ok()?
            .reply()
            .ok()?;
        let sources: Vec<_> = devices.infos.iter().filter(|device| {
            device.enabled && (0..2).all(|number| device.classes.iter().any(|class|
                matches!(&class.data, DeviceClassData::Valuator(axis) if axis.number == number && axis.mode == ValuatorMode::RELATIVE)
            ))
        }).map(|device| device.deviceid).collect();
        if sources.is_empty() {
            return None;
        }
        connection
            .xinput_xi_select_events(
                root,
                &[xinput::EventMask {
                    deviceid: xinput::Device::ALL_MASTER.into(),
                    mask: vec![xinput::XIEventMask::RAW_MOTION],
                }],
            )
            .ok()?
            .check()
            .ok()?;
        let grab = connection
            .grab_pointer(
                false,
                window,
                EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE,
                GrabMode::ASYNC,
                GrabMode::ASYNC,
                window,
                x11rb::NONE,
                x11rb::CURRENT_TIME,
            )
            .ok()?
            .reply()
            .ok()?;
        if grab.status != GrabStatus::SUCCESS {
            return None;
        }
        connection.xfixes_query_version(4, 0).ok()?.reply().ok()?;
        connection.xfixes_hide_cursor(window).ok()?.check().ok()?;
        Some(Self {
            connection,
            sources,
            motion: Motion::default(),
        })
    }

    pub(super) fn poll(&mut self) -> Option<Vec<RelativeMouse>> {
        for _ in 0..256 {
            let Some(event) = self.connection.poll_for_event().ok()? else {
                break;
            };
            match event {
                Event::XinputRawMotion(raw) if self.sources.contains(&raw.sourceid) => {
                    let (dx, dy) = axes(&raw);
                    self.motion.push(dx, dy);
                }
                Event::ButtonPress(event) => self.button(event.detail, true),
                Event::ButtonRelease(event) => self.button(event.detail, false),
                Event::Error(_) => return None,
                _ => {}
            }
        }
        self.motion.take()
    }

    fn button(&mut self, detail: u8, pressed: bool) {
        let button = match detail {
            1 => MouseButton::Left,
            2 => MouseButton::Middle,
            3 => MouseButton::Right,
            4..=7 if pressed => {
                self.motion.events.push(RelativeMouse::Wheel {
                    horizontal: detail >= 6,
                    delta: if matches!(detail, 4 | 7) { 120 } else { -120 },
                });
                return;
            }
            8 => MouseButton::Back,
            9 => MouseButton::Forward,
            _ => return,
        };
        self.motion
            .events
            .push(RelativeMouse::Button { button, pressed });
    }
}

fn axes(raw: &xinput::RawMotionEvent) -> (f64, f64) {
    let mask = raw.valuator_mask.first().copied().unwrap_or_default();
    let mut values = raw.axisvalues_raw.iter();
    let mut axis = |bit: u32| {
        if mask & bit == 0 {
            return 0.;
        }
        values.next().map_or(0., |v| {
            f64::from(v.integral) + f64::from(v.frac) / 4294967296.
        })
    };
    (axis(1), axis(2))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_mouse_xi2_sparse_axes_do_not_reinterpret_scroll_valuators() {
        let raw = xinput::RawMotionEvent {
            valuator_mask: vec![0b110],
            axisvalues_raw: vec![
                xinput::Fp3232 {
                    integral: -2,
                    frac: 1 << 31,
                },
                xinput::Fp3232 {
                    integral: 18,
                    frac: 0,
                },
            ],
            ..Default::default()
        };
        assert_eq!(axes(&raw), (0., -1.5));
    }
}
