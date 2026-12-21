//! Own keyboard state per window, independently of shortcut-inhibitor permission.
use super::wayland;
use gpui::Window;
use rustrdp::KeyboardLocks;
use std::{
    cell::RefCell,
    collections::HashMap,
    rc::{Rc, Weak},
};
use tokio::sync::watch;
use xkbcommon::xkb;

mod x11;

pub(super) const INDICATOR_NAMES: [&str; 4] = [
    xkb::LED_NAME_SCROLL,
    xkb::LED_NAME_NUM,
    xkb::LED_NAME_CAPS,
    "Kana",
];

pub(super) fn from_indicators(
    [scroll_lock, num_lock, caps_lock, kana_lock]: [bool; 4],
) -> KeyboardLocks {
    KeyboardLocks {
        scroll_lock,
        num_lock,
        caps_lock,
        kana_lock,
    }
}

#[derive(Clone, Default)]
pub(crate) struct Source(Rc<RefCell<Shared>>);

// Password inputs move between windows and don't own the workspace. Borrow the
// same seat as the desktop so a late release can't undo the next owner's mode.
#[derive(Default)]
struct WindowSources(HashMap<gpui::WindowId, Weak<RefCell<Shared>>>);

impl gpui::Global for WindowSources {}

#[derive(Default)]
struct Shared {
    backend: Option<Backend>,
    owner: Weak<()>,
}

enum Backend {
    Wayland(Box<wayland::Capture>),
    X11(Option<x11::Observer>),
    Unavailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum KeyboardMode {
    Inactive,
    Observe,
    Remote,
    Password,
}

impl Backend {
    fn for_window(window: &Window) -> Self {
        // GPUI synthetic test windows have no native handles.
        if cfg!(test) {
            return Self::Unavailable;
        }
        match gpui::guess_compositor() {
            "Wayland" => wayland::Capture::observe_locks(window)
                .map(|source| Self::Wayland(Box::new(source)))
                .unwrap_or(Self::Unavailable),
            "X11" => Self::X11(None),
            _ => Self::Unavailable,
        }
    }

    fn set_mode(&mut self, mode: KeyboardMode) {
        match self {
            Self::Wayland(source) => source.set_keyboard_mode(mode),
            Self::X11(source) if !mode.observes_keys() => *source = None,
            Self::X11(source) if source.is_none() => *source = x11::Observer::new(),
            _ => {}
        }
    }
}

impl KeyboardMode {
    pub(super) fn observes_keys(self) -> bool {
        matches!(self, Self::Observe | Self::Remote)
    }
}

impl Source {
    pub(crate) fn register(&self, id: gpui::WindowId, cx: &mut gpui::App) {
        let sources = &mut cx.default_global::<WindowSources>().0;
        sources.retain(|_, source| source.strong_count() != 0);
        sources.insert(id, Rc::downgrade(&self.0));
    }

    pub(crate) fn password(window: &Window, cx: &gpui::App) -> Option<Lease> {
        if cx.compositor_name() != "Wayland" || !wayland::supports_shared_text_input() {
            return None;
        }
        let source = cx
            .try_global::<WindowSources>()?
            .0
            .get(&window.window_handle().window_id())?
            .upgrade()?;
        Some(Self(source).lease(KeyboardMode::Password, || Backend::for_window(window)))
    }

    pub(crate) fn observe(&self, window: &Window) -> Lease {
        self.lease(KeyboardMode::Observe, || Backend::for_window(window))
    }

    pub(crate) fn control(&self, window: &Window) -> Lease {
        self.lease(KeyboardMode::Remote, || Backend::for_window(window))
    }

    fn lease(&self, mode: KeyboardMode, open: impl FnOnce() -> Backend) -> Lease {
        let token = Rc::new(());
        let mut shared = self.0.borrow_mut();
        shared.backend.get_or_insert_with(open).set_mode(mode);
        shared.owner = Rc::downgrade(&token);
        Lease {
            source: self.clone(),
            token,
        }
    }
}

enum Updates {
    Dispatch,
    Watch,
}

pub(crate) struct Lease {
    source: Source,
    token: Rc<()>,
}

impl Lease {
    pub(crate) fn waiting_for_password_focus(&self) -> bool {
        let mut shared = self.source.0.borrow_mut();
        if self.owns(&shared)
            && let Some(Backend::Wayland(source)) = &mut shared.backend
        {
            return source.waiting_for_password_focus();
        }
        false
    }

    fn owns(&self, shared: &Shared) -> bool {
        shared.owner.ptr_eq(&Rc::downgrade(&self.token))
    }

    fn updates(&self) -> Option<Updates> {
        let shared = self.source.0.borrow();
        if !self.owns(&shared) {
            return None;
        }
        match shared.backend.as_ref()? {
            Backend::Wayland(source) if source.needs_lock_dispatch() => Some(Updates::Dispatch),
            Backend::X11(Some(source)) if source.is_running() => Some(Updates::Watch),
            _ => None,
        }
    }

    pub(crate) fn needs_dispatch(&self) -> bool {
        matches!(self.updates(), Some(Updates::Dispatch))
    }

    pub(crate) fn can_observe(&self) -> bool {
        self.updates().is_some()
    }

    pub(crate) fn subscribe(&self) -> Option<watch::Receiver<Option<KeyboardLocks>>> {
        let shared = self.source.0.borrow();
        if self.owns(&shared)
            && let Some(Backend::X11(Some(source))) = &shared.backend
        {
            return Some(source.subscribe());
        }
        None
    }

    pub(crate) fn snapshot(&mut self) -> Option<KeyboardLocks> {
        let mut shared = self.source.0.borrow_mut();
        if !self.owns(&shared) {
            return None;
        }
        match shared.backend.as_mut()? {
            Backend::Wayland(source) => source.keyboard_locks(),
            Backend::X11(Some(source)) => source.snapshot(),
            _ => None,
        }
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let mut shared = self.source.0.borrow_mut();
        if self.owns(&shared)
            && let Some(source) = &mut shared.backend
        {
            source.set_mode(KeyboardMode::Inactive);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn taking_control_in_a_detached_window_does_not_steal_the_main_keyboard(
        app: &mut gpui::TestAppContext,
    ) {
        use crate::app::interaction::WindowState;
        let directory = tempfile::tempdir().unwrap();
        let paths = rustterm::config::AppPaths::discover(Some(directory.path().into())).unwrap();
        let main = app
            .add_empty_window()
            .update(|window, _| WindowState::new(window, &paths));
        let detached = app
            .add_empty_window()
            .update(|window, _| main.for_window(window));
        let (observer, _events) = x11::Observer::for_test(KeyboardLocks::default());
        let mut first = main
            .keyboard_source
            .lease(KeyboardMode::Remote, || Backend::X11(Some(observer)));
        let second = detached
            .keyboard_source
            .lease(KeyboardMode::Remote, || Backend::Unavailable);
        assert_eq!(first.snapshot(), Some(KeyboardLocks::default()));
        assert!(!second.can_observe());
    }

    #[test]
    fn unavailable_keyboard_source_needs_no_timer() {
        let source = Source::default();
        let lease = source.lease(KeyboardMode::Observe, || Backend::Unavailable);
        assert!(!lease.needs_dispatch());
        assert!(!lease.can_observe());
    }

    #[test]
    fn switching_panes_transfers_the_existing_observer_and_only_its_current_owner_can_suspend_it() {
        let source = Source::default();
        let locks = KeyboardLocks {
            num_lock: true,
            ..Default::default()
        };
        let (observer, sender) = x11::Observer::for_test(locks);
        let mut first = source.lease(KeyboardMode::Observe, || Backend::X11(Some(observer)));
        assert!(first.can_observe());
        assert_eq!(first.snapshot(), Some(locks));
        let mut second = source.lease(KeyboardMode::Remote, || {
            panic!("a second native observer was opened")
        });
        assert_eq!(first.snapshot(), None);
        assert!(first.subscribe().is_none());
        assert!(!first.can_observe());
        drop(first);
        assert_eq!(second.snapshot(), Some(locks));
        assert!(second.subscribe().is_some());
        assert!(!second.needs_dispatch());
        assert!(second.can_observe());
        drop(sender);
        assert!(!second.can_observe());
        drop(second);
        assert!(matches!(
            source.0.borrow().backend,
            Some(Backend::X11(None))
        ));
    }
}
