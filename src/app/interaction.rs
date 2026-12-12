//! Window prompts are exclusive: GPUI otherwise replaces the previous prompt.
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

const PROMPT_BUSY: u64 = 1;
const WINDOW_LOCKED: u64 = 2;
const NEXT_GENERATION: u64 = 4;
const FLAGS: u64 = PROMPT_BUSY | WINDOW_LOCKED;

#[derive(Clone, Default)]
pub struct PromptGate(Arc<AtomicU64>);
pub struct PromptPermit {
    state: Arc<AtomicU64>,
    generation: u64,
}
impl PromptGate {
    pub fn acquire(&self) -> Option<PromptPermit> {
        let state = self.0.load(Ordering::Acquire);
        if state & FLAGS != 0 {
            return None;
        }
        self.0
            .compare_exchange(
                state,
                state | PROMPT_BUSY,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .ok()
            .map(|_| PromptPermit {
                state: self.0.clone(),
                generation: state,
            })
    }

    pub fn is_busy(&self) -> bool {
        self.0.load(Ordering::Acquire) & PROMPT_BUSY != 0
    }

    pub fn is_blocked(&self) -> bool {
        self.0.load(Ordering::Acquire) & WINDOW_LOCKED != 0
    }

    /// Changes when the window locks, including a lock/unlock between callbacks.
    pub fn lock_epoch(&self) -> u64 {
        self.0.load(Ordering::Acquire) & !PROMPT_BUSY
    }

    fn set_locked(&self, locked: bool) {
        if locked {
            let _ = self
                .0
                .try_update(Ordering::AcqRel, Ordering::Acquire, |state| {
                    (state & WINDOW_LOCKED == 0)
                        .then(|| state.wrapping_add(NEXT_GENERATION) | WINDOW_LOCKED)
                });
        } else {
            self.0.fetch_and(!WINDOW_LOCKED, Ordering::AcqRel);
        }
    }
}

impl PromptPermit {
    /// A result obtained before locking cannot authorize work after unlocking.
    pub fn is_valid(&self) -> bool {
        self.state.load(Ordering::Acquire) & !PROMPT_BUSY == self.generation
    }
}
impl Drop for PromptPermit {
    fn drop(&mut self) {
        self.state.fetch_and(!PROMPT_BUSY, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn detached_windows_share_the_lock_activity_and_authentication(app: &mut gpui::TestAppContext) {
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
        assert!(owner.take_authentication_receiver().is_some());
        assert!(detached.take_authentication_receiver().is_none());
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

#[derive(Clone)]
pub struct WindowState {
    pub handle: gpui::AnyWindowHandle,
    pub prompts: PromptGate,
    #[cfg(target_os = "linux")]
    pub keyboard_source: super::input_capture::linux_locks::Source,
    last_input: std::rc::Rc<std::cell::Cell<std::time::Instant>>,
    pub visibility: crate::app::window_visibility::WindowVisibility,
    diagnostics_dir: Arc<std::path::Path>,
    pub rdp_directories: rustterm::rdp::RdpDirectories,
    pub authentication: tokio::sync::mpsc::Sender<rustterm::session::AuthenticationChallenge>,
    authentication_receiver: Arc<
        std::sync::Mutex<
            Option<tokio::sync::mpsc::Receiver<rustterm::session::AuthenticationChallenge>>,
        >,
    >,
}
impl WindowState {
    pub fn for_window(&self, window: &mut gpui::Window) -> Self {
        Self {
            handle: window.window_handle(),
            visibility: crate::app::window_visibility::WindowVisibility::detached(window),
            ..self.clone()
        }
    }

    pub fn new(window: &gpui::Window, paths: &rustterm::config::AppPaths) -> Self {
        let (authentication, receiver) = tokio::sync::mpsc::channel(8);
        Self {
            handle: window.window_handle(),
            prompts: PromptGate::default(),
            #[cfg(target_os = "linux")]
            keyboard_source: Default::default(),
            last_input: std::rc::Rc::new(std::cell::Cell::new(std::time::Instant::now())),
            visibility: crate::app::window_visibility::WindowVisibility::new(window),
            diagnostics_dir: paths.logs().into(),
            rdp_directories: paths.into(),
            authentication,
            authentication_receiver: Arc::new(std::sync::Mutex::new(Some(receiver))),
        }
    }

    pub fn note_input(&self) {
        self.last_input.set(std::time::Instant::now());
    }

    pub fn idle_time(&self) -> std::time::Duration {
        self.last_input.get().elapsed()
    }

    pub fn take_authentication_receiver(
        &self,
    ) -> Option<tokio::sync::mpsc::Receiver<rustterm::session::AuthenticationChallenge>> {
        self.authentication_receiver
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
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
        self.prompts.set_locked(locked);
    }

    pub fn is_locked(&self) -> bool {
        self.prompts.is_blocked()
    }

    pub fn content_visible(&self) -> bool {
        self.visibility.is_visible() && !self.is_locked()
    }
}
