//! Window prompts are exclusive: GPUI otherwise replaces the previous prompt.
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, Ordering},
};

use rustterm::config::{ShortcutAction, ShortcutChord, ShortcutModifiers, Shortcuts};

// AltGr can arrive as Ctrl+Alt with a text payload. Leave it to the editor.
fn shortcut_modifiers(stroke: &gpui::Keystroke) -> Option<ShortcutModifiers> {
    let m = stroke.modifiers;
    if m.function || (m.control && m.alt && !m.platform && stroke.key_char.is_some()) {
        return None;
    }
    Some(ShortcutModifiers {
        control: m.control,
        alt: m.alt,
        platform: m.platform,
        shift: m.shift,
    })
}

pub(super) fn capture_shortcut(stroke: &gpui::Keystroke) -> Option<ShortcutChord> {
    ShortcutChord::capture(&stroke.key, shortcut_modifiers(stroke)?)
}

/// Search an action and its visible bindings in settings and the command palette.
pub(super) fn matches_shortcut(query: &str, label: &str, binding: &str) -> bool {
    let label = label.to_lowercase();
    let binding = binding.to_lowercase();
    let query = compact_shortcut(query);
    // S and F1 name complete keys. Keep longer prefixes like "Sp" searchable.
    let exact = query.split_whitespace().filter(|term| {
        let (prefix, key) = term.rsplit_once('+').unwrap_or(("", term));
        (!prefix.is_empty() && key.len() == 1)
            || key
                .strip_prefix('f')
                .is_some_and(|n| n.parse::<u8>().is_ok())
    });
    // Search each alternative independently so two different bindings can't form a hit.
    binding.split(" / ").any(|binding| {
        let chord = compact_shortcut(binding);
        exact.clone().all(|term| chord.ends_with(term))
            && crate::app::route_labels::matches_terms(&format!("{label} {chord}"), &query)
    })
}

fn compact_shortcut(text: &str) -> std::borrow::Cow<'_, str> {
    if text.contains(" +") || text.contains("+ ") {
        text.replace(" +", "+").replace("+ ", "+").into()
    } else {
        text.into()
    }
}

pub(super) fn shortcut_action(
    shortcuts: &Shortcuts,
    stroke: &gpui::Keystroke,
) -> Option<ShortcutAction> {
    shortcuts.action(&stroke.key, shortcut_modifiers(stroke)?)
}

/// Finish a window-scoped task where it started. An entity can be shared by
/// multiple windows, and GPUI's entity lookup follows its most recent render.
/// Closing either the originating window or the view cancels the callback.
pub(super) fn update_origin<T: 'static>(
    view: &gpui::WeakEntity<T>,
    cx: &mut gpui::AsyncWindowContext,
    finish: impl FnOnce(&mut T, &mut gpui::Window, &mut gpui::Context<T>),
) {
    let _ = cx.update(|window, cx| view.update(cx, |view, cx| finish(view, window, cx)));
}

#[derive(Clone, Default)]
pub struct PromptGate {
    // Each native window can own one prompt. Only the lock epoch is shared.
    busy: Arc<AtomicBool>,
    epoch: Arc<AtomicU64>,
}

pub struct PromptPermit {
    gate: PromptGate,
    epoch: u64,
}

impl PromptGate {
    fn for_window(&self) -> Self {
        Self {
            busy: Default::default(),
            epoch: self.epoch.clone(),
        }
    }

    pub fn acquire(&self) -> Option<PromptPermit> {
        let epoch = self.lock_epoch();
        if epoch & 1 != 0 || self.busy.swap(true, Ordering::AcqRel) {
            return None;
        }
        let permit = PromptPermit {
            gate: self.clone(),
            epoch,
        };
        permit.is_valid().then_some(permit)
    }

    pub fn is_busy(&self) -> bool {
        self.busy.load(Ordering::Acquire)
    }

    pub fn is_blocked(&self) -> bool {
        self.lock_epoch() & 1 != 0
    }

    /// Odd epochs are locked. A lock/unlock pair also invalidates old callbacks.
    pub fn lock_epoch(&self) -> u64 {
        self.epoch.load(Ordering::Acquire)
    }

    pub(super) fn set_locked(&self, locked: bool) {
        let _ = self
            .epoch
            .try_update(Ordering::AcqRel, Ordering::Acquire, |epoch| {
                (epoch & 1 != u64::from(locked)).then(|| epoch.wrapping_add(1))
            });
    }
}

impl PromptPermit {
    pub fn is_valid(&self) -> bool {
        self.gate.lock_epoch() == self.epoch
    }
}

impl Drop for PromptPermit {
    fn drop(&mut self) {
        self.gate.busy.store(false, Ordering::Release);
    }
}

/// A one-shot shortcut stays pressed across changes of the active pane.
#[derive(Default)]
pub(super) struct ShortcutKeys(std::cell::RefCell<Vec<String>>);

impl ShortcutKeys {
    pub fn press(&self, event: &gpui::KeyDownEvent, cx: &gpui::App) -> bool {
        // GPUI's X11 backend coalesces auto-repeat releases but reports every
        // key down as a new press. Other backends supply the repeat flag.
        !event.is_held && (cx.compositor_name() != "X11" || self.remember(&event.keystroke.key))
    }

    pub fn consume(
        &self,
        event: &gpui::KeyDownEvent,
        window: &mut gpui::Window,
        cx: &mut gpui::App,
    ) -> bool {
        window.prevent_default();
        cx.stop_propagation();
        self.press(event, cx)
    }

    /// A picker can close on key-down. Its repeats still belong to the picker
    /// after focus returns to an interactive session.
    pub fn navigation_repeat(
        &self,
        event: &gpui::KeyDownEvent,
        navigating: bool,
        cx: &gpui::App,
    ) -> bool {
        let key = &event.keystroke.key;
        if !event.is_held && cx.compositor_name() != "X11" {
            self.release(key);
        }
        if navigating {
            !self.remember(key) || event.is_held
        } else {
            self.0.borrow().contains(key)
        }
    }

    fn remember(&self, key: &str) -> bool {
        let mut keys = self.0.borrow_mut();
        if keys.iter().any(|held| held.eq_ignore_ascii_case(key)) {
            return false;
        }
        keys.push(key.to_owned());
        true
    }

    pub fn release(&self, key: &str) {
        self.0
            .borrow_mut()
            .retain(|held| !held.eq_ignore_ascii_case(key));
    }

    pub fn clear(&self) {
        self.0.borrow_mut().clear();
    }
}

#[derive(Clone)]
pub struct WindowState {
    pub handle: gpui::AnyWindowHandle,
    pub(super) rdp_toolbar_position: std::rc::Rc<std::cell::Cell<Option<f32>>>,
    pub(super) shortcuts: std::rc::Rc<ShortcutKeys>,
    pub prompts: PromptGate,
    #[cfg(target_os = "linux")]
    pub keyboard_source: super::input_capture::linux_locks::Source,
    last_input: std::rc::Rc<std::cell::Cell<std::time::Instant>>,
    pub visibility: crate::app::window_visibility::WindowVisibility,
    diagnostics_dir: Arc<std::path::Path>,
    pub rdp_directories: rustterm::rdp::RdpDirectories,
}
impl WindowState {
    pub fn rendering(&self, cx: &gpui::App) -> super::ui::RenderPolicy {
        super::ui::RenderPolicy::for_handle(self.handle, cx)
    }

    pub fn for_window(&self, window: &mut gpui::Window) -> Self {
        Self {
            handle: window.window_handle(),
            rdp_toolbar_position: Default::default(),
            shortcuts: Default::default(),
            prompts: self.prompts.for_window(),
            #[cfg(target_os = "linux")]
            keyboard_source: Default::default(),
            visibility: crate::app::window_visibility::WindowVisibility::new(window),
            ..self.clone()
        }
    }

    pub fn new(window: &gpui::Window, paths: &rustterm::config::AppPaths) -> Self {
        Self {
            handle: window.window_handle(),
            rdp_toolbar_position: Default::default(),
            shortcuts: Default::default(),
            prompts: PromptGate::default(),
            #[cfg(target_os = "linux")]
            keyboard_source: Default::default(),
            last_input: std::rc::Rc::new(std::cell::Cell::new(std::time::Instant::now())),
            visibility: crate::app::window_visibility::WindowVisibility::new(window),
            diagnostics_dir: paths.logs().into(),
            rdp_directories: paths.into(),
        }
    }

    pub fn note_input(&self) {
        self.last_input.set(std::time::Instant::now());
    }

    pub fn idle_time(&self) -> std::time::Duration {
        self.last_input.get().elapsed()
    }

    pub fn record(&self, event: &'static str, pane: usize) {
        super::diagnostics::record(&self.diagnostics_dir, event, pane);
    }

    pub fn record_values(&self, event: &'static str, values: impl Into<Vec<u64>>) {
        super::diagnostics::record_values(&self.diagnostics_dir, event, values);
    }

    pub fn record_with_context(
        &self,
        event: &'static str,
        context: Option<&'static str>,
        pane: usize,
    ) {
        super::diagnostics::record_with_context(&self.diagnostics_dir, event, context, pane);
    }

    pub fn set_locked(&self, locked: bool) {
        if locked {
            self.shortcuts.clear();
        }
        self.prompts.set_locked(locked);
    }

    pub fn is_locked(&self) -> bool {
        self.prompts.is_blocked()
    }

    pub fn content_visible(&self) -> bool {
        self.visibility.is_visible() && !self.is_locked()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn recording_and_matching_leave_altgr_text_to_the_editor() {
        use super::{ShortcutAction, Shortcuts, capture_shortcut, shortcut_action};
        let read = |key| gpui::Keystroke::parse(key).unwrap();
        let mut shortcuts = Shortcuts::default();
        let chord = capture_shortcut(&read("ctrl-alt-a")).unwrap();
        shortcuts.assign(ShortcutAction::QuickOpen, Some(chord));
        assert_eq!(
            shortcut_action(&shortcuts, &read("ctrl-alt-a")),
            Some(ShortcutAction::QuickOpen)
        );
        for key in [
            "a",
            "shift-space",
            "shift",
            "ctrl-alt-a->ä",
            "fn-ctrl-alt-a",
        ] {
            assert!(capture_shortcut(&read(key)).is_none(), "{key}");
            assert_eq!(shortcut_action(&shortcuts, &read(key)), None);
        }
    }

    use super::*;

    #[test]
    fn x11_shortcuts_need_a_release_before_the_next_press() {
        let first = ShortcutKeys::default();
        let other = ShortcutKeys::default();
        assert!(first.remember("V"));
        assert!(!first.remember("v"));
        assert!(other.remember("v"));
        assert!(first.remember("enter"));
        first.release("v");
        assert!(!first.remember("enter"));
        assert!(first.remember("v"));
        first.clear();
        assert!(first.remember("enter"));
    }

    #[gpui::test]
    fn detached_window_detects_its_own_renderer(app: &mut gpui::TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let paths = rustterm::config::AppPaths::discover(Some(directory.path().into())).unwrap();
        use crate::app::ui::RenderPolicy;
        let owner = app.add_empty_window().update(|window, cx| {
            RenderPolicy::mark_software(window, cx);
            WindowState::new(window, &paths)
        });
        app.add_empty_window().update(|window, cx| {
            RenderPolicy::install(window, cx);
            let detached = owner.for_window(window);
            assert_eq!(detached.rendering(cx), RenderPolicy::Standard);
            assert_eq!(owner.rendering(cx), RenderPolicy::Software);
        });
    }

    #[gpui::test]
    fn restoring_a_visible_window_keeps_content_hidden_until_unlock(
        app: &mut gpui::TestAppContext,
    ) {
        let directory = tempfile::tempdir().unwrap();
        let paths = rustterm::config::AppPaths::discover(Some(directory.path().into())).unwrap();
        app.add_empty_window().update(|window, _| {
            let state = WindowState::new(window, &paths);
            assert!(state.content_visible());
            state.set_locked(true);
            assert!(!state.content_visible());
            state.set_locked(false);
            assert!(state.content_visible());
        });
    }

    #[gpui::test]
    fn detached_windows_share_lock_and_activity_but_not_visibility(app: &mut gpui::TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let paths = rustterm::config::AppPaths::discover(Some(directory.path().into())).unwrap();
        let owner = app
            .add_empty_window()
            .update(|window, _| WindowState::new(window, &paths));
        let detached = app
            .add_empty_window()
            .update(|window, _| owner.for_window(window));
        assert!(
            !owner
                .visibility
                .subscribe()
                .same_channel(&detached.visibility.subscribe())
        );
        let pending = detached.prompts.acquire().unwrap();
        owner.set_locked(true);
        assert!(!pending.is_valid());
        assert!(!detached.content_visible());
        owner.set_locked(false);
        assert!(detached.content_visible());
        detached.note_input();
        assert_eq!(owner.last_input.get(), detached.last_input.get());
    }

    #[test]
    fn prompts_cannot_replace_each_other_and_cancellation_releases_the_gate() {
        let gate = PromptGate::default();
        let other_pane = gate.clone();
        let pending = gate.acquire().unwrap();
        assert!(other_pane.acquire().is_none());
        drop(pending);
        assert!(other_pane.acquire().is_some());
        assert!(!gate.is_busy());
    }

    #[gpui::test]
    fn prompts_are_exclusive_per_window_and_an_application_lock_invalidates_all(
        app: &mut gpui::TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let paths = rustterm::config::AppPaths::discover(Some(dir.path().into())).unwrap();
        let first = app
            .add_empty_window()
            .update(|window, _| WindowState::new(window, &paths));
        let second = app
            .add_empty_window()
            .update(|window, _| first.for_window(window));
        let a = first.prompts.acquire().unwrap();
        let b = second.prompts.acquire().expect("independent window");
        assert!(first.prompts.acquire().is_none() && second.prompts.acquire().is_none());
        drop(a);
        assert!(!first.prompts.is_busy() && b.is_valid() && second.prompts.is_busy());
        let a = first.prompts.acquire().unwrap();
        second.set_locked(true);
        assert!(!a.is_valid() && !b.is_valid());
        first.set_locked(false);
        assert!(!a.is_valid() && !b.is_valid());
        drop((a, b));
        assert!(first.prompts.acquire().is_some() && second.prompts.acquire().is_some());
    }

    #[test]
    fn locking_invalidates_pending_prompts_even_after_unlocking() {
        let gate = PromptGate::default();
        let epoch = gate.lock_epoch();
        let permit = gate.acquire().unwrap();
        assert_eq!(gate.lock_epoch(), epoch);
        assert!(permit.is_valid());
        gate.set_locked(true);
        assert!(gate.is_blocked());
        assert!(gate.is_busy());
        assert!(!permit.is_valid());
        assert!(gate.acquire().is_none());
        gate.set_locked(false);
        assert_ne!(gate.lock_epoch(), epoch);
        assert!(!gate.is_blocked());
        assert!(!permit.is_valid());
        assert!(gate.acquire().is_none());
        drop(permit);
        assert!(gate.acquire().unwrap().is_valid());
    }

    #[test]
    fn releasing_a_prompt_preserves_the_window_lock() {
        let gate = PromptGate::default();
        let permit = gate.acquire().unwrap();
        gate.set_locked(true);
        drop(permit);
        assert!(!gate.is_busy());
        assert!(gate.is_blocked());
        assert!(gate.acquire().is_none());
        gate.set_locked(false);
        assert!(gate.acquire().unwrap().is_valid());
    }
}
