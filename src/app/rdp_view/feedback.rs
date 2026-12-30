//! The workspace footer and the immersive desktop present the same message.
//! The owning subsystem retains its state until that specific message is resolved.
use super::clipboard::{ContentKind, Feedback, Operation};
use super::*;
use gpui::{AnyElement, div, px, rgb};
use std::time::Duration;
use ui::Icon;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Source {
    Request,
    Logon,
    #[cfg(feature = "rdp-enterprise")]
    Sharing,
    Hint(&'static str),
    Clipboard(u64),
    ReceivedFiles(u64),
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Kind {
    Error,
    Warning,
    Hint,
    Progress,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum FeedbackAction {
    RetryCopy,
    ShareFolder,
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct Item {
    source: Source,
    kind: Kind,
    text: String,
    action: Option<FeedbackAction>,
}

impl Item {
    fn new(source: Source, kind: Kind, text: String) -> Self {
        Self {
            source,
            kind,
            text,
            action: None,
        }
    }

    fn color(&self) -> u32 {
        match self.kind {
            Kind::Error => ui::colors().danger,
            Kind::Warning => ui::colors().warning,
            Kind::Hint | Kind::Progress => ui::colors().muted,
        }
    }
}

#[derive(Default)]
pub(super) struct Presentation {
    expiry: Option<(Item, Task<()>)>,
    dismissed_files: Option<u64>,
    hidden_progress: Option<Item>,
}

impl RdpView {
    fn clipboard_item(&self) -> Option<Item> {
        let feedback = self.clipboard.feedback.as_ref()?;
        // Keep a usable recovery action until it is taken, dismissed or the
        // file offer changes, even while a menu temporarily disables input.
        let can_offer_share = matches!(feedback, Feedback::NoFileRead)
            && self.config.clipboard
            && self.clipboard.files_ready()
            && self.can_share_session_folder();
        let kind = match feedback {
            Feedback::Rejected(_) | Feedback::FileFailed { .. } => Kind::Error,
            Feedback::ReadingFiles
            | Feedback::Waiting
            | Feedback::WaitingForRead
            | Feedback::Requesting => Kind::Progress,
            Feedback::NoFileRead if !can_offer_share => Kind::Hint,
            Feedback::RemoteEmpty | Feedback::NoFileRead => Kind::Warning,
            Feedback::Message(i18n_key::COMMON_FILE_TRANSFER_CANCELLED) => Kind::Hint,
            Feedback::Message(_) => Kind::Warning,
        };
        let mut item = Item::new(
            Source::Clipboard(self.clipboard.revision()),
            kind,
            self.clipboard.feedback_text()?,
        );
        // Only repeat a read. A paste or upload may already have taken effect.
        if self.config.clipboard && self.input_enabled() {
            item.action = match feedback {
                Feedback::RemoteEmpty
                | Feedback::Rejected(rustterm::rdp::RdpError::ClipboardUnavailable)
                    if matches!(
                        self.clipboard.operation,
                        Some(Operation::Receive(ContentKind::Text | ContentKind::Unknown))
                    ) =>
                {
                    Some(FeedbackAction::RetryCopy)
                }
                Feedback::NoFileRead if can_offer_share => {
                    item.text = tr(i18n_key::RDP_CLIPBOARD_NOT_READ_YET).to_owned();
                    Some(FeedbackAction::ShareFolder)
                }
                _ => None,
            };
        }
        (self.feedback.hidden_progress.as_ref() != Some(&item)).then_some(item)
    }

    fn active_item(&self) -> Option<Item> {
        if self.state == State::Connected
            && let Some(message) = &self.error
        {
            return Some(Item::new(Source::Request, Kind::Error, message.render()));
        }
        if let Some(message) = &self.logon {
            return Some(Item::new(Source::Logon, Kind::Error, message.render()));
        }
        let clipboard = self.clipboard_item();
        if clipboard
            .as_ref()
            .is_some_and(|item| item.kind == Kind::Error)
        {
            return clipboard;
        }
        if let Some(key) = self.notice {
            let kind = match key {
                i18n_key::RDP_LOCAL_MONITORS_UNAVAILABLE
                | i18n_key::RDP_DISPLAY_LAYOUT_DECLINED
                | i18n_key::RDP_DESKTOP_LAYOUT_LIMITS
                | i18n_key::RDP_RELATIVE_MOUSE_FAILED => Kind::Warning,
                _ => Kind::Hint,
            };
            return Some(Item::new(Source::Hint(key), kind, tr(key).to_owned()));
        }
        if clipboard.is_some() {
            return clipboard;
        }
        if let Some(transfer) = self.incoming_files.as_ref().filter(|t| t.ready())
            && self.feedback.dismissed_files != Some(transfer.offer_id)
        {
            return Some(Item::new(
                Source::ReceivedFiles(transfer.offer_id),
                Kind::Hint,
                transfer.text(),
            ));
        }
        #[cfg(feature = "rdp-enterprise")]
        if let Some(status) = self.sharing.filter(|s| !s.interactive) {
            return Some(Item::new(
                Source::Sharing,
                Kind::Progress,
                sharing_text(status).to_owned(),
            ));
        }
        None
    }

    fn dismiss_item(&mut self, expected: &Item, cx: &mut Context<Self>) {
        if self.active_item().as_ref() != Some(expected) {
            return;
        }
        match expected.source {
            Source::Request => self.error = None,
            Source::Logon => self.logon = None,
            Source::Hint(_) => self.notice = None,
            Source::Clipboard(_)
                if matches!(self.clipboard.feedback, Some(Feedback::WaitingForRead)) =>
            {
                self.clipboard.feedback = None;
            }
            Source::Clipboard(_) if expected.kind == Kind::Progress => {
                self.feedback.hidden_progress = Some(expected.clone());
            }
            Source::Clipboard(_) => self.clipboard.feedback = None,
            Source::ReceivedFiles(id) => self.feedback.dismissed_files = Some(id),
            #[cfg(feature = "rdp-enterprise")]
            Source::Sharing => return,
        }
        self.feedback.expiry = None;
        cx.emit(PaneEvent::Activity);
        cx.notify();
    }

    fn schedule_hint_expiry(&mut self, item: Option<&Item>, cx: &mut Context<Self>) {
        let hint = item.filter(|item| item.kind == Kind::Hint);
        if self.feedback.expiry.as_ref().map(|(item, _)| item) == hint {
            return;
        }
        self.feedback.expiry = hint.cloned().map(|item| {
            let shown = item.clone();
            let task = cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_secs(5)).await;
                let _ = this.update(cx, |this, cx| this.dismiss_item(&shown, cx));
            });
            (item, task)
        });
    }

    pub(super) fn feedback_row(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let item = self.active_item();
        self.schedule_hint_expiry(item.as_ref(), cx);
        Some(self.feedback_controls(item?, cx))
    }

    fn feedback_controls(&self, item: Item, cx: &Context<Self>) -> AnyElement {
        let mut row = div()
            // A press belongs to the displayed message, even when its replacement
            // has the same controls at exactly the same positions.
            .id(("rdp-feedback-controls", gpui::hash(&item)))
            .flex()
            .min_w_0()
            .flex_1()
            .items_center()
            .gap_1()
            .child(
                div()
                    .id(("rdp-feedback", self.index))
                    .debug_selector(|| "rdp-feedback".into())
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(rgb(item.color()))
                    .tooltip(ui::hint(item.text.clone()))
                    .child(item.text.clone()),
            );
        if item.kind == Kind::Error {
            row = row.child(ui::copy_error_button(item.text.clone()));
        }
        if let Some(action) = item.action {
            let expected = item.clone();
            let button = match action {
                FeedbackAction::RetryCopy => ui::icon_button(
                    ("rdp-retry", self.index),
                    Icon::Refresh,
                    i18n_key::COMMON_RETRY,
                )
                .debug_selector(|| "rdp-retry".into())
                .size(px(22.)),
                FeedbackAction::ShareFolder => ui::text_button(
                    ("rdp-share-instead", self.index),
                    i18n_key::RDP_CLIPBOARD_SHARE_INSTEAD,
                    ui::ButtonStyle::Neutral,
                )
                .debug_selector(|| "rdp-share-instead".into())
                .h(px(22.))
                .py_0()
                .px_1()
                .text_size(px(11.))
                .tooltip(ui::hint(tr(i18n_key::RDP_SHARE_SESSION_FOLDER))),
            };
            row = row.child(
                button.on_click(ui::first_click(cx, move |this, window, cx| {
                    if window.is_window_active() && this.active_item().as_ref() == Some(&expected) {
                        this.focus.focus(window, cx);
                        match action {
                            FeedbackAction::RetryCopy => this.copy_clipboard(cx),
                            FeedbackAction::ShareFolder => {
                                this.dismiss_item(&expected, cx);
                                this.choose_session_folder(window, cx);
                            }
                        }
                    }
                })),
            );
        }
        if matches!(item.source, Source::Clipboard(_)) || item.kind != Kind::Progress {
            row = row.child(
                ui::icon_button(
                    ("rdp-dismiss", self.index),
                    Icon::Close,
                    i18n_key::TERMINAL_DISMISS_NOTICE,
                )
                .debug_selector(|| "rdp-dismiss".into())
                .size(px(22.))
                .on_click(ui::first_click(cx, move |this, window, cx| {
                    if this.toolbar_focus.focused(window).is_none() {
                        this.focus.focus(window, cx);
                    }
                    this.dismiss_item(&item, cx);
                })),
            );
        }
        row.into_any_element()
    }

    pub(super) fn fullscreen_feedback(
        &mut self,
        expanded: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.fullscreen
            || self.menu.is_some()
            || !self.preedit.is_empty()
            || !self.has_live_desktop()
            || !self.surface_visible()
        {
            return None;
        }
        let item = self.active_item();
        self.schedule_hint_expiry(item.as_ref(), cx);
        // Active range reads carry real byte counts. A clipboard offer alone
        // has no transfer activity, and errors retain their own actions.
        let transfer = item
            .as_ref()
            .is_none_or(|item| item.kind == Kind::Progress)
            .then(|| self.transfer_activity())
            .flatten()
            .filter(|t| t.failed == 0);
        let (icon, color) = if let Some(transfer) = &transfer {
            (transfer.source.icon(), ui::colors().accent)
        } else {
            let message = item.as_ref()?;
            match message.kind {
                Kind::Error | Kind::Warning => (Icon::Warning, message.color()),
                Kind::Progress => (Icon::History, ui::colors().accent),
                Kind::Hint => match message.source {
                    Source::ReceivedFiles(_) => (Icon::Check, ui::colors().success),
                    Source::Clipboard(_) => (Icon::Copy, message.color()),
                    _ => (Icon::Desktop, message.color()),
                },
            }
        };
        let glyph = ui::icon(icon).size(px(14.)).text_color(rgb(color));
        if !expanded {
            // A passive mark under the reveal tab must not enlarge its hitbox.
            return Some(
                div()
                    .debug_selector(|| "rdp-feedback-indicator".into())
                    .absolute()
                    .top(gpui::relative(1.))
                    .left_0()
                    .right_0()
                    .flex()
                    .justify_center()
                    .child(
                        div()
                            .flex()
                            .px_1()
                            .py(px(2.))
                            .rounded_b(px(4.))
                            .bg(rgb(ui::colors().raised))
                            .child(glyph),
                    )
                    .into_any_element(),
            );
        }
        let row = div()
            // Focusing a transient button on mouse-down releases desktop control.
            .map(ui::preserve_input_focus)
            .w_full()
            .h(px(32.))
            .flex_shrink_0()
            .px_2()
            .flex()
            .items_center()
            .gap_2()
            .bg(rgb(ui::colors().raised))
            .border_1()
            .border_t_0()
            .border_color(rgb(ui::colors().border))
            .rounded_b(px(6.))
            .text_size(px(12.))
            .child(glyph);
        if let Some(transfer) = transfer {
            return Some(
                row.id(("rdp-transfer-progress", self.index))
                    .debug_selector(|| "rdp-transfer-progress".into())
                    .cursor_pointer()
                    .hover(|row| row.bg(rgb(ui::colors().selected)))
                    .tooltip(ui::hint(transfer.detail.clone()))
                    .child(div().flex_1().min_w_0().truncate().child(transfer.detail))
                    .child(ui::icon(Icon::ChevronRight).size(px(14.)))
                    .on_click(cx.listener(|this, _, window, cx| {
                        cx.stop_propagation();
                        this.show_transfer_actions(window, cx);
                    }))
                    .into_any_element(),
            );
        }
        Some(
            row.child(self.feedback_controls(item?, cx))
                .into_any_element(),
        )
    }
}

#[cfg(all(test, not(windows)))]
mod tests {
    use super::super::*;
    use rustterm::rdp::RdpFileStage;
    use std::time::Duration;

    fn transfer(offer_id: u64, stage: RdpFileStage, bytes_sent: u64) -> RdpEvent {
        RdpEvent::FileTransfer {
            offer_id,
            files: 1,
            bytes_sent,
            stage,
        }
    }

    fn offer_files(
        view: &mut RdpView,
        window: &mut Window,
        cx: &mut Context<RdpView>,
        expects_read: bool,
        event: RdpClipboardEvent,
    ) -> u64 {
        let revision = view.clipboard.begin();
        view.clipboard.publish_files(None);
        view.handle_event(
            transfer(revision, RdpFileStage::Offered { expects_read }, 0),
            window,
            cx,
        );
        view.handle_event(RdpEvent::Clipboard { revision, event }, window, cx);
        assert!(view.clipboard.files_ready());
        assert!(view.transfer_activity().is_none());
        assert!(view.clipboard.feedback_text().is_none());
        revision
    }

    #[gpui::test]
    fn a_sent_paste_shortcut_is_not_a_file_read_and_late_reads_clear_the_hint(
        app: &mut gpui::TestAppContext,
    ) {
        let (desktop, cx, _session) = test_support::connected_desktop(app);
        let revision = desktop.update_in(cx, |view, window, cx| {
            offer_files(view, window, cx, true, RdpClipboardEvent::PasteSent)
        });
        cx.run_until_parked();
        cx.background_executor
            .advance_clock(Duration::from_millis(700));
        cx.run_until_parked();
        let waiting = desktop.read_with(cx, |view, _| {
            view.clipboard
                .feedback_text()
                .expect("a waiting paste should explain what is pending")
        });
        cx.background_executor.advance_clock(Duration::from_secs(4));
        cx.run_until_parked();
        desktop.update_in(cx, |view, window, cx| {
            assert_ne!(view.clipboard.feedback_text().unwrap(), waiting);
            assert!(view.transfer_activity().is_none());
            view.update_shared_folders(true, Vec::new(), cx);
            let share_ready = |view: &RdpView| {
                view.active_item()
                    .is_some_and(|item| item.action == Some(super::FeedbackAction::ShareFolder))
            };
            assert!(share_ready(view));
            view.update_shared_folders(false, Vec::new(), cx);
            assert!(!share_ready(view));
            view.update_shared_folders(true, Vec::new(), cx);
            view.handle_event(transfer(revision, RdpFileStage::Reading, 0), window, cx);
            assert!(!share_ready(view));
            assert!(view.clipboard.feedback_text().is_none());
            assert!(view.transfer_activity().unwrap().metric.is_none());
        });
        cx.run_until_parked();
        cx.background_executor.advance_clock(Duration::from_secs(5));
        cx.run_until_parked();
        desktop.update_in(cx, |view, window, cx| {
            assert!(view.transfer_activity().is_some());
            view.handle_event(transfer(revision, RdpFileStage::Idle, 35), window, cx);
            assert!(view.transfer_activity().unwrap().metric.is_some());
        });
    }

    #[gpui::test]
    fn a_superseded_offer_and_a_paste_with_pixel_fallback_stay_quiet(
        app: &mut gpui::TestAppContext,
    ) {
        let (desktop, cx, _session) = test_support::connected_desktop(app);
        desktop.update_in(cx, |view, window, cx| {
            let old = offer_files(view, window, cx, true, RdpClipboardEvent::PasteSent);
            offer_files(view, window, cx, false, RdpClipboardEvent::PasteSent);
            view.handle_event(transfer(old, RdpFileStage::Reading, 900), window, cx);
            view.handle_event(transfer(old, RdpFileStage::Released, 1000), window, cx);
        });
        cx.run_until_parked();
        for seconds in [1, 4] {
            cx.background_executor
                .advance_clock(Duration::from_secs(seconds));
            cx.run_until_parked();
            desktop.read_with(cx, |view, _| {
                assert!(view.clipboard.feedback_text().is_none());
                assert!(view.transfer_activity().is_none());
                assert!(view.clipboard.files_ready());
            });
        }
    }

    #[gpui::test]
    fn unanswered_file_paste_offers_an_explicit_read_only_picker_only_when_supported(
        app: &mut gpui::TestAppContext,
    ) {
        let (desktop, cx, _session) = test_support::connected_desktop(app);
        let revision = desktop.update_in(cx, |view, window, cx| {
            window.activate_window();
            window.toggle_fullscreen();
            view.fullscreen = true;
            offer_files(view, window, cx, true, RdpClipboardEvent::PasteSent)
        });
        cx.run_until_parked();
        for wait in [600, 3100] {
            cx.background_executor
                .advance_clock(Duration::from_millis(wait));
            cx.run_until_parked();
            assert!(cx.debug_bounds("rdp-share-instead").is_none());
        }
        desktop.update_in(cx, |view, window, cx| {
            assert!(matches!(
                view.clipboard.feedback,
                Some(clipboard::Feedback::NoFileRead)
            ));
            view.toolbar_visible = false;
            view.toolbar_pinned = false;
            view.handle_event(
                RdpEvent::SharedFolders {
                    enabled: true,
                    folders: Vec::new(),
                },
                window,
                cx,
            );
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("rdp-feedback-indicator").is_some());
        cx.background_executor.advance_clock(Duration::from_secs(6));
        cx.run_until_parked();
        desktop.update_in(cx, |view, _, cx| {
            assert!(
                view.active_item()
                    .is_some_and(|item| item.action == Some(super::FeedbackAction::ShareFolder)),
                "an action hidden in the collapsed bar should still be offered on reveal"
            );
            view.show_fullscreen_bar(cx);
        });
        cx.run_until_parked();
        let share = cx
            .debug_bounds("rdp-share-instead")
            .expect("share folder in the unanswered paste hint");
        assert!(cx.debug_bounds("picker-cancel").is_none());
        cx.simulate_mouse_move(share.center(), None, Default::default());
        cx.background_executor.advance_clock(Duration::from_secs(6));
        cx.run_until_parked();
        assert_eq!(
            cx.debug_bounds("rdp-share-instead"),
            Some(share),
            "the alternative disappeared while reading its tooltip"
        );
        cx.simulate_click(share.center(), Default::default());
        cx.run_until_parked();
        let cancel = cx
            .debug_bounds("picker-cancel")
            .expect("local read-only folder picker");
        cx.simulate_click(cancel.center(), Default::default());
        cx.run_until_parked();
        assert!(cx.debug_bounds("rdp-share-instead").is_none());
        desktop.read_with(cx, |view, _| {
            assert!(!view.window_state.prompts.is_busy());
            assert!(view.clipboard.files_ready());
            assert_eq!(view.clipboard.revision(), revision);
            assert!(view.transfer_activity().is_none());
            assert!(view.config.shared_folders.is_empty());
        });
    }

    #[gpui::test]
    fn a_menu_cannot_expire_the_file_paste_alternative(app: &mut gpui::TestAppContext) {
        let (desktop, cx, _session) = test_support::connected_desktop(app);
        let revision = desktop.update_in(cx, |view, window, cx| {
            window.toggle_fullscreen();
            view.toolbar_pinned = true;
            view.update_shared_folders(true, Vec::new(), cx);
            offer_files(view, window, cx, true, RdpClipboardEvent::PasteSent)
        });
        cx.run_until_parked();
        for wait in [600, 3100] {
            cx.background_executor
                .advance_clock(Duration::from_millis(wait));
            cx.run_until_parked();
        }
        let action = cx.debug_bounds("rdp-share-instead").unwrap();
        assert!(cx.debug_bounds("rdp-dismiss").is_some());
        let menu = cx.debug_bounds("rdp-actions").unwrap();
        cx.simulate_click(menu.center(), Default::default());
        cx.run_until_parked();
        assert!(cx.debug_bounds("rdp-share-instead").is_none());
        cx.background_executor.advance_clock(Duration::from_secs(6));
        cx.run_until_parked();
        cx.simulate_click(menu.center(), Default::default());
        cx.run_until_parked();
        assert_eq!(
            cx.debug_bounds("rdp-share-instead"),
            Some(action),
            "the alternative expired behind the actions menu"
        );
        desktop.update_in(cx, |view, window, cx| {
            view.handle_event(transfer(revision, RdpFileStage::Reading, 40), window, cx);
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("rdp-share-instead").is_none());
        assert!(cx.debug_bounds("rdp-transfer-progress").is_some());
    }

    #[gpui::test]
    fn dismissing_or_expiring_file_read_feedback_keeps_the_offer_and_does_not_repeat_it(
        app: &mut gpui::TestAppContext,
    ) {
        let (desktop, cx, _session) = test_support::connected_desktop(app);
        cx.update(|window, _| window.toggle_fullscreen());
        for dismiss in [true, false] {
            let revision = desktop.update_in(cx, |view, window, cx| {
                view.fullscreen = true;
                view.toolbar_pinned = true;
                offer_files(view, window, cx, true, RdpClipboardEvent::PasteSent)
            });
            cx.run_until_parked();
            cx.background_executor
                .advance_clock(Duration::from_millis(600));
            cx.run_until_parked();
            desktop.read_with(cx, |view, _| {
                assert_eq!(
                    view.active_item().map(|item| item.text),
                    view.clipboard.feedback_text()
                );
                assert!(matches!(
                    view.clipboard.feedback,
                    Some(clipboard::Feedback::WaitingForRead)
                ));
            });
            let close = cx.debug_bounds("rdp-dismiss").unwrap();
            if dismiss {
                cx.simulate_click(close.center(), Default::default());
                cx.run_until_parked();
                desktop.read_with(cx, |view, _| {
                    assert_eq!(view.clipboard.feedback_text(), None);
                });
            }
            cx.background_executor.advance_clock(Duration::from_secs(4));
            cx.run_until_parked();
            desktop.read_with(cx, |view, _| {
                let item = view.active_item();
                if dismiss {
                    assert!(item.is_none());
                } else {
                    assert_eq!(item.unwrap().text, view.clipboard.feedback_text().unwrap());
                    assert!(matches!(
                        view.clipboard.feedback,
                        Some(clipboard::Feedback::NoFileRead)
                    ));
                }
            });
            cx.background_executor.advance_clock(Duration::from_secs(6));
            cx.run_until_parked();
            desktop.read_with(cx, |view, _| {
                assert!(view.active_item().is_none());
                assert!(view.clipboard.files_ready());
                assert_eq!(view.clipboard.revision(), revision);
                assert!(view.transfer_activity().is_none());
            });
        }
    }

    #[gpui::test]
    fn retained_files_stop_showing_as_active_without_revoking_the_offer(
        app: &mut gpui::TestAppContext,
    ) {
        let (desktop, cx, _session) = test_support::connected_desktop(app);
        desktop.update_in(cx, |view, window, cx| {
            let revision = offer_files(view, window, cx, true, RdpClipboardEvent::Published);
            view.handle_event(transfer(revision, RdpFileStage::Idle, 4096), window, cx);
            assert!(view.transfer_activity().is_some());
        });
        cx.run_until_parked();
        cx.background_executor.advance_clock(Duration::from_secs(5));
        cx.run_until_parked();
        desktop.read_with(cx, |view, _| {
            assert!(view.transfer_activity().is_none());
            assert!(view.clipboard.files_ready());
            assert!(view.clipboard.feedback_text().is_none());
        });
    }

    #[gpui::test]
    fn fullscreen_transfer_indicator_only_tracks_file_reads(app: &mut gpui::TestAppContext) {
        let (view, cx, _session) = test_support::connected_desktop(app);
        let revision = view.update_in(cx, |v, window, cx| {
            window.toggle_fullscreen();
            v.fullscreen = true;
            v.toolbar_pinned = true;
            offer_files(v, window, cx, false, RdpClipboardEvent::PasteSent)
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("rdp-transfer-progress").is_none());
        for (stage, visible) in [
            (RdpFileStage::Reading, true),
            (RdpFileStage::Released, false),
        ] {
            view.update_in(cx, |v, w, cx| {
                v.handle_event(transfer(revision, stage, 2048), w, cx)
            });
            cx.run_until_parked();
            assert_eq!(cx.debug_bounds("rdp-transfer-progress").is_some(), visible);
        }
    }

    #[gpui::test]
    fn fullscreen_transfer_progress_opens_details_without_sending_a_desktop_click(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx, _session) = test_support::connected_desktop(app);
        let revision = view.update_in(cx, |v, window, cx| {
            window.toggle_fullscreen();
            v.fullscreen = true;
            v.toolbar_pinned = true;
            let revision = offer_files(v, window, cx, false, RdpClipboardEvent::PasteSent);
            v.handle_event(transfer(revision, RdpFileStage::Reading, 2048), window, cx);
            revision
        });
        cx.run_until_parked();
        let button = cx.debug_bounds("rdp-transfer-progress").unwrap().center();
        cx.simulate_mouse_down(button, gpui::MouseButton::Left, Default::default());
        view.read_with(cx, |v, _| assert!(v.pressed_buttons.is_empty()));
        cx.simulate_mouse_up(button, gpui::MouseButton::Left, Default::default());
        cx.run_until_parked();
        assert!(cx.debug_bounds("rdp-active-transfer").is_some());
        view.update_in(cx, |v, window, cx| {
            assert!(v.menu_focus.is_focused(window));
            v.handle_event(transfer(revision, RdpFileStage::Reading, 4096), window, cx);
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("rdp-active-transfer").is_some());
        cx.simulate_keystrokes("escape");
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("escape").unwrap(),
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("rdp-transfer-progress").is_some());
        view.read_with(cx, |v, _| assert!(v.clipboard.files_ready()));
    }

    #[gpui::test]
    fn fullscreen_feedback_follows_the_connection_bar_and_releases_the_taskbar(
        app: &mut gpui::TestAppContext,
    ) {
        use gpui::px;
        let (view, cx, _session) = test_support::connected_desktop(app);
        view.update_in(cx, |v, window, cx| {
            window.toggle_fullscreen();
            v.fullscreen = true;
            v.toolbar_visible = false;
            v.toolbar_pinned = false;
            v.clipboard.feedback = Some(clipboard::Feedback::RemoteEmpty);
            cx.notify();
        });
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("rdp-dismiss").is_none(),
            "no controls over the remote taskbar"
        );
        let mark = cx.debug_bounds("rdp-feedback-indicator").unwrap();
        cx.simulate_mouse_move(mark.center(), None, Default::default());
        cx.run_until_parked();
        view.read_with(cx, |view, _| {
            assert!(!view.toolbar_visible, "the indicator is passive")
        });
        view.update_in(cx, |v, _, cx| {
            v.set_fullscreen_bar_position(0., cx);
            v.show_fullscreen_bar(cx);
        });
        cx.run_until_parked();
        let close = cx.debug_bounds("rdp-dismiss").unwrap();
        let exit = cx.debug_bounds("rdp-exit-fullscreen").unwrap();
        assert!(close.top() >= exit.bottom() && close.top() < exit.bottom() + px(32.));
        assert!((close.center().x - exit.center().x).abs() < px(24.));
        view.update_in(cx, |v, _, cx| v.set_fullscreen_bar_position(1., cx));
        cx.run_until_parked();
        assert!(cx.debug_bounds("rdp-dismiss").unwrap().left() > close.left());
    }

    #[gpui::test]
    fn fullscreen_dismissal_only_removes_the_visible_message(app: &mut gpui::TestAppContext) {
        let (view, cx, _session) = test_support::connected_desktop(app);
        cx.update(|window, cx| {
            window.toggle_fullscreen();
            view.update(cx, |view, cx| {
                view.fullscreen = true;
                view.toolbar_visible = false;
                view.toolbar_pinned = false;
                view.notice = Some(i18n_key::RDP_RELATIVE_MOUSE_HELP);
                view.clipboard.feedback = Some(clipboard::Feedback::RemoteEmpty);
                view.handle_event(
                    RdpEvent::RequestRejected(rustterm::rdp::RdpError::InputBusy),
                    window,
                    cx,
                );
                assert!(view.notice.is_some() && view.clipboard.feedback.is_some());
                view.handle_event(
                    RdpEvent::Logon(Some(rustrdp::LogonNotification::Busy(42))),
                    window,
                    cx,
                );
            });
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("rdp-feedback-indicator").is_some());
        view.update_in(cx, |this, _, cx| this.show_fullscreen_bar(cx));
        cx.run_until_parked();
        for remaining in [3, 2] {
            let button = cx
                .debug_bounds("rdp-dismiss")
                .expect("fullscreen feedback")
                .center();
            cx.simulate_mouse_down(button, gpui::MouseButton::Left, Default::default());
            cx.update(|_, cx| assert!(view.read(cx).pressed_buttons.is_empty()));
            cx.simulate_mouse_up(button, gpui::MouseButton::Left, Default::default());
            cx.run_until_parked();
            if remaining == 3 {
                assert!(cx.debug_bounds("rdp-dismiss").unwrap().contains(&button));
                crate::app::second_click(cx, button);
            }
            cx.update(|window, cx| {
                let view = view.read(cx);
                assert!(view.error.is_none());
                assert_eq!(view.logon.is_some(), remaining == 3);
                assert!(view.notice.is_some() && view.clipboard.feedback.is_some());
                assert!(view.focus.is_focused(window));
                assert!(view.pressed_buttons.is_empty());
            });
        }
        cx.background_executor.advance_clock(Duration::from_secs(7));
        cx.run_until_parked();
        cx.update(|_, cx| {
            let view = view.read(cx);
            assert!(view.notice.is_none());
            assert!(view.clipboard.feedback.is_some());
        });
    }

    #[gpui::test]
    fn holding_dismiss_on_a_clipboard_progress_message_cannot_hide_a_new_error(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx, _session) = test_support::connected_desktop(app);
        view.update_in(cx, |view, window, cx| {
            window.toggle_fullscreen();
            view.fullscreen = true;
            view.clipboard.operation =
                Some(clipboard::Operation::Receive(clipboard::ContentKind::Text));
            view.clipboard.feedback = Some(clipboard::Feedback::Requesting);
            cx.notify();
        });
        cx.run_until_parked();
        let close = cx.debug_bounds("rdp-dismiss").unwrap().center();
        cx.simulate_mouse_down(close, gpui::MouseButton::Left, Default::default());
        view.update(&mut cx.cx, |view, cx| {
            view.clipboard.feedback = Some(clipboard::Feedback::Rejected(
                rustterm::rdp::RdpError::ClipboardUnavailable,
            ));
            cx.notify();
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("rdp-dismiss").unwrap().contains(&close));
        assert!(cx.debug_bounds("rdp-retry").is_some());
        cx.simulate_mouse_up(close, gpui::MouseButton::Left, Default::default());
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("rdp-retry").is_some(),
            "the new error was dismissed"
        );
        cx.simulate_mouse_down(close, gpui::MouseButton::Left, Default::default());
        view.update(&mut cx.cx, |_, cx| cx.notify());
        cx.run_until_parked();
        cx.simulate_mouse_up(close, gpui::MouseButton::Left, Default::default());
        cx.run_until_parked();
        assert!(cx.debug_bounds("rdp-feedback").is_none());
    }

    #[gpui::test]
    fn releasing_a_desktop_drag_over_the_notice_finishes_only_the_drag(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx, _session) = test_support::connected_desktop(app);
        cx.update(|window, cx| {
            window.toggle_fullscreen();
            view.update(cx, |view, cx| {
                view.fullscreen = true;
                view.control = control::KeyboardControl::Limited(Message::new(
                    i18n_key::RDP_THE_DESKTOP_DID_NOT_GRANT_EXCLUSIVE_KEYBOARD_CONTROL,
                ));
                view.notice = Some(i18n_key::RDP_RELATIVE_MOUSE_HELP);
                cx.notify();
            });
        });
        cx.run_until_parked();
        let close = cx.debug_bounds("rdp-dismiss").unwrap().center();
        let desktop = cx.update(|_, cx| view.read(cx).bounds.unwrap().center());
        cx.simulate_mouse_down(desktop, gpui::MouseButton::Left, Default::default());
        cx.update(|_, cx| assert!(!view.read(cx).pressed_buttons.is_empty()));
        cx.simulate_mouse_move(close, Some(gpui::MouseButton::Left), Default::default());
        cx.simulate_mouse_up(close, gpui::MouseButton::Left, Default::default());
        cx.run_until_parked();
        cx.update(|_, cx| {
            let view = view.read(cx);
            assert!(view.pressed_buttons.is_empty());
            assert!(view.physical_buttons.is_empty());
            assert!(view.notice.is_some());
        });
    }

    #[gpui::test]
    fn retry_is_only_offered_for_a_remote_clipboard_read(app: &mut gpui::TestAppContext) {
        use clipboard::{ContentKind, Feedback, Operation};
        let (view, cx, _session) = test_support::connected_desktop(app);
        cx.update(|window, cx| {
            window.toggle_fullscreen();
            view.update(cx, |view, cx| {
                view.fullscreen = true;
                view.clipboard.operation = Some(Operation::Send(ContentKind::Text));
                view.clipboard.feedback = Some(Feedback::Rejected(
                    rustterm::rdp::RdpError::ClipboardUnavailable,
                ));
                cx.notify();
            })
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("rdp-feedback").is_some());
        assert!(cx.debug_bounds("rdp-retry").is_none());
        view.update(&mut cx.cx, |view, cx| {
            view.clipboard.operation = Some(Operation::Receive(ContentKind::Text));
            cx.notify();
        });
        cx.run_until_parked();
        let retry = cx.debug_bounds("rdp-retry").unwrap();
        cx.simulate_click(retry.center(), Default::default());
        cx.run_until_parked();
        let request = cx.update(|window, cx| {
            let view = view.read(cx);
            assert!(view.focus.is_focused(window));
            assert!(view.clipboard.awaiting_copy_offer());
            view.clipboard.revision()
        });
        cx.simulate_click(retry.center(), Default::default());
        cx.run_until_parked();
        cx.update(|_, cx| assert_eq!(view.read(cx).clipboard.revision(), request));
    }
}
