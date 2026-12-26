//! Direct touchscreen and tablet events on a single X11 client window.

use super::{Hardware, Input, NativeTouch, Tool, TouchPhase};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    rc::Rc,
};
use x11rb::{
    connection::Connection,
    protocol::{
        Event,
        xinput::{self, ConnectionExt as _, DeviceClassData, XIEventMask},
        xproto::ConnectionExt as _,
    },
    rust_connection::RustConnection,
};

fn fixed(v: xinput::Fp3232) -> f64 {
    f64::from(v.integral) + f64::from(v.frac) / 4294967296.
}

fn value(number: u16, mask: &[u32], data: &[xinput::Fp3232]) -> Option<f64> {
    let word = usize::from(number / 32);
    let bit = 1 << (number % 32);
    let m = *mask.get(word)?;
    if m & bit == 0 {
        return None;
    }
    let offset =
        mask[..word].iter().map(|v| v.count_ones()).sum::<u32>() + (m & (bit - 1)).count_ones();
    data.get(offset as usize).copied().map(fixed)
}
fn point(x: i32, y: i32) -> (i32, i32) {
    (x >> 16, y >> 16)
}

struct Pen {
    tool: Tool,
    pressure: (u16, f64, f64),
    tilt: [Option<u16>; 2],
}

impl Pen {
    fn event(&mut self, p: xinput::ButtonPressEvent, button: Option<bool>, input: &Input) {
        self.tool.enter(true);
        self.tool.position = point(p.event_x, p.event_y);
        let v = |number| value(number, &p.valuator_mask, &p.axisvalues);
        let (axis, min, max) = self.pressure;
        if let Some(n) = v(axis) {
            self.tool
                .pressure((((n - min) / (max - min)).clamp(0., 1.) * 65535.).round() as u32);
        }
        let tilt = self
            .tilt
            .map(|axis| axis.and_then(v).map(|n| n.round().clamp(-90., 90.) as i16));
        if let Some(x) = tilt[0] {
            self.tool.attributes.tilt_x = Some(x);
        }
        if let Some(y) = tilt[1] {
            self.tool.attributes.tilt_y = Some(y);
        }
        if let Some(pressed) = button {
            if p.detail == 1 {
                self.tool.down = pressed;
            }
            if matches!(p.detail, 2 | 3) {
                self.tool.attributes.barrel = pressed;
            }
        }
        self.tool.finish(u32::from(p.sourceid), input);
    }
}

#[derive(Default)]
struct Sources {
    touch: BTreeSet<u16>,
    pens: BTreeMap<u16, Pen>,
    capacity: u8,
}
impl Sources {
    fn query(connection: &RustConnection) -> Option<Self> {
        let version = connection
            .xinput_xi_query_version(2, 2)
            .ok()?
            .reply()
            .ok()?;
        if (version.major_version, version.minor_version) < (2, 2) {
            return None;
        }
        let atom = |name| {
            connection
                .intern_atom(true, name)
                .ok()?
                .reply()
                .ok()
                .map(|r| r.atom)
                .filter(|a| *a != 0)
        };
        let pressure = atom(b"Abs Pressure");
        let tilt = [atom(b"Abs Tilt X"), atom(b"Abs Tilt Y")];
        let mut sources = Self::default();
        let list = connection
            .xinput_xi_query_device(xinput::Device::ALL)
            .ok()?
            .reply()
            .ok()?;
        for device in list
            .infos
            .into_iter()
            .filter(|d| d.enabled && d.type_ == xinput::DeviceType::SLAVE_POINTER)
        {
            if let Some(touch) = device.classes.iter().find_map(|c| match &c.data {
                DeviceClassData::Touch(touch) => Some(touch),
                _ => None,
            }) {
                if touch.mode == xinput::TouchMode::DIRECT {
                    sources.touch.insert(device.deviceid);
                    sources.capacity = sources.capacity.saturating_add(if touch.num_touches == 0 {
                        10
                    } else {
                        touch.num_touches
                    });
                }
                continue;
            }
            let axis = |label| {
                device.classes.iter().find_map(|c| match &c.data {
                    DeviceClassData::Valuator(v)
                        if Some(v.label) == label && v.mode == xinput::ValuatorMode::ABSOLUTE =>
                    {
                        Some(v)
                    }
                    _ => None,
                })
            };
            let Some(tip) = axis(pressure) else {
                continue;
            };
            if fixed(tip.max) <= fixed(tip.min) {
                continue;
            }
            let mut tool = Tool::default();
            tool.attributes.eraser = String::from_utf8_lossy(&device.name)
                .to_ascii_lowercase()
                .contains("eraser");
            tool.attributes.inverted = tool.attributes.eraser;
            sources.pens.insert(
                device.deviceid,
                Pen {
                    tool,
                    pressure: (tip.number, fixed(tip.min), fixed(tip.max)),
                    tilt: tilt.map(|label| axis(label).map(|v| v.number)),
                },
            );
        }
        Some(sources)
    }
}

pub(super) fn hardware() -> Option<Hardware> {
    let (connection, _) = x11rb::connect(None).ok()?;
    let sources = Sources::query(&connection)?;
    Some(Hardware {
        touches: sources.capacity,
        pen: !sources.pens.is_empty(),
    })
}

pub(super) struct Listener {
    connection: RustConnection,
    input: Rc<Input>,
    sources: Sources,
    promoted: VecDeque<((i32, i32), Option<bool>)>,
}
impl Listener {
    pub(super) fn new(window: &gpui::Window, input: Rc<Input>) -> Option<Self> {
        let (connection, _) = x11rb::connect(None).ok()?;
        let window = crate::app::window_controls::x11_handle(window)?;
        let sources = Sources::query(&connection)?;
        let mut mask = XIEventMask::default();
        if !sources.touch.is_empty() {
            mask |= XIEventMask::TOUCH_BEGIN | XIEventMask::TOUCH_UPDATE | XIEventMask::TOUCH_END;
        }
        if !sources.pens.is_empty() {
            mask |= XIEventMask::MOTION
                | XIEventMask::BUTTON_PRESS
                | XIEventMask::BUTTON_RELEASE
                | XIEventMask::LEAVE;
        }
        if mask == XIEventMask::default() {
            return None;
        }
        connection
            .xinput_xi_select_events(
                window,
                &[xinput::EventMask {
                    deviceid: xinput::Device::ALL_MASTER.into(),
                    mask: vec![mask],
                }],
            )
            .ok()?
            .check()
            .ok()?;
        Some(Self {
            connection,
            input,
            sources,
            promoted: VecDeque::new(),
        })
    }
    pub(super) fn poll(&mut self) -> bool {
        for _ in 0..256 {
            let Ok(event) = self.connection.poll_for_event() else {
                return false;
            };
            match event {
                Some(Event::XinputTouchBegin(e)) => self.touch(e, TouchPhase::Down),
                Some(Event::XinputTouchUpdate(e)) => self.touch(e, TouchPhase::Update),
                Some(Event::XinputTouchEnd(e)) => self.touch(e, TouchPhase::Up),
                Some(Event::XinputMotion(e)) => self.pen(e, None),
                Some(Event::XinputButtonPress(e)) => self.pen(e, Some(true)),
                Some(Event::XinputButtonRelease(e)) => self.pen(e, Some(false)),
                Some(Event::XinputLeave(e)) => {
                    if let Some(p) = self.sources.pens.get_mut(&e.sourceid) {
                        p.tool.enter(false);
                        p.tool.finish(u32::from(e.sourceid), &self.input);
                    }
                }
                None => break,
                _ => {}
            }
        }
        true
    }
    fn touch(&mut self, event: xinput::TouchBeginEvent, phase: TouchPhase) {
        if !self.sources.touch.contains(&event.sourceid) {
            return;
        }
        let (x, y) = point(event.event_x, event.event_y);
        let id = event.detail;
        self.input.touch(&[NativeTouch {
            id,
            x,
            y,
            phase,
            attributes: Default::default(),
        }]);
        if self.input.contacts.borrow().claimed.contains(&id)
            && event
                .flags
                .contains(xinput::TouchEventFlags::TOUCH_EMULATING_POINTER)
        {
            self.remember(
                (x, y),
                match phase {
                    TouchPhase::Down => Some(true),
                    TouchPhase::Update => None,
                    _ => Some(false),
                },
            );
        }
    }
    fn pen(&mut self, p: xinput::ButtonPressEvent, button: Option<bool>) {
        let id = p.sourceid;
        let Some(pen) = self.sources.pens.get_mut(&id) else {
            return;
        };
        let pos = point(p.event_x, p.event_y);
        let engaged = self.input.pens.borrow().owns(u32::from(id));
        pen.event(p, button, &self.input);
        if engaged || self.input.pens.borrow().owns(u32::from(id)) {
            self.remember(pos, button);
        }
    }
    fn remember(&mut self, pos: (i32, i32), pressed: Option<bool>) {
        if self.promoted.len() == 32 {
            self.promoted.pop_front();
        }
        self.promoted.push_back((pos, pressed));
    }
    pub(super) fn promoted(&mut self, pos: (i32, i32), pressed: Option<bool>) -> bool {
        self.poll();
        let Some(i) = self
            .promoted
            .iter()
            .position(|(p, b)| *p == pos && *b == pressed)
        else {
            self.promoted.clear();
            return false;
        };
        self.promoted.drain(..=i);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xi2_axes_use_the_valuator_mask_and_signed_fixed_point() {
        let values = [
            xinput::Fp3232 {
                integral: 900,
                frac: 0,
            },
            xinput::Fp3232 {
                integral: -20,
                frac: 0x8000_0000,
            },
            xinput::Fp3232 {
                integral: 512,
                frac: 0,
            },
        ];
        let mask = [1 | (1 << 4), 1 << 2];
        assert_eq!(value(0, &mask, &values), Some(900.));
        assert_eq!(value(1, &mask, &values), None);
        assert_eq!(value(4, &mask, &values), Some(-19.5));
        assert_eq!(value(34, &mask, &values), Some(512.));
        assert_eq!(value(34, &mask, &values[..2]), None);
        assert_eq!(point(-65536, 3 << 16), (-1, 3));
    }
}
