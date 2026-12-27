//! Device-local layout writes are independent of profile and credential commits.
use super::{NoticeSource, Workspace};
use gpui::{Context, Task};
use rustterm::config::WorkspaceStatus;
use rustterm::i18n::{Message, messages as key};
use std::time::Duration;

#[derive(Default)]
pub(super) struct LayoutWriter {
    state: State,
    timer: Option<Task<()>>,
}

#[derive(Default)]
enum State {
    #[default]
    Clean,
    Dirty,
    Saving {
        changed: bool,
    },
    Failed,
    Unavailable,
}

impl LayoutWriter {
    pub(super) fn saving(&self) -> bool {
        matches!(self.state, State::Saving { .. })
    }

    pub(super) fn failed(&self) -> bool {
        matches!(self.state, State::Failed)
    }

    fn mark_dirty(&mut self) {
        match &mut self.state {
            State::Saving { changed } => *changed = true,
            State::Unavailable => {}
            _ => self.state = State::Dirty,
        }
    }

    fn begin(&mut self) -> bool {
        if !matches!(self.state, State::Dirty) {
            return false;
        }
        self.timer = None;
        self.state = State::Saving { changed: false };
        true
    }

    fn complete(&mut self, success: bool) {
        self.state = match self.state {
            State::Saving { changed: true } => State::Dirty,
            _ if success => State::Clean,
            _ => State::Failed,
        };
    }
}

impl Workspace {
    pub(super) fn initialize_workspace_storage(&mut self, status: WorkspaceStatus) {
        let message = match status {
            WorkspaceStatus::Ready => return,
            WorkspaceStatus::Recovered => key::WORKSPACE_LAYOUT_RECOVERED,
            WorkspaceStatus::Unavailable => {
                self.layout_writer.state = State::Unavailable;
                key::WORKSPACE_LAYOUT_UNAVAILABLE
            }
        };
        self.notices.report(NoticeSource::Workspace, message.into());
    }

    pub(super) fn flush_pending_workspace(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.layout_writer.begin() {
            return false;
        }
        let paths = self.paths.clone();
        let local = self.local.clone();
        let write = cx
            .background_executor()
            .spawn(async move { paths.save_workspace(&local) });
        cx.spawn(async move |this, cx| {
            let result = write.await;
            let _ = this.update(cx, |this, cx| {
                this.layout_writer.complete(result.is_ok());
                if let Err(error) = result {
                    this.notices.report(
                        NoticeSource::Layout,
                        rustterm::msg!(
                            key::WORKSPACE_LAYOUT_SAVE_FAILED,
                            error = Message::from_error(error)
                        ),
                    );
                    cx.notify();
                } else {
                    this.notices.resolve(NoticeSource::Layout);
                }
                // A resize can mark the layout dirty before the capture timer fires.
                if matches!(this.layout_writer.state, State::Dirty) {
                    this.capture_workspace(cx);
                    this.flush_pending_workspace(cx);
                }
            });
        })
        .detach();
        true
    }

    pub(super) fn mark_workspace_dirty(&mut self, cx: &mut Context<Self>) {
        self.layout_writer.mark_dirty();
        self.schedule_workspace_persistence(cx);
    }

    pub(super) fn persist_workspace(&mut self, cx: &mut Context<Self>) {
        self.capture_workspace(cx);
        // Explicit saves retry a failed snapshot. Routine repaints must not
        // keep retrying a disk error when the workspace has not changed.
        if self.layout_writer.failed() {
            self.layout_writer.mark_dirty();
        }
        if matches!(self.layout_writer.state, State::Dirty) {
            self.schedule_workspace_persistence(cx);
        }
    }

    pub(super) fn schedule_workspace_persistence(&mut self, cx: &mut Context<Self>) {
        if self.layout_writer.timer.is_some()
            || self.closing
            || matches!(self.layout_writer.state, State::Unavailable)
        {
            return;
        }
        // Child views can repaint at video rates. Coalesce snapshot construction
        // as well as disk writes, while capturing the latest state when due.
        self.layout_writer.timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(1)).await;
            let _ = this.update(cx, |this, cx| {
                this.layout_writer.timer = None;
                if !this.closing {
                    this.capture_workspace(cx);
                    this.flush_pending_workspace(cx);
                }
            });
        }));
    }

    pub(super) fn capture_workspace(&mut self, cx: &mut Context<Self>) {
        if self.lock_screen.locked
            || self.closing
            || matches!(self.layout_writer.state, State::Unavailable)
        {
            return;
        }
        let snapshot = self.workspace_for_profiles(&self.config.profiles, cx);
        if snapshot != self.local.snapshot && snapshot.validate().is_ok() {
            self.local.snapshot = snapshot;
            self.layout_writer.mark_dirty();
        }
    }
}
