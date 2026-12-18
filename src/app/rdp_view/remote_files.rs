use super::clipboard::{NativeCopy, NativeTarget};
use super::file_clipboard::export::{Export, ExportError};
use super::*;
use rustterm::i18n::messages as i18n_key;
use std::path::PathBuf;
use tempfile::TempDir;

pub(super) struct ContentPublication {
    cancel: tokio_util::sync::CancellationToken,
    _task: Task<()>,
}
impl Drop for ContentPublication {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

pub(super) struct Transfer {
    pub offer_id: u64,
    pub files: usize,
    pub received: u64,
    pub total: u64,
    stage: Stage,
    export: Option<Arc<Export>>,
    task: Option<Task<()>>,
    ownership: Option<Task<()>>,
}

enum Stage {
    Pending,
    PublishingPaths,
    Local,
    #[cfg(any(windows, test))]
    Virtual(watch::Receiver<usize>),
}

impl Transfer {
    pub(super) fn ready(&self) -> bool {
        match &self.stage {
            Stage::Local => true,
            #[cfg(any(windows, test))]
            Stage::Virtual(readers) => *readers.borrow() == 0,
            Stage::Pending | Stage::PublishingPaths => false,
        }
    }

    pub(super) fn needs_remote_source(&self) -> bool {
        !matches!(self.stage, Stage::Local)
    }

    pub(super) fn active(&self) -> bool {
        // On Windows, publishing the OLE offer alone does not fetch the contents.
        !(self.ready() || cfg!(windows) && matches!(self.stage, Stage::Pending))
    }

    #[cfg(any(windows, test))]
    pub(super) fn mark_virtual(&mut self, readers: watch::Receiver<usize>) {
        self.received = 0;
        self.stage = Stage::Virtual(readers);
    }

    pub fn text(&self) -> String {
        if self.ready() {
            rustterm::trf!(i18n_key::RDP_RECEIVED_FILE_COUNT, files = self.files)
        } else if cfg!(windows) {
            tr(i18n_key::RDP_CLIPBOARD_LOCAL_READING).to_owned()
        } else {
            rustterm::trf!(
                i18n_key::RDP_RECEIVING_FILE_COUNT,
                files = self.files,
                received = crate::app::file_transfer::format_bytes(self.received),
                total = crate::app::file_transfer::format_bytes(self.total)
            )
        }
    }
}

impl Drop for Transfer {
    fn drop(&mut self) {
        if self.needs_remote_source()
            && !matches!(self.stage, Stage::PublishingPaths)
            && let Some(export) = &self.export
        {
            export.cancel();
        }
    }
}

// URI selections have no destination-copy completion event. Retain published
// sources until application exit so changing the clipboard or closing a pane
// cannot delete a source while a file manager is still copying it.
#[derive(Default)]
struct FileClipboard {
    current: Option<Arc<Export>>,
    sources: Vec<Arc<TempDir>>,
}
impl gpui::Global for FileClipboard {}

impl RdpView {
    pub(in crate::app) fn transfer_activity(&self) -> Option<crate::app::transfer::Activity> {
        use crate::app::transfer::{Activity, Source, progress};
        if self.closed || self.state != State::Connected {
            return None;
        }
        if let Some(clipboard::Feedback::FileFailed { offer_id, message }) =
            &self.clipboard.feedback
        {
            return Some(Activity {
                source: Source::RdpReceive(*offer_id),
                count: 1,
                failed: 1,
                detail: message.render(),
                metric: None,
            });
        }
        if let Some(transfer) = &self.incoming_files {
            // A published virtual file is a clipboard offer, not a background download.
            if !transfer.active() {
                return None;
            }
            return Some(Activity {
                source: Source::RdpReceive(transfer.offer_id),
                count: 1,
                failed: 0,
                detail: transfer.text(),
                metric: (transfer.received > 0)
                    .then(|| progress(transfer.received, Some(transfer.total))),
            });
        }
        self.clipboard.upload_activity()
    }

    pub(super) fn refresh_clipboard_ownership(&self, cx: &App) {
        if cx.has_global::<FileClipboard>()
            && let Some(export) = &cx.global::<FileClipboard>().current
        {
            // Recheck native ownership at paste time, including changes whose
            // clipboard notification has not yet reached the message thread.
            export.is_current();
        }
    }

    pub(super) fn cancel_remote_file_receive(&mut self, cx: &mut Context<Self>) {
        self.file_export_snapshot = None;
        self.content_publication = None;
        if let Some(transfer) = self.incoming_files.take()
            && transfer.needs_remote_source()
        {
            if let Some(export) = &transfer.export {
                export.cancel();
            }
            self.send(
                RdpCommand::CancelReceiveFiles {
                    offer_id: transfer.offer_id,
                },
                cx,
            );
        }
    }

    pub(super) fn publish_remote_content(
        &mut self,
        revision: u64,
        NativeCopy { target, content }: NativeCopy,
        cx: &mut Context<Self>,
    ) {
        if self.window_state.is_locked()
            || revision != self.clipboard.revision()
            || !self.config.clipboard
            || self.closed
            || self.state != State::Connected
        {
            return;
        }
        let Some(snapshot) = self.file_export_snapshot.take() else {
            return;
        };
        self.clipboard.operation = Some(clipboard::Operation::Receive(
            if content.png.is_some() || content.dib.is_some() {
                clipboard::ContentKind::Image
            } else {
                clipboard::ContentKind::Text
            },
        ));
        match target {
            NativeTarget::Host => self.clipboard.cancel_export(),
            NativeTarget::Auxiliary => self.clipboard.guard_auxiliary_text(),
            NativeTarget::WaylandText => {
                // A menu copy can reuse cached text without a new remote offer.
                if !self.clipboard.has_export() {
                    self.clipboard.capture_cached_text(self.read_clipboard(cx));
                }
            }
        }
        self.content_publication = None;
        if !cx.has_global::<FileClipboard>() {
            cx.set_global(FileClipboard::default());
        }
        let cancel = tokio_util::sync::CancellationToken::new();
        let worker_cancel = cancel.clone();
        let text = content.text.clone();
        let event_window = self.event_window.clone();
        let task = cx.spawn(async move |this, cx| {
            let snapshot = snapshot.await;
            // Only an unavailable observer may fall back to GPUI. Never retry a
            // lost ownership claim over a newer selection.
            if target == NativeTarget::WaylandText
                && matches!(
                    snapshot,
                    Err(ExportError::Unavailable | ExportError::Failed)
                )
            {
                let _ = event_window.get().update(cx, |_, window, cx| {
                    this.update(cx, |this, cx| {
                        if this.clipboard.revision() != revision {
                            return;
                        }
                        this.content_publication = None;
                        if this.sync_remote_clipboard(window, cx) {
                            cx.emit(PaneEvent::Activity);
                            cx.notify();
                        }
                    })
                });
                return;
            }
            let result = cx
                .background_executor()
                .spawn(async move {
                    let formats = file_clipboard::export::prepare_content(&content)?;
                    if worker_cancel.is_cancelled() {
                        return Err(ExportError::Changed);
                    }
                    let export = Arc::new(Export::begin(snapshot?)?);
                    if worker_cancel.is_cancelled() {
                        export.cancel();
                        return Err(ExportError::Changed);
                    }
                    export.publish_content(formats, worker_cancel.clone())?;
                    if worker_cancel.is_cancelled() {
                        export.cancel();
                        return Err(ExportError::Changed);
                    }
                    Ok(export)
                })
                .await;
            if let Ok(export) = &result {
                let current = export.clone();
                let _ = cx.update(|cx| {
                    if current.is_current() {
                        cx.global_mut::<FileClipboard>().current = Some(current);
                    }
                });
            }
            let _ = this.update(cx, |this, cx| {
                if revision != this.clipboard.revision()
                    || this.window_state.is_locked()
                    || this.closed
                {
                    return;
                }
                if target != NativeTarget::Host {
                    this.clipboard.cancel_export();
                }
                match result {
                    Ok(export) if export.is_current() => {
                        this.clipboard.remote_content(export.cancellation(), text);
                        this.clipboard.feedback = None;
                        this.window_state
                            .record("rdp-clipboard-content-received", this.index);
                    }
                    Err(ExportError::Changed) => {}
                    Err(ExportError::Unavailable | ExportError::Failed)
                        if target == NativeTarget::Auxiliary =>
                    {
                        this.clipboard.feedback = Some(clipboard::Feedback::Message(
                            i18n_key::RDP_AUXILIARY_CLIPBOARD_UNAVAILABLE,
                        ));
                    }
                    _ => {
                        this.clipboard.feedback = Some(clipboard::Feedback::Rejected(
                            rustterm::rdp::RdpError::ClipboardUnavailable,
                        ))
                    }
                }
                cx.emit(PaneEvent::Activity);
                cx.notify();
            });
        });
        self.content_publication = Some(ContentPublication {
            cancel,
            _task: task,
        });
    }

    pub(super) fn receive_remote_files(
        &mut self,
        revision: u64,
        offer_id: u64,
        files: Arc<[rustrdp::ClipboardFile]>,
        total: u64,
        reader: rustterm::rdp::RdpRemoteFileReader,
        cx: &mut Context<Self>,
    ) {
        if self.window_state.is_locked()
            || revision != self.clipboard.revision()
            || !self.config.clipboard
            || !self.config.clipboard_files
            || !self.clipboard.accepts_remote_data()
            || !RdpConfig::CAN_RECEIVE_CLIPBOARD_FILES
            || self.closed
            || self.state != State::Connected
        {
            self.send(RdpCommand::CancelReceiveFiles { offer_id }, cx);
            return;
        }
        let Some(snapshot) = self.file_export_snapshot.take() else {
            self.send(RdpCommand::CancelReceiveFiles { offer_id }, cx);
            return;
        };
        // Eligibility was captured while the remote copy was active. The native
        // snapshot guards all later local copies, even after Alt-Tab when GPUI
        // cannot reliably read a Wayland selection's text.
        self.clipboard.cancel_export();
        self.incoming_files = Some(Transfer {
            offer_id,
            files: files.len(),
            received: 0,
            total,
            stage: Stage::Pending,
            export: None,
            task: None,
            ownership: None,
        });
        self.clipboard.feedback = None;
        #[cfg(not(windows))]
        drop(reader);
        let task = cx.spawn(async move |this, cx| {
            let result = match snapshot.await {
                Ok(snapshot) => {
                    cx.background_executor()
                        .spawn(async move { Export::begin(snapshot).map(Arc::new) })
                        .await
                }
                Err(error) => Err(error),
            };
            let _ = this.update(cx, |this, cx| {
                if this.window_state.is_locked()
                    || this
                        .incoming_files
                        .as_ref()
                        .is_none_or(|transfer| transfer.offer_id != offer_id)
                    || this.clipboard.revision() != revision
                    || this.closed
                {
                    return;
                }
                let export = match result {
                    Ok(export) if export.is_current() => export,
                    result => {
                        this.remote_file_error(
                            offer_id,
                            result.err().unwrap_or(ExportError::Changed),
                            cx,
                        );
                        return;
                    }
                };
                let cancelled = export.cancellation();
                let ownership = cx.spawn(async move |this, cx| {
                    cancelled.cancelled().await;
                    let _ = this.update(cx, |this, cx| {
                        if this
                            .incoming_files
                            .as_ref()
                            .is_some_and(|transfer| transfer.offer_id == offer_id)
                        {
                            let pending = this
                                .incoming_files
                                .as_ref()
                                .is_some_and(|transfer| !transfer.ready());
                            this.cancel_remote_file_receive(cx);
                            if pending {
                                this.notice = Some(
                                    i18n_key::RDP_THE_LOCAL_CLIPBOARD_CHANGED_COPY_THE_REMOTE_FILES_AGAIN,
                                );
                            }
                            cx.emit(PaneEvent::Activity);
                            cx.notify();
                        }
                    });
                });
                if let Some(transfer) = &mut this.incoming_files {
                    transfer.export = Some(export.clone());
                    transfer.ownership = Some(ownership);
                }
                #[cfg(windows)]
                this.publish_virtual_files(offer_id, export, files, reader, cx);
                #[cfg(not(windows))]
                this.send(RdpCommand::ReceiveFiles { offer_id }, cx);
                cx.emit(PaneEvent::Activity);
                cx.notify();
            });
        });
        if let Some(transfer) = &mut self.incoming_files {
            transfer.task = Some(task);
        }
    }

    #[cfg(windows)]
    fn publish_virtual_files(
        &mut self,
        offer_id: u64,
        export: Arc<Export>,
        files: Arc<[rustrdp::ClipboardFile]>,
        reader: rustterm::rdp::RdpRemoteFileReader,
        cx: &mut Context<Self>,
    ) {
        let publisher = export.clone();
        let cancelled = export.cancellation();
        let executor = cx.background_executor().clone();
        let publication = cx.background_executor().spawn(async move {
            publisher.publish_virtual_files(files, move |index, offset, length| {
                executor.block(async {
                    tokio::select! {
                        biased;
                        _ = cancelled.cancelled() => Err(ExportError::Changed),
                        result = reader.read(index, offset, length) => result.map_err(|error| match error {
                            rustterm::rdp::RdpError::FileCancelled => ExportError::Changed,
                            _ => ExportError::Failed,
                        }),
                    }
                })
            })
        });
        let task = cx.spawn(async move |this, cx| {
            let result = publication.await;
            let readers = this.update(cx, |this, cx| {
                let transfer = this
                    .incoming_files
                    .as_mut()
                    .filter(|t| t.offer_id == offer_id)?;
                match result {
                    Ok(readers) if export.is_current() => {
                        transfer.mark_virtual(readers.clone());
                        this.clipboard.remote_files(export.cancellation());
                        cx.default_global::<FileClipboard>().current = Some(export);
                        cx.emit(PaneEvent::Activity);
                        cx.notify();
                        return Some(readers);
                    }
                    result => this.remote_file_error(
                        offer_id,
                        result.err().unwrap_or(ExportError::Changed),
                        cx,
                    ),
                }
                None
            });
            let Ok(Some(mut readers)) = readers else {
                return;
            };
            // This task belongs to the offer and is dropped with it.
            while readers.changed().await.is_ok() {
                if this
                    .update(cx, |_, cx| {
                        cx.emit(PaneEvent::Activity);
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        });
        if let Some(transfer) = &mut self.incoming_files {
            transfer.task = Some(task);
        }
    }

    pub(super) fn publish_remote_files(
        &mut self,
        offer_id: u64,
        directory: Arc<TempDir>,
        paths: Vec<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        if self.window_state.is_locked() {
            self.cancel_remote_file_receive(cx);
            return;
        }
        let Some(transfer) = self
            .incoming_files
            .as_mut()
            .filter(|transfer| transfer.offer_id == offer_id)
        else {
            return;
        };
        let Some(export) = transfer.export.clone().filter(|export| export.is_current()) else {
            self.remote_file_error(offer_id, ExportError::Changed, cx);
            return;
        };
        transfer.received = transfer.total;
        transfer.stage = Stage::PublishingPaths;
        transfer.task = None;
        if !cx.has_global::<FileClipboard>() {
            cx.set_global(FileClipboard::default());
        }
        let publishing = export.clone();
        let retained = directory.clone();
        let pending = cx
            .background_executor()
            .spawn(async move { publishing.publish(directory, paths) });
        cx.spawn(async move |this, cx| {
            let result = pending.await;
            // Clipboard lifetime belongs to the application, independently of
            // the initiating pane's lifetime or its connection state.
            if result.is_ok() {
                let current = export.clone();
                let _ = cx.update(|cx| {
                    // A successful native publication may already have handed
                    // the URI to a file manager, even if ownership changed or
                    // the originating pane closed before this callback ran.
                    cx.global_mut::<FileClipboard>().sources.push(retained);
                    if current.is_current() {
                        cx.global_mut::<FileClipboard>().current = Some(current);
                    }
                });
            } else {
                cx.background_executor()
                    .spawn(async move { drop(retained) })
                    .detach();
            }
            let _ = this.update(cx, |this, cx| {
                let Some(transfer) = this
                    .incoming_files
                    .as_mut()
                    .filter(|transfer| transfer.offer_id == offer_id)
                else {
                    return;
                };
                match result {
                    Ok(()) if export.is_current() => {
                        transfer.stage = Stage::Local;
                        this.clipboard.remote_files(export.cancellation());
                    }
                    result => this.remote_file_error(
                        offer_id,
                        result.err().unwrap_or(ExportError::Changed),
                        cx,
                    ),
                }
                cx.emit(PaneEvent::Activity);
                cx.notify();
            });
        })
        .detach();
    }

    fn remote_file_error(&mut self, offer_id: u64, error: ExportError, cx: &mut Context<Self>) {
        if self
            .incoming_files
            .as_ref()
            .is_some_and(|transfer| transfer.offer_id == offer_id)
        {
            self.cancel_remote_file_receive(cx);
            self.clipboard.feedback = Some(clipboard::Feedback::FileFailed {
                offer_id,
                message: Message::new(error.message()),
            });
            cx.emit(PaneEvent::Activity);
            cx.notify();
        }
    }
}
