//! Linux digitizer samples are scoped to the active remote desktop surface.

mod wayland;
mod x11;
use super::{
    Contacts, NativeTouch,
    pen::{NativePen, PenRoute},
};
use rustrdp::{PenAttributes, PenPhase, TouchPhase};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    rc::Rc,
    time::Instant,
};
type SendFrame = dyn Fn(Instant, &[NativeTouch]) -> bool;

struct Input {
    contacts: RefCell<Contacts>,
    pens: RefCell<PenRoute>,
    hit: Box<dyn Fn(i32, i32) -> bool>,
    send: Box<SendFrame>,
    pen: Box<dyn Fn(NativePen, bool) -> bool>,
    scale: Cell<f32>,
    serial: Cell<u32>,
}
impl Input {
    fn new(
        hit: impl Fn(i32, i32) -> bool + 'static,
        send: impl Fn(Instant, &[NativeTouch]) -> bool + 'static,
        pen: impl Fn(NativePen, bool) -> bool + 'static,
    ) -> Self {
        Self {
            contacts: Default::default(),
            pens: Default::default(),
            hit: Box::new(hit),
            send: Box::new(send),
            pen: Box::new(pen),
            scale: Cell::new(1.),
            serial: Cell::new(0),
        }
    }
    fn next(&self) -> u32 {
        self.serial.set(self.serial.get().wrapping_add(1));
        self.serial.get()
    }
    fn position(&self, x: f64, y: f64) -> (i32, i32) {
        let scale = f64::from(self.scale.get());
        ((x * scale).round() as i32, (y * scale).round() as i32)
    }
    fn touch(&self, points: &[NativeTouch]) {
        self.contacts.borrow_mut().frame(
            self.next(),
            Instant::now(),
            points,
            &*self.hit,
            &*self.send,
        );
    }
    fn cancel(&self) {
        self.contacts
            .borrow_mut()
            .cancel(Instant::now(), &*self.send);
        self.pens.borrow_mut().cancel(&*self.pen);
    }
    fn reset(&self) {
        self.cancel();
        self.contacts.replace(Contacts::default());
        self.pens.replace(PenRoute::default());
    }
}

// One wl_touch.frame groups all geometry and position updates from a sample.
// A DOWN and UP received before the frame boundary still represent a tap.
#[derive(Default)]
struct Fingers {
    points: BTreeMap<u32, NativeTouch>,
    changed: BTreeMap<u32, NativeTouch>,
}
impl Fingers {
    fn down(&mut self, id: u32, x: f64, y: f64, input: &Input) {
        if self.points.len() >= 255 {
            return;
        }
        if self.changed.contains_key(&id) {
            self.finish(input);
        }
        let (x, y) = input.position(x, y);
        let point = NativeTouch {
            id,
            x,
            y,
            phase: TouchPhase::Down,
            attributes: Default::default(),
        };
        self.points.insert(id, point);
        self.changed.insert(id, point);
    }
    fn motion(&mut self, id: u32, x: f64, y: f64, input: &Input) {
        if let Some(p) = self.points.get_mut(&id) {
            (p.x, p.y) = input.position(x, y);
            self.changed.insert(id, *p);
        }
    }
    fn shape(&mut self, id: u32, major: f64, minor: f64, angle: f64, input: &Input) {
        let Some(p) = self.points.get_mut(&id) else {
            return;
        };
        let radius = |diameter: f64| {
            (diameter * f64::from(input.scale.get()) / 2.)
                .ceil()
                .clamp(1., 16383.) as i16
        };
        let (w, h) = (radius(minor), radius(major));
        p.attributes.rect = Some([-w, -h, w, h]);
        p.attributes.orientation = Some((-angle.round() as i32).rem_euclid(360) as u16);
        self.changed.insert(id, *p);
    }
    fn up(&mut self, id: u32, input: &Input) {
        if self.changed.contains_key(&id) {
            self.finish(input);
        }
        if let Some(mut p) = self.points.remove(&id) {
            p.phase = TouchPhase::Up;
            self.changed.insert(id, p);
        }
    }
    fn finish(&mut self, input: &Input) {
        if self.changed.is_empty() {
            return;
        }
        input.touch(&self.changed.values().copied().collect::<Vec<_>>());
        self.changed.clear();
        for p in self.points.values_mut() {
            p.phase = TouchPhase::Update;
        }
    }
}

#[derive(Default)]
struct Tool {
    inside: bool,
    down: bool,
    previous: bool,
    position: (i32, i32),
    attributes: PenAttributes,
}
impl Tool {
    fn enter(&mut self, inside: bool) {
        self.inside = inside;
        if !inside {
            self.down = false;
        }
    }
    fn pressure(&mut self, value: u32) {
        self.attributes.pressure = Some(((value.min(65535) * 1024 + 32767) / 65535) as u16);
    }
    fn tilt(&mut self, x: f64, y: f64) {
        self.attributes.tilt_x = Some(x.round().clamp(-90., 90.) as i16);
        self.attributes.tilt_y = Some(y.round().clamp(-90., 90.) as i16);
    }
    fn finish(&mut self, id: u32, input: &Input) {
        let mut pens = input.pens.borrow_mut();
        if !self.inside {
            if pens.owns(id) {
                pens.leave(id, self.previous, &*input.pen);
            }
            self.previous = false;
            return;
        }
        let phase = match (self.previous, self.down) {
            (false, false) => PenPhase::Hover,
            (false, true) => PenPhase::Down,
            (true, true) => PenPhase::Update,
            (true, false) => PenPhase::UpInRange,
        };
        self.previous = self.down;
        let (x, y) = self.position;
        pens.sample(
            input.next(),
            NativePen {
                slot: 0,
                id,
                x,
                y,
                captured_at: Instant::now(),
                phase,
                attributes: self.attributes,
            },
            &*input.pen,
        );
    }
}

#[derive(Default)]
struct Hardware {
    touches: u8,
    pen: bool,
}
impl Hardware {
    fn from_devices<'a>(devices: impl IntoIterator<Item = (&'a str, Option<u8>)>) -> Self {
        let mut found = Self::default();
        for (properties, contacts) in devices {
            let has = |tag| properties.lines().any(|p| p == tag);
            if has("E:ID_INPUT_TOUCHSCREEN=1") {
                // Wayland seats don't report slot counts. Bound an inaccessible
                // multitouch device to ten simultaneous local contacts.
                found.touches = found.touches.saturating_add(contacts.unwrap_or(10));
            }
            found.pen |= has("E:ID_INPUT_TABLET=1") && !has("E:ID_INPUT_TABLET_PAD=1");
        }
        found
    }
    fn local() -> Self {
        let mut found = Self::default();
        let Ok(nodes) = std::fs::read_dir("/sys/class/input") else {
            return found;
        };
        for entry in nodes.flatten() {
            let Ok(node) = entry.file_name().into_string() else {
                continue;
            };
            if !node
                .strip_prefix("event")
                .is_some_and(|n| n.parse::<u32>().is_ok())
            {
                continue;
            }
            let Ok(dev) = std::fs::read_to_string(entry.path().join("dev")) else {
                continue;
            };
            let Ok(metadata) = std::fs::read_to_string(format!("/run/udev/data/c{}", dev.trim()))
            else {
                continue;
            };
            if metadata.lines().any(|s| {
                s.starts_with("E:ID_SEAT=")
                    && s != format!(
                        "E:ID_SEAT={}",
                        std::env::var("XDG_SEAT").unwrap_or_else(|_| "seat0".into())
                    )
            }) {
                continue;
            }
            let count = metadata
                .lines()
                .any(|p| p == "E:ID_INPUT_TOUCHSCREEN=1")
                .then(|| Self::slots(&node))
                .flatten();
            let caps = Self::from_devices([(&*metadata, count)]);
            found.touches = found.touches.saturating_add(caps.touches);
            found.pen |= caps.pen;
        }
        found
    }
    fn slots(node: &str) -> Option<u8> {
        use std::os::{fd::AsRawFd, unix::fs::OpenOptionsExt};
        let file = std::fs::File::options()
            .read(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
            .open(std::path::Path::new("/dev/input").join(node))
            .ok()?;
        let mut info = [0i32; 6];
        // SAFETY: EVIOCGABS(ABS_MT_SLOT) writes one input_absinfo. Query only the
        // descriptor, never read device events outside the compositor.
        let opcode = rustix::ioctl::opcode::read::<[i32; 6]>(b'E', 0x40 + 0x2f);
        if unsafe { libc::ioctl(file.as_raw_fd(), opcode as _, info.as_mut_ptr()) } < 0 {
            return None;
        }
        u8::try_from(info[2].checked_sub(info[1])?.checked_add(1)?).ok()
    }
}

enum Backend {
    Wayland(Box<wayland::Listener>),
    X11(Box<x11::Listener>),
}
impl Backend {
    fn poll(&mut self) -> bool {
        match self {
            Self::Wayland(w) => w.poll(),
            Self::X11(x) => x.poll(),
        }
    }
}
pub(in crate::app::rdp_view) struct TouchHook {
    input: Rc<Input>,
    wayland: bool,
    backend: Rc<RefCell<Option<Backend>>>,
    wake: Rc<tokio::sync::Notify>,
    _task: gpui::Task<()>,
}
impl TouchHook {
    pub(in crate::app::rdp_view) fn capabilities(cx: &gpui::App) -> (u8, bool) {
        let hw = match cx.compositor_name() {
            "Wayland" => Hardware::local(),
            "X11" => x11::hardware().unwrap_or_default(),
            _ => Hardware::default(),
        };
        (hw.touches, hw.pen)
    }
    pub(in crate::app::rdp_view) fn install(
        _window: &gpui::Window,
        cx: &gpui::App,
        hit: impl Fn(i32, i32) -> bool + 'static,
        send: impl Fn(Instant, &[NativeTouch]) -> bool + 'static,
        pen: impl Fn(NativePen, bool) -> bool + 'static,
    ) -> Option<Self> {
        let wayland = match cx.compositor_name() {
            "Wayland" => true,
            "X11" => false,
            _ => return None,
        };
        let input = Rc::new(Input::new(hit, send, pen));
        let backend: Rc<RefCell<Option<Backend>>> = Default::default();
        let wake = Rc::new(tokio::sync::Notify::new());
        let weak = Rc::downgrade(&backend);
        let notify = wake.clone();
        let state = input.clone();
        let task = cx.spawn(async move |cx| {
            loop {
                notify.notified().await;
                loop {
                    let Some(listener) = weak.upgrade() else {
                        return;
                    };
                    {
                        let mut listener = listener.borrow_mut();
                        let Some(source) = listener.as_mut() else {
                            break;
                        };
                        if !source.poll() {
                            listener.take();
                            state.reset();
                            break;
                        }
                    }
                    drop(listener);
                    let active =
                        !state.contacts.borrow().held.is_empty() || state.pens.borrow().held();
                    let interval = if active { 4 } else { 16 };
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(interval))
                        .await;
                }
            }
        });
        Some(Self {
            input,
            wayland,
            backend,
            wake,
            _task: task,
        })
    }
    pub(in crate::app::rdp_view) fn activate(&self, window: &gpui::Window) {
        if self.backend.borrow().is_some() {
            return;
        }
        self.input.scale.set(if self.wayland {
            window.scale_factor()
        } else {
            1.
        });
        let listener = if self.wayland {
            wayland::Listener::new(window, self.input.clone())
                .map(|v| Backend::Wayland(Box::new(v)))
        } else {
            x11::Listener::new(window, self.input.clone()).map(|v| Backend::X11(Box::new(v)))
        };
        if let Some(listener) = listener {
            *self.backend.borrow_mut() = Some(listener);
            self.wake.notify_one();
        }
    }
    pub(in crate::app::rdp_view) fn cancel(&self) {
        self.backend.borrow_mut().take();
        self.input.reset();
    }
    pub(in crate::app::rdp_view) fn promoted(&self, x: i32, y: i32, pressed: Option<bool>) -> bool {
        if let Some(Backend::X11(x11)) = self.backend.borrow_mut().as_mut() {
            return x11.promoted((x, y), pressed);
        }
        false
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn hardware_counts_only_direct_touch_and_pen_tools() {
        let caps = Hardware::from_devices([
            ("E:ID_INPUT_TOUCHPAD=1", Some(8)),
            ("E:ID_INPUT_TOUCHSCREEN=1", Some(5)),
            ("E:ID_INPUT_TOUCHSCREEN=1", Some(10)),
            ("E:ID_INPUT_TABLET_PAD=1", None),
        ]);
        assert_eq!((caps.touches, caps.pen), (15, false));
        let caps = Hardware::from_devices([("E:ID_INPUT_TABLET=1", None)]);
        assert_eq!((caps.touches, caps.pen), (0, true));
    }

    #[test]
    fn wayland_frame_keeps_every_finger_and_releases_contacts_only_once() {
        let seen = Rc::new(RefCell::new(vec![]));
        let output = seen.clone();
        let input = Input::new(
            |x, _| x >= 20,
            move |_, points| {
                output.borrow_mut().push(points.to_vec());
                true
            },
            |_, _| false,
        );
        input.scale.set(2.0);
        let mut frame = Fingers::default();
        frame.down(0, 1., 8., &input);
        frame.down(19, 22., 3., &input);
        frame.down(20, 30., 5., &input);
        frame.shape(19, 8.0, 4.0, 0.0, &input);
        frame.finish(&input);
        let fingers = seen.borrow()[0].clone();
        assert_eq!(fingers.len(), 2);
        assert_eq!(
            (fingers[0].x, fingers[0].y, fingers[0].phase),
            (44, 6, TouchPhase::Down)
        );
        assert_eq!(fingers[0].attributes.rect, Some([-4, -8, 4, 8]));
        frame.motion(20, 200., 5., &input);
        frame.motion(20, 250., 5., &input);
        frame.up(19, &input);
        frame.finish(&input);
        assert_eq!(seen.borrow()[1].len(), 2);
        assert!(
            seen.borrow()[1]
                .iter()
                .any(|p| p.id == 20 && p.x == 500 && p.phase == TouchPhase::Update)
        );
        input.cancel();
        input.cancel();
        assert_eq!(seen.borrow().len(), 3);
        assert_eq!(seen.borrow()[2][0].phase, TouchPhase::Cancel);
        assert_eq!(seen.borrow()[2][0].id, 20);
    }
    #[test]
    fn tip_motion_hover_and_proximity_produce_real_pen_transitions() {
        let mut p = Tool::default();
        let seen = Rc::new(RefCell::new(Vec::new()));
        let output = seen.clone();
        let input = Input::new(
            |_, _| true,
            |_, _| false,
            move |sample, _| {
                output.borrow_mut().push(sample);
                true
            },
        );
        p.enter(true);
        p.position = (6, 9);
        p.finish(77, &input);
        p.down = true;
        p.pressure(32768);
        p.tilt(22.6, -18.0);
        p.finish(77, &input);
        p.finish(77, &input);
        p.down = false;
        p.finish(77, &input);
        p.enter(false);
        p.finish(77, &input);
        let seen = seen.borrow();
        use rustrdp::PenPhase::*;
        assert_eq!(
            seen.iter().map(|s| s.phase).collect::<Vec<_>>(),
            [Hover, Down, Update, UpInRange, Leave]
        );
        assert_eq!(seen[1].attributes.pressure, Some(512));
        assert_eq!(seen[1].attributes.tilt_y, Some(-18));
    }
}
