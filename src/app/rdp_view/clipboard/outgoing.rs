//! A format acknowledgement, a paste keystroke and a remote range read are
//! separate events. Neither the clipboard nor the transport confirms insertion.
use super::{ClipboardState, Feedback, Origin};
use crate::app::{
    file_transfer::format_bytes,
    pane::PaneEvent,
    rdp_view::RdpView,
    transfer::{Activity, Source},
};
use gpui::{Context, Task};
use rustterm::{
    i18n::{messages as key, tr},
    rdp::RdpFileStage,
};
use std::time::Duration;

#[derive(Default)]
pub(super) enum Upload {
    #[default]
    Passive,
    Offered,
    Waiting {
        _timer: Task<()>,
    },
    Serving {
        files: usize,
        bytes_sent: u64,
        linger: Option<Task<()>>,
    },
}

impl ClipboardState {
    fn upload_mut(&mut self) -> Option<&mut Upload> {
        match &mut self.origin {
            Origin::Files { upload, .. } => Some(upload),
            _ => None,
        }
    }

    pub(super) fn clear_read_feedback(&mut self) {
        if matches!(
            self.feedback,
            Some(Feedback::WaitingForRead | Feedback::NoFileRead)
        ) {
            self.feedback = None;
        }
    }

    pub(in crate::app::rdp_view) fn active_upload(&self) -> Option<Source> {
        // An idle stream keeps its counter visible briefly after the last read.
        matches!(
            self.origin,
            Origin::Files {
                upload: Upload::Serving { linger: None, .. },
                ..
            }
        )
        .then_some(Source::RdpSend(self.revision))
    }

    pub(in crate::app::rdp_view) fn upload_activity(&self) -> Option<Activity> {
        let Origin::Files {
            upload: Upload::Serving {
                files, bytes_sent, ..
            },
            ..
        } = &self.origin
        else {
            return None;
        };
        // The same range may be requested repeatedly. Count bytes written, not a percentage.
        let metric = (*bytes_sent > 0).then(|| format_bytes(*bytes_sent));
        let detail = match &metric {
            Some(size) => rustterm::trf!(
                key::RDP_SENT_FILE_COUNT,
                files = *files,
                size = size.clone()
            ),
            None => tr(key::RDP_CLIPBOARD_READING_FILE).to_owned(),
        };
        Some(Activity {
            source: Source::RdpSend(self.revision),
            count: 1,
            failed: 0,
            detail,
            metric,
        })
    }
}

impl RdpView {
    pub(in crate::app::rdp_view) fn update_file_upload(
        &mut self,
        offer_id: u64,
        files: usize,
        bytes_sent: u64,
        stage: RdpFileStage,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.window_state.is_locked() || self.clipboard.revision() != offer_id {
            return false;
        }
        let Some(upload) = self.clipboard.upload_mut() else {
            return false;
        };
        *upload = match stage {
            RdpFileStage::Offered { expects_read: true } => Upload::Offered,
            RdpFileStage::Offered {
                expects_read: false,
            } => Upload::Passive,
            RdpFileStage::Released => {
                self.clipboard.clear_files();
                return true;
            }
            RdpFileStage::Reading | RdpFileStage::Idle => {
                // Keep the last count briefly between consecutive requests. Only
                // the worker can declare the stream idle. The offer remains valid.
                let linger = (stage == RdpFileStage::Idle).then(|| {
                    cx.spawn(async move |this, cx| {
                        cx.background_executor()
                            .timer(Duration::from_millis(1200))
                            .await;
                        let _ = this.update(cx, |view, cx| {
                            if view.clipboard.revision() == offer_id
                                && let Some(
                                    upload @ Upload::Serving {
                                        linger: Some(_), ..
                                    },
                                ) = view.clipboard.upload_mut()
                            {
                                *upload = Upload::Passive;
                                cx.emit(PaneEvent::Activity);
                                cx.notify();
                            }
                        });
                    })
                });
                Upload::Serving {
                    files,
                    bytes_sent,
                    linger,
                }
            }
        };
        self.clipboard.clear_read_feedback();
        true
    }

    pub(in crate::app::rdp_view) fn wait_for_remote_file_read(&mut self, cx: &mut Context<Self>) {
        let revision = self.clipboard.revision();
        let Some(upload @ (Upload::Offered | Upload::Waiting { .. })) = self.clipboard.upload_mut()
        else {
            return;
        };
        // Dropping or replacing this offer cancels its own timer. No timeout
        // here cancels the transfer, retries a shortcut, or changes the wire.
        *upload = Upload::Waiting {
            _timer: cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(350))
                    .await;
                let shown = this.update(cx, |view, cx| {
                    if view.clipboard.revision() != revision
                        || !view.clipboard.files_ready()
                        || view.clipboard.visible_feedback().is_some()
                    {
                        return false;
                    }
                    view.clipboard.feedback = Some(Feedback::WaitingForRead);
                    cx.emit(PaneEvent::Activity);
                    cx.notify();
                    true
                });
                if !matches!(shown, Ok(true)) {
                    return;
                }
                cx.background_executor().timer(Duration::from_secs(3)).await;
                let _ = this.update(cx, |view, cx| {
                    if view.clipboard.revision() == revision
                        && matches!(view.clipboard.feedback, Some(Feedback::WaitingForRead))
                    {
                        view.clipboard.feedback = Some(Feedback::NoFileRead);
                        cx.emit(PaneEvent::Activity);
                        cx.notify();
                    }
                });
            }),
        };
        self.clipboard.clear_read_feedback();
    }
}
