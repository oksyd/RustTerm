//! Order asynchronous copies independently for each system selection.
use gpui::{App, ClipboardItem};
use std::{
    cell::Cell,
    rc::{Rc, Weak},
};
use tokio::sync::oneshot;

#[cfg(windows)]
pub(super) mod windows;

pub(super) fn copy_shortcut(stroke: &gpui::Keystroke, command_modifier: bool) -> bool {
    (stroke.key == "c" && command_modifier)
        || (stroke.key == "insert" && stroke.modifiers == gpui::Modifiers::control())
}

/// File offers always go to the address field. A batch or an unreadable
/// offer must reach validation even when the clipboard also advertises text.
pub(super) enum LocalPaste {
    File(Option<String>),
    Text(String),
}

impl LocalPaste {
    fn file(path: Option<String>) -> Self {
        Self::File(path.filter(|path| std::path::Path::new(path).is_absolute()))
    }

    pub(super) fn read(cx: &App) -> Option<Self> {
        #[cfg(windows)]
        if !cx.is_test() {
            return windows::read_local_paste();
        }
        let item = cx.read_from_clipboard()?;
        let mut files = item.entries().iter().filter_map(|entry| match entry {
            gpui::ClipboardEntry::ExternalPaths(paths) => Some(paths.paths()),
            _ => None,
        });
        match (files.next(), files.next()) {
            (Some([path]), None) => Some(Self::file(path.to_str().map(str::to_owned))),
            (None, _) => SelectionBuffer::text(item).map(Self::Text),
            _ => Some(Self::File(None)),
        }
    }
}

// The source task owns the ticket. Dropping it cancels the waiting paste
// without keeping the selection or the source terminal alive.
#[derive(Default)]
struct CopyOrder {
    clipboard: Weak<CopyTicket>,
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    primary: Weak<CopyTicket>,
}
impl gpui::Global for CopyOrder {}

#[derive(Clone, Copy)]
pub(super) enum SelectionBuffer {
    Clipboard,
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    Primary,
}

impl SelectionBuffer {
    fn latest(self, cx: &App) -> Option<&Weak<CopyTicket>> {
        let order = cx.try_global::<CopyOrder>()?;
        Some(match self {
            Self::Clipboard => &order.clipboard,
            #[cfg(any(target_os = "linux", target_os = "freebsd"))]
            Self::Primary => &order.primary,
        })
    }

    pub(super) fn request(self, cx: &mut App) -> Rc<CopyTicket> {
        let ticket = Rc::new(CopyTicket {
            buffer: self,
            paste: Cell::default(),
        });
        let order = cx.default_global::<CopyOrder>();
        let latest = match self {
            Self::Clipboard => &mut order.clipboard,
            #[cfg(any(target_os = "linux", target_os = "freebsd"))]
            Self::Primary => &mut order.primary,
        };
        *latest = Rc::downgrade(&ticket);
        ticket
    }

    pub(super) fn pending_paste(self, cx: &App) -> Option<oneshot::Receiver<CopiedText>> {
        let copy = self.latest(cx)?.upgrade()?;
        let (send, receive) = oneshot::channel();
        copy.paste.set(Some(send));
        Some(receive)
    }

    pub(super) fn copy_pending(self, cx: &App) -> bool {
        self.latest(cx)
            .is_some_and(|ticket| ticket.strong_count() > 0)
    }

    pub(super) fn read_text(self, cx: &App) -> Option<String> {
        let item = match self {
            #[cfg(windows)]
            Self::Clipboard if !cx.is_test() => return windows::read_text(),
            Self::Clipboard => cx.read_from_clipboard(),
            #[cfg(any(target_os = "linux", target_os = "freebsd"))]
            Self::Primary => cx.read_from_primary(),
        }?;
        Self::text(item)
    }

    pub(super) fn text(item: ClipboardItem) -> Option<String> {
        // ClipboardItem::text also converts files to paths and drops empty text.
        item.into_entries()
            .filter_map(|entry| match entry {
                gpui::ClipboardEntry::String(text) => Some(text.into_text()),
                _ => None,
            })
            .reduce(|mut joined, text| {
                joined.push_str(&text);
                joined
            })
    }
}

pub(super) struct CopyTicket {
    buffer: SelectionBuffer,
    paste: Cell<Option<oneshot::Sender<CopiedText>>>,
}

// A newer write can arrive between publishing the selection and the
// destination window polling its paste task.
pub(super) struct CopiedText {
    buffer: SelectionBuffer,
    source: Weak<CopyTicket>,
    text: String,
}

impl CopiedText {
    pub(super) fn current(self, cx: &App) -> Option<String> {
        self.buffer
            .latest(cx)?
            .ptr_eq(&self.source)
            .then_some(self.text)
    }
}

impl CopyTicket {
    pub(super) fn is_current(self: &Rc<Self>, cx: &App) -> bool {
        self.buffer
            .latest(cx)
            .is_some_and(|latest| latest.ptr_eq(&Rc::downgrade(self)))
    }

    pub(super) fn publish(self: Rc<Self>, text: String, cx: &mut App) {
        if !self.is_current(cx) {
            return;
        }
        if let Some(waiting) = self.paste.take()
            && !waiting.is_closed()
        {
            let _ = waiting.send(CopiedText {
                buffer: self.buffer,
                source: Rc::downgrade(&self),
                text: text.clone(),
            });
        }
        let item = ClipboardItem::new_string(text);
        match self.buffer {
            SelectionBuffer::Clipboard => cx.write_to_clipboard(item),
            #[cfg(any(target_os = "linux", target_os = "freebsd"))]
            SelectionBuffer::Primary => cx.write_to_primary(item),
        }
    }
}

pub(super) fn write(cx: &mut App, item: ClipboardItem) {
    cx.default_global::<CopyOrder>().clipboard = Weak::new();
    cx.write_to_clipboard(item);
}

#[cfg(test)]
mod copy_tests {
    use super::*;

    #[gpui::test]
    fn text_paste_preserves_empty_text_and_never_converts_files_to_paths(
        app: &mut gpui::TestAppContext,
    ) {
        use gpui::{ClipboardEntry, ExternalPaths};
        app.update(|cx| {
            let file = ClipboardEntry::ExternalPaths(ExternalPaths(
                [std::path::PathBuf::from("document.pdf")]
                    .into_iter()
                    .collect(),
            ));
            write(cx, file.clone().into());
            assert_eq!(SelectionBuffer::Clipboard.read_text(cx), None);
            write(cx, ClipboardItem::new_string(String::new()));
            assert_eq!(
                SelectionBuffer::Clipboard.read_text(cx).as_deref(),
                Some("")
            );
            write(
                cx,
                ClipboardItem {
                    entries: vec![String::from("a").into(), file, String::from("b").into()],
                },
            );
            assert_eq!(
                SelectionBuffer::Clipboard.read_text(cx).as_deref(),
                Some("ab")
            );
        });
    }

    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    #[gpui::test]
    fn newer_primary_selection_cancels_only_the_previous_primary_paste(
        app: &mut gpui::TestAppContext,
    ) {
        use SelectionBuffer::{Clipboard, Primary};
        app.update(|cx| {
            let clipboard = Clipboard.request(cx);
            let mut paste = Clipboard.pending_paste(cx).unwrap();
            let first = Primary.request(cx);
            let mut middle = Primary.pending_paste(cx).unwrap();
            first.publish("old".into(), cx);
            let latest = Primary.request(cx);
            clipboard.publish("ordinary".into(), cx);
            latest.publish("new".into(), cx);
            assert!(middle.try_recv().unwrap().current(cx).is_none());
            assert_eq!(
                paste.try_recv().unwrap().current(cx).as_deref(),
                Some("ordinary")
            );
            assert_eq!(Primary.read_text(cx).as_deref(), Some("new"));
            assert_eq!(Clipboard.read_text(cx).as_deref(), Some("ordinary"));
        });
    }

    #[gpui::test]
    fn explicit_copies_from_different_sessions_complete_in_request_order(
        app: &mut gpui::TestAppContext,
    ) {
        app.update(|cx| {
            let first = SelectionBuffer::Clipboard.request(cx);
            assert!(first.is_current(cx));
            let mut paste = SelectionBuffer::Clipboard.pending_paste(cx).unwrap();
            let second = SelectionBuffer::Clipboard.request(cx);
            assert!(second.is_current(cx));
            assert!(!first.is_current(cx));
            drop(second);
            assert!(
                !first.is_current(cx),
                "cancelling the latest copy must not revive an old request"
            );
            first.publish("late".into(), cx);
            assert!(matches!(
                paste.try_recv(),
                Err(oneshot::error::TryRecvError::Closed)
            ));
            assert!(SelectionBuffer::Clipboard.pending_paste(cx).is_none());
            assert!(cx.read_from_clipboard().is_none());
        });
    }
}
