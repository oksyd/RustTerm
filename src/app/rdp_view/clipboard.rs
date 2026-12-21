mod outgoing;

use rustterm::i18n::messages as i18n_key;
use rustterm::{
    i18n::tr,
    rdp::{RdpClipboardEvent, RdpError, RdpPasteShortcut},
};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

pub(super) type ClipboardRead = Result<Option<String>, &'static str>;

// GPUI normalizes CRLF when reading Wayland text. Offer the same text so
// reading our own selection back still identifies it as a remote copy.
fn host_text(text: String) -> String {
    #[cfg(target_os = "linux")]
    if text.contains("\r\n") {
        return text.replace("\r\n", "\n");
    }
    text
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum NativeTarget {
    Host,
    Auxiliary,
    WaylandText,
}

pub(super) struct NativeCopy {
    pub(super) target: NativeTarget,
    pub(super) content: Arc<rustrdp::ClipboardContent>,
}

#[derive(PartialEq, Eq)]
pub(super) enum PasteSource {
    Sequence(u32),
    Text(String),
    SelectedFiles(Option<u32>),
}

impl PasteSource {
    pub(super) fn capture_text(
        sequence: Option<u32>,
        files: bool,
        local: &ClipboardRead,
    ) -> Option<Self> {
        match sequence {
            Some(0) => None,
            Some(number) => super::file_clipboard::native_text_available(files)
                .then_some(Self::Sequence(number)),
            None => local.as_ref().ok()?.clone().map(Self::Text),
        }
    }
}

pub(super) struct PendingPaste {
    pub(super) source: PasteSource,
    pub(super) application: Option<u32>,
    pub(super) input: CancellationToken,
    pub(super) shortcuts: Vec<RdpPasteShortcut>,
}

#[derive(Default)]
enum Origin {
    #[default]
    Unobserved,
    Local,
    Remote {
        local: ClipboardRead,
        sequence: Option<u32>,
    },
    RemoteFiles(CancellationToken),
    RemoteContent {
        ownership: CancellationToken,
        text: Option<String>,
    },
    Files {
        selected: Option<ClipboardRead>,
        sequence: Option<u32>,
        ready: bool,
        upload: outgoing::Upload,
    },
}

pub(super) enum Feedback {
    ReadingFiles,
    Waiting,
    WaitingForRead,
    NoFileRead,
    Requesting,
    RemoteEmpty,
    Message(&'static str),
    Rejected(RdpError),
    FileFailed {
        offer_id: u64,
        message: rustterm::i18n::Message,
    },
}

impl Feedback {
    pub(super) fn text(&self) -> String {
        let message = match self {
            Self::ReadingFiles => i18n_key::RDP_READING_FILES_FROM_THE_LOCAL_CLIPBOARD,
            Self::Waiting => i18n_key::RDP_WAITING_FOR_REMOTE_CLIPBOARD_CONFIRMATION,
            Self::WaitingForRead => i18n_key::RDP_CLIPBOARD_WAITING_FOR_FILE_READ,
            Self::NoFileRead => i18n_key::RDP_CLIPBOARD_NO_FILE_REQUEST,
            Self::Requesting => i18n_key::RDP_FETCHING_REMOTE_CLIPBOARD,
            Self::RemoteEmpty => i18n_key::RDP_CLIPBOARD_UNAVAILABLE_DETAIL,
            Self::Message(message) => message,
            Self::Rejected(error) => return error.to_string(),
            Self::FileFailed { message, .. } => return message.render(),
        };
        tr(message).to_owned()
    }

    fn remote_request(&self) -> bool {
        matches!(self, Self::Requesting | Self::RemoteEmpty)
    }
}

#[derive(Clone, Copy)]
pub(super) enum ContentKind {
    Unknown,
    Text,
    Image,
    Files,
}

#[derive(Clone, Copy)]
pub(super) enum Operation {
    Send(ContentKind),
    Receive(ContentKind),
}

#[derive(Default)]
pub(super) struct ClipboardState {
    revision: u64,
    // One picker can be open per window. Its result belongs to this session
    // only until another local operation or a new remote format list arrives.
    pub(super) accepts_file_selection: bool,
    pub(super) operation: Option<Operation>,
    origin: Origin,
    pub(super) remote: Option<String>,
    pub(super) remote_content: Option<Arc<rustrdp::ClipboardContent>>,
    pub(super) feedback: Option<Feedback>,
    pub(super) pending_paste: Option<PendingPaste>,
    remote_offer_seen: bool,
    export: Option<Export>,
}

struct Export {
    local: ClipboardRead,
    sequence: Option<u32>,
    auxiliary_text: bool,
    stage: ExportStage,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ExportStage {
    AwaitingOffer,
    // A menu request can receive data directly from the current format list.
    Requested,
    AwaitingData,
    Ready,
}

impl ExportStage {
    fn awaits_offer(self) -> bool {
        matches!(self, Self::AwaitingOffer | Self::Requested)
    }

    fn accepts_data(self) -> bool {
        matches!(self, Self::AwaitingData | Self::Requested)
    }
}

impl ClipboardState {
    pub(super) fn accept_read_sequence(
        &mut self,
        observed: Option<u32>,
        current: Option<u32>,
    ) -> bool {
        if observed != current {
            return false;
        }
        // Delayed rendering can advance the sequence inside the native reader's
        // clipboard lock. Its final sequence still identifies this selection.
        if let Some(number) = observed.filter(|number| *number != 0)
            && let Some(PendingPaste {
                source: PasteSource::Sequence(sequence),
                ..
            }) = &mut self.pending_paste
        {
            *sequence = number;
        }
        true
    }

    fn visible_feedback(&self) -> Option<&Feedback> {
        let feedback = self.feedback.as_ref()?;
        if matches!(feedback, Feedback::Message(key) if matches!(*key,
            i18n_key::RDP_REMOTE_CLIPBOARD_CONFIRMED_PRESS_CTRL_V_IN_THE_REMOTE_DESKTOP
            | i18n_key::RDP_PASTE_SHORTCUT_SENT_TO_THE_REMOTE_DESKTOP
            | i18n_key::RDP_REMOTE_TEXT_COPIED_TO_THE_LOCAL_CLIPBOARD))
        {
            return None;
        }
        Some(feedback)
    }

    pub(super) fn feedback_text(&self) -> Option<String> {
        let feedback = self.visible_feedback()?;
        let Some(operation) = self.operation else {
            return Some(feedback.text());
        };
        let (direction, kind) = match operation {
            Operation::Send(kind) => (i18n_key::RDP_CLIPBOARD_SEND_DIRECTION, kind),
            Operation::Receive(kind) => (i18n_key::RDP_CLIPBOARD_RECEIVE_DIRECTION, kind),
        };
        let kind = match kind {
            ContentKind::Unknown => i18n_key::RDP_CLIPBOARD_CONTENT,
            ContentKind::Text => i18n_key::RDP_CLIPBOARD_TEXT,
            ContentKind::Image => i18n_key::RDP_CLIPBOARD_IMAGE,
            ContentKind::Files => i18n_key::RDP_CLIPBOARD_FILES,
        };
        Some(format!(
            "{} · {} · {}",
            tr(direction),
            tr(kind),
            feedback.text()
        ))
    }

    pub(super) fn revision(&self) -> u64 {
        self.revision
    }

    pub(super) fn begin(&mut self) -> u64 {
        self.pending_paste = None;
        self.accepts_file_selection = false;
        self.clear_files();
        self.revision = self.revision.wrapping_add(1);
        self.feedback = None;
        self.operation = None;
        self.export = None;
        self.revision
    }

    pub(super) fn publish(&mut self) {
        self.operation
            .get_or_insert(Operation::Send(ContentKind::Text));
        self.origin = Origin::Local;
        self.feedback = Some(Feedback::Waiting);
    }

    pub(super) fn observe_native_copy(&mut self, sequence: Option<u32>) {
        if sequence.is_some()
            && matches!(&self.origin,
            Origin::Remote { sequence: previous, .. } | Origin::Files { sequence: previous, .. }
                if *previous == sequence)
        {
            return; // No new local copy since the remote gesture or file selection.
        }
        if matches!(&self.origin, Origin::RemoteFiles(ownership) | Origin::RemoteContent { ownership, .. } if !ownership.is_cancelled())
        {
            return; // Our own native export still belongs to the remote copy.
        }
        // Files and images can both have no text. A newer host copy supersedes
        // the earlier remote selection even when the text snapshot is identical.
        self.clear_files();
        self.origin = Origin::Local;
        self.export = None;
    }

    pub(super) fn native_text(&self) -> Option<String> {
        match &self.origin {
            Origin::RemoteContent { ownership, text } if !ownership.is_cancelled() => text.clone(),
            _ => None,
        }
    }

    pub(super) fn publish_files(&mut self, selected: Option<ClipboardRead>) {
        self.operation = Some(Operation::Send(ContentKind::Files));
        self.origin = Origin::Files {
            selected,
            sequence: None,
            ready: false,
            upload: outgoing::Upload::default(),
        };
        self.export = None;
        self.feedback = Some(Feedback::Waiting);
    }

    pub(super) fn has_file_offer(&self) -> bool {
        matches!(self.origin, Origin::Files { .. })
    }

    #[cfg(test)]
    pub(super) fn has_selected_files(&self) -> bool {
        matches!(
            self.origin,
            Origin::Files {
                selected: Some(_),
                ..
            }
        )
    }

    pub(super) fn prefers_files(&self, local: &ClipboardRead) -> bool {
        matches!(&self.origin, Origin::Files { selected: Some(snapshot), .. }
            if snapshot.is_ok() && snapshot == local)
    }

    pub(super) fn files_ready(&self) -> bool {
        matches!(self.origin, Origin::Files { ready: true, .. })
    }

    pub(super) fn clear_files(&mut self) {
        if self.has_file_offer() {
            self.origin = Origin::Unobserved;
            if matches!(self.feedback, Some(Feedback::Waiting)) {
                self.feedback = None;
            }
            self.clear_read_feedback();
        }
    }

    pub(super) fn remote_copy(&mut self, local: ClipboardRead) {
        self.origin = Origin::Remote {
            local,
            sequence: None,
        };
    }

    pub(super) fn remember_native_copy(&mut self, sequence: Option<u32>) {
        if let Some(export) = &mut self.export {
            export.sequence = sequence;
        }
        match &mut self.origin {
            Origin::Remote {
                sequence: previous, ..
            }
            | Origin::Files {
                sequence: previous, ..
            } => *previous = sequence,
            _ => {}
        }
    }

    pub(super) fn begin_control(&mut self) {
        // Without a native sequence number, text equality cannot distinguish
        // copying the same text again in another host application.
        if matches!(self.origin, Origin::Remote { sequence: None, .. }) {
            self.origin = Origin::Unobserved;
        }
    }

    pub(super) fn expect_remote_copy(&mut self, local: ClipboardRead) {
        self.operation = Some(Operation::Receive(ContentKind::Unknown));
        self.remote_copy(local.clone());
        self.export = Some(Export {
            local,
            sequence: None,
            auxiliary_text: false,
            stage: ExportStage::AwaitingOffer,
        });
    }

    pub(super) fn remote_offer(&mut self, revision: u64) -> Option<bool> {
        self.remote = None;
        self.remote_content = None;
        let first = !std::mem::replace(&mut self.remote_offer_seen, true);
        if revision != self.revision {
            return None;
        }
        self.pending_paste = None;
        self.accepts_file_selection = false;
        self.clear_files();
        let requested =
            if let Some(export) = self.export.as_mut().filter(|e| e.stage.awaits_offer()) {
                export.stage = ExportStage::AwaitingData;
                true
            } else {
                self.cancel_export();
                false
            };
        Some(!first || requested)
    }

    pub(super) fn has_export(&self) -> bool {
        self.export.is_some()
    }

    pub(super) fn awaiting_copy_offer(&self) -> bool {
        self.export
            .as_ref()
            .is_some_and(|export| export.stage.awaits_offer())
    }

    pub(super) fn accepts_remote_data(&self) -> bool {
        self.export
            .as_ref()
            .is_some_and(|export| export.stage.accepts_data())
    }

    pub(super) fn local_changed_since_copy(&self, local: &ClipboardRead) -> bool {
        self.export.as_ref().is_some_and(|export| {
            matches!((&export.local, local), (Ok(before), Ok(current)) if before != current)
        })
    }

    pub(super) fn export_ready(&self) -> bool {
        self.export
            .as_ref()
            .is_some_and(|export| export.stage == ExportStage::Ready)
    }

    pub(super) fn capture_export(&mut self, local: ClipboardRead, sequence: Option<u32>) {
        // A new format list from the focused desktop already identifies its
        // clipboard as the source even while we are fetching data for the host.
        self.origin = Origin::Remote {
            local: local.clone(),
            sequence,
        };
        self.export = Some(Export {
            local,
            sequence,
            auxiliary_text: false,
            stage: ExportStage::AwaitingData,
        });
    }

    pub(super) fn capture_cached_text(&mut self, local: ClipboardRead) {
        self.capture_export(local, None);
        self.data_received();
    }

    pub(super) fn request_export(&mut self, local: ClipboardRead, sequence: Option<u32>) {
        self.export = Some(Export {
            local,
            sequence,
            auxiliary_text: false,
            stage: ExportStage::Requested,
        });
        self.operation = Some(Operation::Receive(ContentKind::Unknown));
        self.feedback = Some(Feedback::Requesting);
    }

    pub(super) fn cancel_export(&mut self) {
        self.export = None;
        if matches!(self.feedback, Some(Feedback::Requesting)) {
            self.feedback = None;
        }
    }

    pub(super) fn export_sequence(&self) -> Option<u32> {
        self.export.as_ref()?.sequence
    }

    pub(super) fn guard_auxiliary_text(&mut self) {
        if let Some(export) = &mut self.export {
            export.auxiliary_text = true;
        }
    }

    pub(super) fn auxiliary_text_guarded(&self) -> bool {
        self.export
            .as_ref()
            .is_some_and(|export| export.auxiliary_text)
    }

    pub(super) fn prefers_bridged_remote(&self) -> bool {
        match &self.origin {
            Origin::Remote { .. } => self.has_export(),
            Origin::RemoteContent { ownership, .. } | Origin::RemoteFiles(ownership) => {
                !ownership.is_cancelled()
            }
            _ => false,
        }
    }

    pub(super) fn native_copy(
        &self,
        sequence: Option<u32>,
        auxiliary: bool,
        compositor: &str,
    ) -> Option<NativeCopy> {
        let target = if auxiliary || self.auxiliary_text_guarded() {
            NativeTarget::Auxiliary
        } else if sequence.is_some() || self.remote_content.is_some() {
            NativeTarget::Host
        } else if compositor == "Wayland" {
            // GPUI uses the last keypress serial, which can predate another
            // app's copy when the remote copy came from a mouse click.
            NativeTarget::WaylandText
        } else {
            return None;
        };
        let content = match &self.remote_content {
            Some(content) => content.clone(),
            None => Arc::new(rustrdp::ClipboardContent {
                text: Some(self.remote.clone()?),
                ..Default::default()
            }),
        };
        Some(NativeCopy { target, content })
    }

    pub(super) fn take_export(
        &mut self,
        local: &ClipboardRead,
        sequence: Option<u32>,
    ) -> Option<String> {
        if !self.export_ready() || self.remote_content.is_some() {
            return None;
        }
        let export = self.export.take()?;
        (export.local.is_ok() && &export.local == local && export.sequence == sequence)
            .then(|| self.remote.clone())
            .flatten()
    }

    pub(super) fn remote_content(&mut self, ownership: CancellationToken, text: Option<String>) {
        self.origin = Origin::RemoteContent { ownership, text };
    }

    pub(super) fn remote_files(&mut self, ownership: CancellationToken) {
        self.origin = Origin::RemoteFiles(ownership);
    }

    pub(super) fn owns_remote_files(&self) -> bool {
        matches!(&self.origin, Origin::RemoteFiles(ownership) if !ownership.is_cancelled())
    }

    pub(super) fn prefers_remote(&self, local: &ClipboardRead) -> bool {
        match &self.origin {
            Origin::Remote {
                local: snapshot, ..
            } => snapshot.is_ok() && snapshot == local,
            Origin::RemoteFiles(ownership) => !ownership.is_cancelled() && *local == Ok(None),
            Origin::RemoteContent { ownership, text } => {
                !ownership.is_cancelled() && local.as_ref().is_ok_and(|local| local == text)
            }
            _ => false,
        }
    }

    pub(super) fn receive(&mut self, revision: u64, event: RdpClipboardEvent) -> bool {
        let current = revision == self.revision;
        match event {
            RdpClipboardEvent::Offer => {
                let _ = self.remote_offer(revision);
            }
            RdpClipboardEvent::Text(text) => {
                // Cache events describe the worker's clipboard in FIFO order,
                // even if the user has already begun another local operation.
                self.remote_content = None;
                self.remote = Some(host_text(text));
                if current {
                    self.data_received();
                }
            }
            RdpClipboardEvent::Content(mut content) => {
                content.text = content.text.map(host_text);
                self.remote = content.text.clone();
                self.remote_content = Some(Arc::new(content));
                if current {
                    self.data_received();
                }
            }
            RdpClipboardEvent::Unavailable => {
                self.remote_content = None;
                self.remote = None;
                if current && self.feedback.as_ref().is_some_and(Feedback::remote_request) {
                    if self
                        .export
                        .as_ref()
                        .is_some_and(|e| e.stage == ExportStage::Requested)
                    {
                        self.cancel_export();
                    }
                    self.feedback = Some(Feedback::RemoteEmpty);
                }
            }
            // A range read can fail before the writer reports the paste key.
            // A key receipt says nothing about whether that read succeeded.
            RdpClipboardEvent::PasteSent | RdpClipboardEvent::Published
                if matches!(self.feedback, Some(Feedback::Rejected(_))) =>
            {
                return false;
            }
            event if current => {
                if let Origin::Files { ready, .. } = &mut self.origin {
                    if matches!(
                        event,
                        RdpClipboardEvent::Published | RdpClipboardEvent::PasteSent
                    ) {
                        *ready = true;
                    } else if matches!(event, RdpClipboardEvent::Rejected(_)) {
                        self.clear_files();
                    }
                }
                self.feedback = Some(match event {
                    RdpClipboardEvent::Published => Feedback::Message(
                        i18n_key::RDP_REMOTE_CLIPBOARD_CONFIRMED_PRESS_CTRL_V_IN_THE_REMOTE_DESKTOP,
                    ),
                    RdpClipboardEvent::PasteSent => {
                        Feedback::Message(i18n_key::RDP_PASTE_SHORTCUT_SENT_TO_THE_REMOTE_DESKTOP)
                    }
                    RdpClipboardEvent::PasteCancelled => Feedback::Message(
                        i18n_key::RDP_PASTE_CANCELLED_BECAUSE_FOCUS_OR_INPUT_CHANGED_TRY_AGAIN,
                    ),
                    RdpClipboardEvent::Rejected(error) => {
                        self.cancel_export();
                        Feedback::Rejected(error)
                    }
                    RdpClipboardEvent::Offer
                    | RdpClipboardEvent::Text(_)
                    | RdpClipboardEvent::Content(_)
                    | RdpClipboardEvent::Unavailable => return current,
                });
            }
            _ => {}
        }
        current
    }

    fn data_received(&mut self) {
        if let Some(export) = &mut self.export
            && export.stage.accepts_data()
        {
            export.stage = ExportStage::Ready;
        }
        if self.feedback.as_ref().is_some_and(Feedback::remote_request) {
            self.feedback = self.export_ready().then_some(Feedback::Requesting);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delayed_rendering_keeps_repeat_pastes_with_the_validated_clipboard_read() {
        let mut clipboard = ClipboardState {
            pending_paste: Some(PendingPaste {
                source: PasteSource::Sequence(12),
                application: None,
                input: CancellationToken::new(),
                shortcuts: vec![RdpPasteShortcut::CtrlShiftV],
            }),
            ..Default::default()
        };
        assert!(clipboard.accept_read_sequence(Some(13), Some(13)));
        assert!(!clipboard.accept_read_sequence(Some(13), Some(14)));
        let pending = clipboard.pending_paste.unwrap();
        assert!(matches!(pending.source, PasteSource::Sequence(13)));
        assert_eq!(pending.shortcuts, [RdpPasteShortcut::CtrlShiftV]);
    }
    use rustterm::rdp::RdpEvent;
    use tokio::sync::mpsc;

    #[test]
    fn routine_success_is_quiet_but_failures_keep_the_transfer_direction() {
        let mut clipboard = ClipboardState::default();
        let revision = clipboard.begin();
        clipboard.publish();
        assert!(clipboard.feedback_text().unwrap().contains("→"));
        clipboard.receive(revision, RdpClipboardEvent::Published);
        assert!(clipboard.feedback_text().is_none());
        clipboard.receive(
            revision,
            RdpClipboardEvent::Rejected(RdpError::ClipboardUnavailable),
        );
        assert!(clipboard.feedback_text().unwrap().contains("→"));
        clipboard.feedback = Some(Feedback::Requesting);
        clipboard.operation = Some(Operation::Receive(ContentKind::Unknown));
        assert!(clipboard.feedback_text().unwrap().contains("→"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn wayland_button_copy_offers_plain_markdown_without_a_keyboard_shortcut() {
        let mut clipboard = ClipboardState::default();
        let markdown = "## 中文 👋\n\n    let x = 1;\n";
        let previous = Ok(Some("previous host copy".into()));
        assert_eq!(clipboard.remote_offer(0), Some(false));
        assert_eq!(clipboard.remote_offer(0), Some(true));
        clipboard.capture_export(previous.clone(), None);
        clipboard.receive(0, RdpClipboardEvent::Unavailable);
        clipboard.receive(0, RdpClipboardEvent::Text(markdown.replace('\n', "\r\n")));
        assert!(clipboard.export_ready());
        assert!(clipboard.native_copy(None, false, "X11").is_none());
        let copy = clipboard
            .native_copy(None, false, "Wayland")
            .expect("publish to the desktop clipboard");
        let formats = super::super::file_clipboard::export::prepare_content(&copy.content).unwrap();
        assert!(
            formats
                .iter()
                .any(|(mime, bytes)| *mime == "text/plain;charset=utf-8"
                    && bytes.as_ref() == markdown.as_bytes())
        );
        assert!(clipboard.prefers_remote(&previous));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_text_matches_wayland_readback_without_rewriting_html() {
        let mut clipboard = ClipboardState::default();
        let html = "<pre>one\r\ntwo</pre>";
        clipboard.receive(
            0,
            RdpClipboardEvent::Content(rustrdp::ClipboardContent {
                text: Some("one\r\ntwo\nthree".into()),
                html: Some(html.into()),
                ..Default::default()
            }),
        );
        let copy = clipboard.native_copy(None, false, "Wayland").unwrap();
        assert_eq!(copy.content.html.as_deref(), Some(html));
        clipboard.remote_content(CancellationToken::new(), copy.content.text.clone());
        assert!(clipboard.prefers_remote(&Ok(Some("one\ntwo\nthree".into()))));
        assert!(!clipboard.prefers_remote(&Ok(Some("new host copy".into()))));
    }

    #[test]
    fn auxiliary_copy_uses_its_native_snapshot_and_rechecks_ownership_on_paste() {
        let mut clipboard = ClipboardState::default();
        clipboard.expect_remote_copy(Ok(None));
        clipboard.guard_auxiliary_text();
        assert!(clipboard.prefers_bridged_remote());
        clipboard.remote_offer(0);
        clipboard.receive(0, RdpClipboardEvent::Text("远程文字".into()));
        assert_eq!(
            clipboard
                .native_copy(None, false, "X11")
                .unwrap()
                .content
                .text
                .as_deref(),
            Some("远程文字")
        );
        clipboard.cancel_export();
        assert!(clipboard.native_copy(None, false, "X11").is_none());
        assert!(!clipboard.prefers_bridged_remote());
        let owner = CancellationToken::new();
        clipboard.remote_content(owner.clone(), Some("远程文字".into()));
        assert!(clipboard.prefers_bridged_remote());
        owner.cancel();
        assert!(!clipboard.prefers_bridged_remote());
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "writes the clipboard of a private X11 display"]
    fn auxiliary_plain_text_round_trips_through_the_bridge_and_preserves_a_newer_host_copy() {
        use super::super::file_clipboard::{self, SelectionData, export::*};
        use std::sync::{Arc, atomic::AtomicBool};

        assert!(std::env::var_os("RUSTTERM_TEST_X11_CLIPBOARD").is_some());
        let delayed = Snapshot::capture_at(None).unwrap();
        let mut clipboard = ClipboardState::default();
        clipboard.capture_export(Ok(None), None);
        clipboard.guard_auxiliary_text();
        clipboard.receive(0, RdpClipboardEvent::Text("远程文字".into()));
        let copy = clipboard.native_copy(None, false, "X11").unwrap();
        let formats = prepare_content(&copy.content).unwrap();
        let owner = Export::begin(Snapshot::capture_at(None).unwrap()).unwrap();
        owner
            .publish_content(formats, CancellationToken::new())
            .unwrap();

        let read = || {
            let (Some(SelectionData::Content(content)), _) =
                file_clipboard::read(Arc::new(AtomicBool::new(false)), false, None).unwrap()
            else {
                panic!("expected text")
            };
            content.text.unwrap()
        };
        assert_eq!(read(), "远程文字");
        let content = rustrdp::ClipboardContent {
            text: Some("new local copy".into()),
            ..Default::default()
        };
        let local = Export::begin(Snapshot::capture_at(None).unwrap()).unwrap();
        local
            .publish_content(prepare_content(&content).unwrap(), CancellationToken::new())
            .unwrap();
        let stale = Export::begin(delayed).and_then(|export| {
            export.publish_content(prepare_content(&content)?, CancellationToken::new())
        });
        assert_eq!(stale, Err(ExportError::Changed));
        assert_eq!(read(), "new local copy");
    }

    #[test]
    fn observing_files_we_exported_keeps_paste_on_the_remote_desktop() {
        let mut clipboard = ClipboardState::default();
        let ownership = CancellationToken::new();
        clipboard.remote_files(ownership.clone());
        clipboard.observe_native_copy(Some(15));
        assert!(clipboard.prefers_remote(&Ok(None)));
        ownership.cancel();
        clipboard.observe_native_copy(Some(16));
        assert!(!clipboard.prefers_remote(&Ok(None)));
    }

    #[test]
    fn existing_local_images_do_not_interrupt_remote_copy_or_selected_files() {
        let mut clipboard = ClipboardState::default();
        clipboard.expect_remote_copy(Ok(None));
        clipboard.remember_native_copy(Some(41));
        clipboard.observe_native_copy(Some(41));
        assert!(clipboard.prefers_remote(&Ok(None))); // Ctrl+C then immediate Ctrl+V remotely.
        clipboard.observe_native_copy(Some(42));
        assert!(!clipboard.prefers_remote(&Ok(None))); // A new host copy takes priority.

        clipboard.publish_files(Some(Ok(None)));
        clipboard.remember_native_copy(Some(43));
        clipboard.observe_native_copy(Some(43));
        assert!(clipboard.prefers_files(&Ok(None)));
        clipboard.observe_native_copy(Some(44));
        assert!(!clipboard.prefers_files(&Ok(None)));

        clipboard.remote_content(CancellationToken::new(), Some("image caption".into()));
        clipboard.observe_native_copy(Some(45));
        assert!(clipboard.prefers_remote(&Ok(clipboard.native_text())));
    }

    #[test]
    fn copying_a_local_image_supersedes_remote_and_selected_file_offers() {
        let mut clipboard = ClipboardState::default();
        clipboard.expect_remote_copy(Ok(None));
        assert!(clipboard.prefers_remote(&Ok(None)));
        clipboard.observe_native_copy(None);
        assert!(!clipboard.prefers_remote(&Ok(None)));
        assert!(!clipboard.has_export());

        clipboard.publish_files(Some(Ok(None)));
        assert!(clipboard.prefers_files(&Ok(None)));
        clipboard.observe_native_copy(None);
        assert!(!clipboard.prefers_files(&Ok(None)));
        assert!(!clipboard.has_selected_files());

        let exported = CancellationToken::new();
        clipboard.remote_files(exported.clone());
        exported.cancel(); // Windows observed a different clipboard owner.
        clipboard.observe_native_copy(None);
        assert!(!clipboard.prefers_remote(&Ok(None)));
        let ownership = CancellationToken::new();
        clipboard.remote_content(ownership.clone(), None);
        clipboard.observe_native_copy(None);
        assert!(clipboard.prefers_remote(&Ok(None)));
        ownership.cancel();
        clipboard.observe_native_copy(None);
        assert!(!clipboard.prefers_remote(&Ok(None)));
    }

    #[test]
    fn replacing_remote_files_with_local_files_revokes_remote_paste_preference() {
        let mut clipboard = ClipboardState::default();
        let ownership = CancellationToken::new();
        clipboard.remote_files(ownership.clone());
        assert!(clipboard.prefers_remote(&Ok(None)));
        assert!(!clipboard.prefers_remote(&Ok(Some("new local text".into()))));
        ownership.cancel();
        assert!(!clipboard.prefers_remote(&Ok(None)));
    }

    #[test]
    fn remote_offer_keeps_the_copy_time_baseline_and_new_local_intent_revokes_it() {
        let before = Ok(Some("before remote copy".into()));
        let newer = Ok(Some("new local copy".into()));
        let mut clipboard = ClipboardState::default();
        let revision = clipboard.begin();
        clipboard.expect_remote_copy(before.clone());
        assert!(clipboard.awaiting_copy_offer());
        assert!(clipboard.local_changed_since_copy(&newer));

        assert_eq!(clipboard.remote_offer(revision), Some(true));
        assert!(!clipboard.awaiting_copy_offer());
        assert!(clipboard.has_export());
        assert!(clipboard.local_changed_since_copy(&newer));
        assert!(!clipboard.local_changed_since_copy(&before));

        clipboard.begin();
        assert!(!clipboard.has_export());
        assert_eq!(clipboard.remote_offer(revision), None);
    }

    fn receive_next(clipboard: &mut ClipboardState, events: &mut mpsc::Receiver<RdpEvent>) -> bool {
        let RdpEvent::Clipboard { revision, event } = events.try_recv().unwrap() else {
            panic!("expected a clipboard event");
        };
        clipboard.receive(revision, event)
    }

    #[test]
    fn chosen_files_wait_for_their_own_confirmation_and_keep_the_remote_offer() {
        let mut clipboard = ClipboardState::default();
        let revision = clipboard.begin();
        clipboard.publish_files(Some(Ok(Some("existing local text".into()))));
        assert!(clipboard.prefers_files(&Ok(Some("existing local text".into()))));
        assert!(!clipboard.prefers_files(&Ok(Some("new local copy".into()))));
        assert!(!clipboard.prefers_files(&Ok(None)));
        assert!(!clipboard.prefers_files(&Err(i18n_key::RDP_CLIPBOARD_TEXT_IS_LIMITED_TO_1_MIB)));
        assert!(!clipboard.files_ready());
        assert!(!clipboard.receive(revision - 1, RdpClipboardEvent::Published));
        assert!(!clipboard.files_ready());
        assert_eq!(clipboard.remote_offer(revision - 1), None);
        assert!(clipboard.prefers_files(&Ok(Some("existing local text".into()))));
        assert!(clipboard.receive(revision, RdpClipboardEvent::Published));
        assert!(clipboard.files_ready());
        assert!(clipboard.prefers_files(&Ok(Some("existing local text".into()))));

        // A new remote copy supersedes this offer, even while an older file read finishes.
        clipboard.remote_offer(revision);
        assert!(!clipboard.has_file_offer());
        assert!(!clipboard.files_ready());
    }

    #[test]
    fn clipboard_files_are_refreshed_on_the_next_paste_and_rejection_revokes_them() {
        let mut clipboard = ClipboardState::default();
        let revision = clipboard.begin();
        clipboard.publish_files(None);
        clipboard.receive(revision, RdpClipboardEvent::PasteSent);
        assert!(clipboard.has_file_offer());
        assert!(clipboard.files_ready());
        assert!(!clipboard.prefers_files(&Ok(Some("existing local text".into()))));
        clipboard.receive(revision, RdpClipboardEvent::Rejected(RdpError::FileChanged));
        assert!(!clipboard.has_file_offer());
        assert!(!clipboard.files_ready());
    }

    #[test]
    fn a_late_paste_receipt_cannot_hide_a_file_read_failure() {
        let mut clipboard = ClipboardState::default();
        let revision = clipboard.begin();
        clipboard.publish_files(None);
        clipboard.receive(revision, RdpClipboardEvent::Rejected(RdpError::FileChanged));
        let error = clipboard.feedback_text().unwrap();
        clipboard.receive(revision, RdpClipboardEvent::PasteSent);
        assert_eq!(clipboard.feedback_text(), Some(error));
        assert!(!clipboard.files_ready());
    }

    #[test]
    fn replacing_an_unconfirmed_file_offer_ends_only_its_own_pending_feedback() {
        let mut clipboard = ClipboardState::default();
        let revision = clipboard.begin();
        clipboard.publish_files(None);
        assert!(clipboard.feedback_text().is_some());
        clipboard.remote_offer(revision);
        assert!(clipboard.feedback_text().is_none());

        clipboard.publish_files(None);
        clipboard.observe_native_copy(Some(42));
        assert!(clipboard.feedback_text().is_none());

        clipboard.publish();
        clipboard.clear_files();
        assert!(clipboard.feedback_text().is_some());
    }

    #[test]
    fn text_publication_and_explicit_cancellation_replace_selected_files() {
        let mut clipboard = ClipboardState::default();
        clipboard.publish_files(Some(Ok(Some("existing local text".into()))));
        clipboard.publish();
        assert!(!clipboard.has_file_offer());
        assert!(!clipboard.files_ready());
        clipboard.publish_files(Some(Ok(Some("existing local text".into()))));
        clipboard.clear_files();
        assert!(!clipboard.prefers_files(&Ok(Some("existing local text".into()))));
        assert!(!clipboard.files_ready());
    }

    #[test]
    fn initial_remote_contents_do_not_replace_local_text_but_explicit_copy_does() {
        let local = Ok(Some("Ubuntu text ready to paste".into()));
        let mut clipboard = ClipboardState::default();
        assert_eq!(clipboard.remote_offer(0), Some(false));
        clipboard.receive(0, RdpClipboardEvent::Text("old Windows text".into()));
        assert!(!clipboard.export_ready());
        assert_eq!(clipboard.take_export(&local, None), None);

        let mut clipboard = ClipboardState::default();
        let revision = clipboard.begin();
        clipboard.expect_remote_copy(local.clone());
        assert_eq!(clipboard.remote_offer(revision), Some(true));
        clipboard.receive(revision, RdpClipboardEvent::Unavailable);
        clipboard.receive(
            revision,
            RdpClipboardEvent::Text("copied Windows 中文".into()),
        );
        assert_eq!(
            clipboard.take_export(&local, None).as_deref(),
            Some("copied Windows 中文")
        );
        assert_eq!(clipboard.take_export(&local, None), None);
    }

    #[test]
    fn a_remote_context_menu_copy_is_pasteable_while_its_text_is_in_flight() {
        let original = Ok(Some("old host text".into()));
        for sequence in [None, Some(41)] {
            let mut clipboard = ClipboardState::default();
            assert_eq!(clipboard.remote_offer(0), Some(false));
            assert!(!clipboard.prefers_remote(&original));
            assert_eq!(clipboard.remote_offer(0), Some(true));
            clipboard.capture_export(original.clone(), sequence);
            if sequence.is_some() {
                clipboard.begin_control();
                clipboard.observe_native_copy(sequence);
            }
            assert!(clipboard.prefers_remote(&original));
            assert!(clipboard.accepts_remote_data());
            assert!(!clipboard.prefers_remote(&Ok(Some("new host copy".into()))));
            if sequence.is_some() {
                clipboard.observe_native_copy(Some(42));
                assert!(!clipboard.prefers_remote(&original));
            }
        }
    }

    #[test]
    fn a_new_remote_offer_supports_mouse_copy_and_never_overwrites_newer_local_text() {
        let original = Ok(Some("previous Ubuntu text".into()));
        let mut clipboard = ClipboardState::default();
        assert_eq!(clipboard.remote_offer(0), Some(false));
        clipboard.receive(0, RdpClipboardEvent::Unavailable);
        assert_eq!(clipboard.remote_offer(0), Some(true));
        clipboard.capture_export(original.clone(), None);
        clipboard.receive(0, RdpClipboardEvent::Unavailable);
        clipboard.receive(0, RdpClipboardEvent::Text("right-click copy".into()));
        assert!(clipboard.export_ready());
        assert_eq!(
            clipboard.take_export(&original, None).as_deref(),
            Some("right-click copy")
        );

        assert_eq!(clipboard.remote_offer(0), Some(true));
        clipboard.capture_export(original.clone(), None);
        clipboard.receive(0, RdpClipboardEvent::Text("late Windows reply".into()));
        assert_eq!(
            clipboard.take_export(&Ok(Some("new Ubuntu copy".into())), None),
            None
        );
        assert_eq!(clipboard.take_export(&original, None), None);
    }

    #[test]
    fn stale_offers_cannot_arm_or_cancel_a_new_copy_and_new_local_actions_revoke_export() {
        let local = Ok(Some("Ubuntu".into()));
        let mut clipboard = ClipboardState::default();
        let current = clipboard.begin();
        clipboard.expect_remote_copy(local.clone());
        assert_eq!(clipboard.remote_offer(0), None);
        assert!(clipboard.has_export());
        clipboard.receive(0, RdpClipboardEvent::Text("stale".into()));
        assert!(!clipboard.export_ready());
        assert_eq!(clipboard.remote_offer(current), Some(true));
        clipboard.receive(current, RdpClipboardEvent::Text("current".into()));
        assert!(clipboard.export_ready());
        clipboard.begin();
        assert_eq!(clipboard.take_export(&local, None), None);
    }

    #[test]
    fn every_new_offer_replaces_the_previous_exports_local_snapshot() {
        let mut clipboard = ClipboardState::default();
        assert_eq!(clipboard.remote_offer(0), Some(false));
        assert_eq!(clipboard.remote_offer(0), Some(true));
        clipboard.capture_export(Ok(Some("old Ubuntu text".into())), None);
        // An image-only or rejected offer never produces Unicode text.
        clipboard.receive(0, RdpClipboardEvent::Unavailable);
        assert_eq!(clipboard.remote_offer(0), Some(true));
        assert!(!clipboard.has_export());
        let local = Ok(Some("new Ubuntu text".into()));
        clipboard.capture_export(local.clone(), None);
        clipboard.receive(0, RdpClipboardEvent::Text("new Windows copy".into()));
        assert_eq!(
            clipboard.take_export(&local, None).as_deref(),
            Some("new Windows copy")
        );

        clipboard.expect_remote_copy(local.clone());
        let _ = clipboard.remote_offer(0);
        // A later offer while the application is inactive gets no new permit.
        let _ = clipboard.remote_offer(0);
        assert!(!clipboard.has_export());
        clipboard.receive(0, RdpClipboardEvent::Text("background change".into()));
        assert_eq!(clipboard.take_export(&local, None), None);
    }

    #[test]
    fn queued_remote_text_cannot_change_a_new_local_paste_source() {
        let (events, mut receive) = mpsc::channel(4);
        let mut clipboard = ClipboardState::default();
        events
            .try_send(RdpEvent::Clipboard {
                revision: 0,
                event: RdpClipboardEvent::Text("old Windows text".into()),
            })
            .unwrap();

        // The worker has not consumed the new paste when the UI receives its
        // previously queued clipboard offer. A second Ctrl+V must still publish
        // Ubuntu text, rather than cancelling it by sending a remote V key.
        let revision = clipboard.begin();
        clipboard.publish();
        let current = receive_next(&mut clipboard, &mut receive);
        assert!(!clipboard.prefers_remote(&Ok(Some("new Ubuntu 文本".into()))));
        assert!(!current);
        assert!(matches!(clipboard.feedback, Some(Feedback::Waiting)));
        assert_eq!(clipboard.remote.as_deref(), Some("old Windows text"));

        events
            .try_send(RdpEvent::Clipboard {
                revision,
                event: RdpClipboardEvent::Unavailable,
            })
            .unwrap();
        events
            .try_send(RdpEvent::Clipboard {
                revision,
                event: RdpClipboardEvent::PasteSent,
            })
            .unwrap();
        assert!(receive_next(&mut clipboard, &mut receive));
        assert!(clipboard.remote.is_none());
        assert!(receive_next(&mut clipboard, &mut receive));
        assert!(matches!(
            clipboard.feedback,
            Some(Feedback::Message(
                i18n_key::RDP_PASTE_SHORTCUT_SENT_TO_THE_REMOTE_DESKTOP
            ))
        ));
        assert!(!clipboard.prefers_remote(&Ok(Some("new Ubuntu 文本".into()))));
    }

    #[test]
    fn queued_results_cannot_overwrite_a_new_request_or_local_read_failure() {
        for event in [
            RdpClipboardEvent::Published,
            RdpClipboardEvent::PasteSent,
            RdpClipboardEvent::PasteCancelled,
            RdpClipboardEvent::Rejected(RdpError::ClipboardUnavailable),
        ] {
            let (events, mut receive) = mpsc::channel(2);
            let mut clipboard = ClipboardState::default();
            let previous = clipboard.begin();
            clipboard.publish();
            events
                .try_send(RdpEvent::Clipboard {
                    revision: previous,
                    event,
                })
                .unwrap();

            let current = clipboard.begin();
            clipboard.feedback = Some(Feedback::Message(
                i18n_key::RDP_THE_LOCAL_CLIPBOARD_CONTAINS_NO_TEXT,
            ));
            assert!(!receive_next(&mut clipboard, &mut receive));
            assert!(matches!(
                clipboard.feedback,
                Some(Feedback::Message(
                    i18n_key::RDP_THE_LOCAL_CLIPBOARD_CONTAINS_NO_TEXT
                ))
            ));

            clipboard.publish();
            events
                .try_send(RdpEvent::Clipboard {
                    revision: previous,
                    event: RdpClipboardEvent::Rejected(RdpError::ClipboardUnavailable),
                })
                .unwrap();
            events
                .try_send(RdpEvent::Clipboard {
                    revision: current,
                    event: RdpClipboardEvent::Published,
                })
                .unwrap();
            assert!(!receive_next(&mut clipboard, &mut receive));
            assert!(matches!(clipboard.feedback, Some(Feedback::Waiting)));
            assert!(receive_next(&mut clipboard, &mut receive));
            assert!(matches!(
                clipboard.feedback,
                Some(Feedback::Message(
                    i18n_key::RDP_REMOTE_CLIPBOARD_CONFIRMED_PRESS_CTRL_V_IN_THE_REMOTE_DESKTOP
                ))
            ));
        }
    }

    #[test]
    fn copying_remote_text_keeps_queued_cache_updates_without_replacing_feedback() {
        let (events, mut receive) = mpsc::channel(2);
        let mut clipboard = ClipboardState::default();
        clipboard.receive(0, RdpClipboardEvent::Text("first remote".into()));
        events
            .try_send(RdpEvent::Clipboard {
                revision: 0,
                event: RdpClipboardEvent::Text("new remote".into()),
            })
            .unwrap();

        let copied = clipboard.remote.clone();
        let revision = clipboard.begin();
        clipboard.remote_copy(Ok(copied.clone()));
        clipboard.feedback = Some(Feedback::Message(
            i18n_key::RDP_REMOTE_TEXT_COPIED_TO_THE_LOCAL_CLIPBOARD,
        ));
        assert!(!receive_next(&mut clipboard, &mut receive));
        assert_eq!(clipboard.remote.as_deref(), Some("new remote"));
        assert!(clipboard.prefers_remote(&Ok(copied)));
        assert!(matches!(
            clipboard.feedback,
            Some(Feedback::Message(
                i18n_key::RDP_REMOTE_TEXT_COPIED_TO_THE_LOCAL_CLIPBOARD
            ))
        ));

        // Cancel is a queue barrier, not a permanent ban on remote updates.
        assert!(clipboard.receive(revision, RdpClipboardEvent::Text("after barrier".into())));
        assert_eq!(clipboard.remote.as_deref(), Some("after barrier"));
    }

    #[test]
    fn failed_menu_copy_cannot_publish_a_late_reply() {
        let local = Ok(Some("original".into()));
        for failure in [
            RdpClipboardEvent::Unavailable,
            RdpClipboardEvent::Rejected(RdpError::ClipboardUnavailable),
        ] {
            let mut clipboard = ClipboardState::default();
            let revision = clipboard.begin();
            clipboard.request_export(local.clone(), None);
            clipboard.receive(revision, failure);
            assert!(!clipboard.has_export());
            clipboard.receive(revision, RdpClipboardEvent::Text("late".into()));
            assert_eq!(clipboard.take_export(&local, None), None);
        }
    }

    #[test]
    fn one_click_copies_the_reply_with_or_without_a_new_format_offer() {
        let local = Ok(Some("original".into()));
        for announces in [false, true] {
            let mut clipboard = ClipboardState::default();
            let revision = clipboard.begin();
            clipboard.request_export(local.clone(), None);
            if announces {
                assert_eq!(clipboard.remote_offer(revision), Some(true));
                clipboard.receive(revision, RdpClipboardEvent::Unavailable);
            }
            clipboard.receive(revision, RdpClipboardEvent::Text("remote".into()));
            assert_eq!(
                clipboard.take_export(&local, None).as_deref(),
                Some("remote")
            );
            assert_eq!(clipboard.take_export(&local, None), None);
        }
    }

    #[test]
    fn a_menu_copy_keeps_all_remote_formats_together_for_native_publication() {
        let mut clipboard = ClipboardState::default();
        let local = Ok(None);
        let revision = clipboard.begin();
        clipboard.request_export(local.clone(), None);
        let selection = rustrdp::ClipboardContent {
            text: Some("selection".into()),
            html: Some("<b>selection</b>".into()),
            ..Default::default()
        };
        clipboard.receive(revision, RdpClipboardEvent::Content(selection.clone()));
        assert!(clipboard.export_ready());
        assert_eq!(clipboard.remote_content.as_deref(), Some(&selection));
        assert_eq!(clipboard.take_export(&local, None), None);
        assert!(clipboard.export_ready());
    }

    #[test]
    fn a_new_local_image_supersedes_a_pending_remote_text_copy() {
        let mut clipboard = ClipboardState::default();
        let local = Ok(None);
        let revision = clipboard.begin();
        clipboard.request_export(local.clone(), Some(14));
        clipboard.receive(revision, RdpClipboardEvent::Text("late".into()));
        assert_eq!(clipboard.take_export(&local, Some(15)), None);
    }

    #[test]
    fn a_new_offer_invalidates_cached_data_before_the_request_can_reuse_it() {
        let mut clipboard = ClipboardState::default();
        clipboard.receive(
            0,
            RdpClipboardEvent::Content(rustrdp::ClipboardContent {
                text: Some("old".into()),
                png: Some(vec![1, 2]),
                ..Default::default()
            }),
        );
        clipboard.remote_offer(0);
        assert!(clipboard.remote_content.is_none());
        assert!(clipboard.remote.is_none());
    }

    #[test]
    fn current_remote_text_response_cannot_take_over_a_local_paste_source() {
        let local = Ok(Some("Ubuntu 文本".to_owned()));
        let mut clipboard = ClipboardState::default();
        clipboard.receive(0, RdpClipboardEvent::Text("initial Windows text".into()));
        assert!(!clipboard.prefers_remote(&local));
        let revision = clipboard.begin();
        clipboard.publish();
        for remote in ["late Windows text", "Ubuntu 文本", ""] {
            assert!(clipboard.receive(revision, RdpClipboardEvent::Text(remote.into())));
            assert_eq!(clipboard.remote.as_deref(), Some(remote));
            assert!(!clipboard.prefers_remote(&local));
        }
        // Retrying with unchanged Ubuntu text must publish it again instead of
        // sending Ctrl+V against unrelated remote clipboard contents.
        clipboard.begin();
        assert!(!clipboard.prefers_remote(&local));
    }

    #[test]
    fn explicit_remote_copy_is_preferred_until_the_local_clipboard_changes() {
        let local = Ok(Some("Ubuntu 文本".to_owned()));
        let mut clipboard = ClipboardState::default();
        let revision = clipboard.begin();
        clipboard.expect_remote_copy(local.clone());
        assert!(clipboard.prefers_remote(&local));
        assert_eq!(clipboard.remote_offer(revision), Some(true));
        clipboard.receive(revision, RdpClipboardEvent::Unavailable);
        // FORMAT_LIST invalidates the text cache before the new data arrives.
        // Remote images and files can also be pasted without a text response.
        assert!(clipboard.prefers_remote(&local));
        clipboard.receive(
            revision,
            RdpClipboardEvent::Text("copied in Windows".into()),
        );
        assert!(clipboard.prefers_remote(&local));
        assert!(!clipboard.prefers_remote(&Ok(Some("new Ubuntu text".into()))));
    }

    #[test]
    fn returning_from_host_uses_local_text_even_when_the_contents_are_unchanged() {
        let local = Ok(Some("copied again in Ubuntu".into()));
        let mut clipboard = ClipboardState::default();
        clipboard.expect_remote_copy(local.clone());
        assert!(clipboard.prefers_remote(&local));
        clipboard.begin_control();
        assert!(!clipboard.prefers_remote(&local));

        clipboard.remote_copy(local.clone());
        assert!(clipboard.prefers_remote(&local));
        clipboard.begin_control();
        assert!(!clipboard.prefers_remote(&local));
    }

    #[test]
    fn returning_to_remote_keeps_native_file_clipboard_ownership() {
        let mut clipboard = ClipboardState::default();
        let ownership = CancellationToken::new();
        clipboard.remote_files(ownership.clone());
        clipboard.begin_control();
        assert!(clipboard.prefers_remote(&Ok(None)));
        ownership.cancel();
        assert!(!clipboard.prefers_remote(&Ok(None)));
    }

    #[test]
    fn remote_copy_follows_the_host_snapshot_across_publication() {
        let local = Ok(Some("Ubuntu 文本".to_owned()));
        let mut clipboard = ClipboardState::default();
        assert_eq!(clipboard.remote_offer(0), Some(false));
        assert_eq!(clipboard.remote_offer(0), Some(true));
        clipboard.capture_export(local.clone(), None);
        clipboard.receive(0, RdpClipboardEvent::Text("copied in Windows".into()));
        assert!(clipboard.prefers_remote(&local));
        let text = clipboard.take_export(&local, None).unwrap();
        assert_eq!(text, "copied in Windows");
        assert!(clipboard.prefers_remote(&local));

        let exported = Ok(Some(text));
        clipboard.remote_copy(exported.clone());
        assert!(clipboard.prefers_remote(&exported));
        assert!(!clipboard.prefers_remote(&local));
        assert!(!clipboard.prefers_remote(&Ok(None)));

        clipboard.remote_copy(Ok(None));
        assert!(clipboard.prefers_remote(&Ok(None)));
        let rejected = Err(i18n_key::RDP_CLIPBOARD_TEXT_IS_LIMITED_TO_1_MIB);
        clipboard.remote_copy(rejected.clone());
        assert!(!clipboard.prefers_remote(&rejected));
    }
}
