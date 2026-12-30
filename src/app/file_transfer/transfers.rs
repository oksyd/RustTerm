//! The file list is independent of the dispatch order. Every action uses a stable job ID.
use super::*;

fn comparison_path(path: &str, other: &str) -> String {
    let shared = path
        .chars()
        .zip(other.chars())
        .take_while(|(a, b)| a == b)
        .count();
    if shared > 12 && path != other {
        let start = path
            .char_indices()
            .nth(shared - 5)
            .map_or(0, |(pos, _)| pos);
        format!("…{}", escaped_name(&path[start..]))
    } else {
        escaped_name(path).into_owned()
    }
}

fn comparison_row(
    id: &'static str,
    label: &'static str,
    path: &str,
    other: &str,
    size: Option<u64>,
    modified: Option<u64>,
) -> impl IntoElement + use<> {
    let bytes = size.map(|n| format!("{n} B")).unwrap_or_else(|| "—".into());
    let size = size.map(format_bytes).unwrap_or_else(|| "—".into());
    let time = ui::file_sort::modified_time(modified, false);
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .tooltip(ui::hint(format!(
            "{}\n{bytes} · {time}",
            escaped_name(path)
        )))
        .min_w_0()
        .flex()
        .line_height(px(14.))
        .gap_1()
        .child(
            div()
                .w(px(50.))
                .flex_shrink_0()
                .text_color(rgb(ui::colors().muted))
                .child(tr(label)),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .child(comparison_path(path, other)),
        )
        .child(
            div()
                .min_w(px(65.))
                .flex_shrink_0()
                .whitespace_nowrap()
                .text_right()
                .child(size),
        )
        .child(
            div()
                .min_w(px(106.))
                .flex_shrink_0()
                .whitespace_nowrap()
                .text_right()
                .child(time),
        )
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum TransferPage {
    Queue,
    Failed,
    History,
}

#[derive(Default)]
pub(super) struct TransferList {
    scroll: UniformListScrollHandle,
    order: Vec<usize>,
}

impl TransferList {
    fn update(&mut self, ids: impl ExactSizeIterator<Item = usize> + Clone) {
        let scroll = &self.scroll.0.borrow().base_handle;
        let viewport = ui::RowViewport::read(scroll, FILE_ROW_HEIGHT);
        let visible = &self.order[viewport.anchor_rows(self.order.len())];
        let offset = viewport.restore(
            ids.len(),
            visible
                .iter()
                .map(|&job| ids.clone().position(|id| id == job)),
        );
        if offset != viewport.offset {
            scroll.set_offset(gpui::point(px(0.), px(-offset)));
        }
        self.order.clear();
        self.order.extend(ids);
    }
}

pub(super) enum TransferReveal {
    Pending(usize),
    Visible(Highlight),
}

impl TransferPage {
    const ALL: [Self; 3] = [Self::Queue, Self::Failed, Self::History];

    pub(super) fn of(row: &TransferRow) -> Self {
        match row.progress.state {
            SftpTransferState::Running
            | SftpTransferState::Queued
            | SftpTransferState::Conflict(_) => Self::Queue,
            SftpTransferState::Failed(_) => Self::Failed,
            SftpTransferState::Completed(_) | SftpTransferState::Cancelled => Self::History,
        }
    }

    fn label(self) -> (&'static str, Icon, &'static str) {
        match self {
            Self::Queue => ("transfer-queue", Icon::Pulse, i18n_key::SFTP_QUEUE),
            Self::Failed => (
                "transfer-failures",
                Icon::Warning,
                i18n_key::SFTP_TRANSFER_FAILED,
            ),
            Self::History => ("transfer-history", Icon::History, i18n_key::SFTP_HISTORY),
        }
    }

    pub(super) fn indices(self, rows: &[TransferRow]) -> Vec<usize> {
        let mut indices: Vec<_> = rows
            .iter()
            .enumerate()
            .filter_map(|(index, row)| (Self::of(row) == self).then_some(index))
            .collect();
        match self {
            Self::Queue => indices
                .sort_by_key(|&i| !matches!(rows[i].progress.state, SftpTransferState::Running)),
            Self::History => indices.sort_by_key(|&i| std::cmp::Reverse(rows[i].history_order)),
            Self::Failed => {}
        }
        indices
    }
}

/// Freeze the choice before asking for consent. Only an explicit single-item
/// action can restart a cancelled transfer or discard a resume plan.
enum Retry {
    Failures(Vec<usize>),
    Resume(usize),
    Restart(usize),
}

impl Retry {
    fn label(&self) -> &'static str {
        match self {
            Self::Failures(_) => i18n_key::SFTP_RETRY_FAILED,
            Self::Resume(_) => i18n_key::SFTP_RESUME_INTERRUPTED_TRANSFER,
            Self::Restart(_) => i18n_key::SFTP_RESTART_TRANSFER,
        }
    }

    fn ids(&self) -> &[usize] {
        match self {
            Self::Failures(ids) => ids,
            Self::Resume(id) | Self::Restart(id) => std::slice::from_ref(id),
        }
    }

    fn apply(self, queue: &mut TransferQueue) -> bool {
        match self {
            Self::Failures(ids) => queue.retry_failed(&ids),
            Self::Resume(id) => queue.retry(id, true),
            Self::Restart(id) => queue.retry(id, false),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TransferAction {
    Name,
    Skip,
    Cancel,
    Resume,
    Restart,
    Details,
    Dismiss,
    ShowUpload,
}

impl TransferRow {
    fn pending_conflict(&self) -> Option<&SftpConflict> {
        match &self.progress.state {
            SftpTransferState::Conflict(conflict)
                if !self.cancel_requested && conflict.is_pending() =>
            {
                Some(conflict)
            }
            _ => None,
        }
    }

    /// Use the same decision at paint time and when a queued click arrives.
    fn actions(&self, view: &FileTransferView, cx: &App) -> impl Iterator<Item = TransferAction> {
        use TransferAction::*;
        let connected = view.client.is_connected();
        let waiting = self.waiting_for_name();
        let failed = matches!(self.progress.state, SftpTransferState::Failed(_));
        let retry =
            connected && (failed || matches!(self.progress.state, SftpTransferState::Cancelled));
        let cancel = !waiting && !self.cancel_requested && !finished(&self.progress.state);
        let can_change_focus = || {
            view.session_unavailable().is_none()
                && !view.editing_path(cx)
                && !view.has_pending_input(cx)
        };
        [
            (waiting && can_change_focus()).then_some(Name),
            waiting.then_some(Skip),
            cancel.then_some(Cancel),
            (retry && self.transfer.is_some()).then_some(Resume),
            retry.then_some(Restart),
            failed.then_some(Details),
            failed.then_some(Dismiss),
            (self.uploaded_name().is_some() && can_change_focus()).then_some(ShowUpload),
        ]
        .into_iter()
        .flatten()
    }
}

impl TransferAction {
    fn button(self, id: usize, cx: &Context<FileTransferView>) -> impl IntoElement {
        let (name, icon, label) = match self {
            Self::Name => ("name-download", Icon::Edit, i18n_key::SFTP_NAME_DOWNLOAD),
            Self::Skip => ("skip-download", Icon::Close, i18n_key::SFTP_SKIP),
            Self::Cancel => (
                "cancel-transfer",
                Icon::Stop,
                i18n_key::TERMINAL_CANCEL_TRANSFER,
            ),
            Self::Resume => ("retry-transfer", Icon::Resume, Retry::Resume(id).label()),
            Self::Restart => (
                "restart-transfer",
                Icon::Refresh,
                Retry::Restart(id).label(),
            ),
            Self::Details => (
                "transfer-error",
                Icon::Warning,
                i18n_key::TERMINAL_VIEW_ERROR,
            ),
            Self::Dismiss => (
                "dismiss-failed-transfer",
                Icon::Close,
                i18n_key::SFTP_DISMISS_FAILURE,
            ),
            Self::ShowUpload => ("show-upload", Icon::Folder, i18n_key::SFTP_SHOW_UPLOAD),
        };
        icon_button((name, id), icon, label)
            .debug_selector(move || format!("{name}-{id}"))
            .on_click(ui::first_click(cx, move |view, window, cx| {
                view.activate_transfer_action(self, id, window, cx);
            }))
    }
}

impl FileTransferView {
    pub(super) fn select_transfer_page(&mut self, page: TransferPage, target: Option<usize>) {
        if page == self.transfer_page && target.is_none() {
            return;
        }
        self.transfer_page = page;
        self.revealed_transfer = target.map(TransferReveal::Pending);
    }

    pub(in crate::app) fn reveal_transfer(&mut self, id: usize, cx: &mut Context<Self>) {
        let Some(row) = self.queue.rows.iter().find(|row| row.id == id) else {
            return;
        };
        let page = TransferPage::of(row);
        if row.pending_conflict().is_some() && self.reviewing_conflict != Some(id) {
            self.reviewing_conflict = Some(id);
            self.apply_conflict = None;
            cx.emit(FileTransferEvent::Updated);
        }
        self.transfers_collapsed = false;
        self.select_transfer_page(page, Some(id));
        cx.notify();
    }

    pub(super) fn queue_actions_allowed(&self) -> bool {
        !self.closed
            && !self.prompt_pending
            && !self.prompts.is_busy()
            && !self.prompts.is_blocked()
    }

    pub(super) fn pending_conflict(&self) -> Option<(&TransferRow, &SftpConflict)> {
        if !self.client.is_connected() {
            return None;
        }
        let mut first = None;
        for row in &self.queue.rows {
            if let Some(conflict) = row.pending_conflict() {
                if self.reviewing_conflict == Some(row.id) {
                    return Some((row, conflict));
                }
                first.get_or_insert((row, conflict));
            }
        }
        first
    }

    /// A second batch may reach a collision while the first question is being read.
    /// Keep the visible job pinned, but never carry consent to another question.
    pub(super) fn sync_conflict_review(&mut self) -> bool {
        let current = self.pending_conflict();
        let job = current.map(|(row, _)| row.id);
        let reset = self.apply_conflict.is_some()
            && self.apply_conflict.as_ref() != current.map(|(_, question)| question);
        if reset {
            self.apply_conflict = None;
        }
        let changed = self.reviewing_conflict != job;
        self.reviewing_conflict = job;
        reset || changed
    }

    fn render_conflict(&self, cx: &Context<Self>) -> Option<gpui::Stateful<gpui::Div>> {
        let (row, conflict) = self.pending_conflict()?;
        let incoming = &conflict.incoming;
        let existing = &conflict.existing;
        let target = existing.path.as_ref();
        let filename = match row.direction {
            Direction::Upload => target.rsplit('/').next(),
            Direction::Download => std::path::Path::new(target)
                .file_name()
                .and_then(|s| s.to_str()),
        };
        let name = escaped_name(filename.unwrap_or(target)).into_owned();
        let operation = match row.direction {
            Direction::Upload => i18n_key::SFTP_CONFLICT_UPLOAD,
            Direction::Download => i18n_key::SFTP_CONFLICT_DOWNLOAD,
        };
        let nested = match (&row.direction, &row.local) {
            (Direction::Upload, _) => row.remote != target,
            (Direction::Download, LocalTarget::Ready(path)) => path.to_string_lossy() != target,
            _ => false,
        };
        let multiple = nested
            || self.queue.rows.iter().any(|other| {
                other.id != row.id
                    && other.batch == row.batch
                    && other.policy == row.policy
                    && !finished(&other.progress.state)
            });
        let checked = self.apply_conflict.as_ref() == Some(conflict);
        let mut actions = div()
            .flex()
            .flex_wrap()
            .gap_1()
            .child(self.conflict_button(conflict, SftpDecision::KeepBoth, cx))
            .child(self.conflict_button(conflict, SftpDecision::Skip, cx));
        actions = match conflict.kind {
            SftpConflictKind::File => {
                actions.child(self.conflict_button(conflict, SftpDecision::Replace, cx))
            }
            SftpConflictKind::Directory => {
                actions.child(self.conflict_button(conflict, SftpDecision::Merge, cx))
            }
            SftpConflictKind::Incompatible => actions,
        };
        Some(
            div()
                .id(("sftp-conflict-card", row.id))
                .flex()
                .flex_col()
                .flex_shrink_0()
                .min_w_0()
                .gap(px(2.))
                .px_2()
                .py_1()
                .bg(rgb(ui::colors().raised))
                .text_size(px(11.))
                .child(
                    div()
                        .id("sftp-conflict-target")
                        .tooltip(ui::hint(escaped_name(target).into_owned()))
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_color(rgb(ui::colors().warning))
                                .child(tr(operation)),
                        )
                        .child(div().flex_1().min_w_0().truncate().child(name))
                        .when(multiple, |card| {
                            let pending = conflict.clone();
                            card.child(
                                ui::checkbox(
                                    "sftp-conflict-apply",
                                    i18n_key::SFTP_APPLY_BATCH,
                                    checked,
                                )
                                .flex_shrink_0()
                                .on_click(cx.listener(
                                    move |view, _, _, cx| {
                                        if view.queue_actions_allowed()
                                            && view
                                                .pending_conflict()
                                                .is_some_and(|(_, current)| *current == pending)
                                        {
                                            view.apply_conflict =
                                                (!checked).then(|| pending.clone());
                                            cx.notify();
                                        }
                                    },
                                )),
                            )
                        }),
                )
                .child(comparison_row(
                    "sftp-conflict-incoming",
                    i18n_key::SFTP_CONFLICT_INCOMING,
                    &incoming.path,
                    target,
                    incoming.size,
                    incoming.modified,
                ))
                .child(comparison_row(
                    "sftp-conflict-existing",
                    i18n_key::SFTP_CONFLICT_EXISTING,
                    target,
                    &incoming.path,
                    existing.size,
                    existing.modified,
                ))
                .child(actions),
        )
    }

    fn conflict_button(
        &self,
        conflict: &SftpConflict,
        choice: SftpDecision,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let (id, label, style) = match choice {
            SftpDecision::KeepBoth => (
                "sftp-conflict-keep",
                i18n_key::SFTP_KEEP_BOTH,
                ButtonStyle::Primary,
            ),
            SftpDecision::Skip => (
                "sftp-conflict-skip",
                i18n_key::SFTP_SKIP,
                ButtonStyle::Neutral,
            ),
            SftpDecision::Replace => (
                "sftp-conflict-overwrite",
                i18n_key::SFTP_OVERWRITE,
                ButtonStyle::Danger,
            ),
            SftpDecision::Merge => (
                "sftp-conflict-merge",
                i18n_key::SFTP_MERGE,
                ButtonStyle::Neutral,
            ),
        };
        let pending = conflict.clone();
        text_button(id, label, style)
            .debug_selector(move || id.to_owned())
            .tab_index(0)
            .on_click(ui::first_click(cx, move |view, _, cx| {
                if !view.queue_actions_allowed()
                    || !view
                        .pending_conflict()
                        .is_some_and(|(_, current)| *current == pending)
                {
                    return;
                }
                let apply = view.apply_conflict.take().as_ref() == Some(&pending);
                if pending.answer(choice, apply) {
                    view.poll_transfers(cx);
                }
                cx.notify();
            }))
    }

    fn activate_transfer_action(
        &mut self,
        action: TransferAction,
        id: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.queue_actions_allowed() {
            return;
        }
        let Some(row) = self.queue.rows.iter().find(|row| row.id == id) else {
            return;
        };
        if !row.actions(self, cx).any(|available| available == action) {
            return;
        }
        match action {
            TransferAction::Name => self.edit_download_name(id, window, cx),
            TransferAction::Skip => self.skip_download(id, window, cx),
            TransferAction::Cancel => {
                self.queue.cancel(id);
                self.sync_conflict_review();
                cx.emit(FileTransferEvent::Updated);
                cx.notify();
            }
            TransferAction::Resume => self.retry_transfer(Retry::Resume(id), window, cx),
            TransferAction::Restart => self.retry_transfer(Retry::Restart(id), window, cx),
            TransferAction::Details => self.show_transfer_error(id, window, cx),
            TransferAction::ShowUpload => self.reveal_upload(
                remote_parent(&row.remote),
                row.displayed_name().to_owned(),
                cx,
            ),
            TransferAction::Dismiss => {
                self.queue.dismiss_failed(id);
                cx.emit(FileTransferEvent::Updated);
                cx.notify();
            }
        }
    }

    fn retry_transfer(&mut self, retry: Retry, window: &mut Window, cx: &mut Context<Self>) {
        if !self.queue_actions_allowed() || !self.client.is_connected() || retry.ids().is_empty() {
            return;
        }
        let mut overwrites = self
            .queue
            .rows
            .iter()
            .filter(|row| {
                retry.ids().contains(&row.id)
                    && (row.policy == SftpConflictPolicy::Overwrite
                        || !matches!(retry, Retry::Restart(_))
                            && row
                                .transfer
                                .as_ref()
                                .is_some_and(SftpTransfer::has_replacements))
            })
            .peekable();
        if overwrites.peek().is_none() {
            self.submit_retry(retry, cx);
            return;
        }
        let mut detail = rustterm::trf!(i18n_key::SFTP_RETRY_OVERWRITE, count = retry.ids().len());
        for row in overwrites.by_ref().take(5) {
            detail.push_str("\n\n");
            detail.push_str(&row.path_hint());
        }
        let more = overwrites.count();
        if more > 0 {
            detail.push_str(&rustterm::trf!(
                i18n_key::SFTP_ADDITIONAL_ITEM_COUNT,
                count = more
            ));
        }
        self.confirm_queue_action(
            retry.label(),
            &detail,
            [
                gpui::PromptButton::cancel(tr(i18n_key::COMMON_CANCEL)),
                gpui::PromptButton::new(tr(i18n_key::COMMON_RETRY)),
            ],
            window,
            cx,
            move |view, _, cx| view.submit_retry(retry, cx),
        );
    }

    fn request_cancel_all(
        &mut self,
        targets: &[usize],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.queue_actions_allowed()
            || !self.queue.cancellable_ids().eq(targets.iter().copied())
        {
            return;
        }
        let ids = targets.iter().copied().collect::<BTreeSet<_>>();
        let detail = rustterm::trf!(i18n_key::SFTP_CANCEL_BATCH_CONFIRMATION, count = ids.len());
        self.confirm_queue_action(
            i18n_key::TERMINAL_CANCEL_ALL_UNFINISHED_TRANSFERS,
            &detail,
            [
                gpui::PromptButton::cancel(tr(i18n_key::SFTP_KEEP_TRANSFERRING)),
                gpui::PromptButton::new(tr(i18n_key::SFTP_CANCEL_ALL)),
            ],
            window,
            cx,
            move |view, window, cx| {
                if let Some(NameEditor {
                    action: NameAction::Download { id, .. },
                    ..
                }) = &view.editor
                    && ids.contains(id)
                {
                    view.close_name_editor(window, cx);
                }
                view.queue.cancel_selected(&ids);
                cx.emit(FileTransferEvent::Updated);
            },
        );
    }

    fn confirm_queue_action(
        &mut self,
        title: &'static str,
        detail: &str,
        buttons: [gpui::PromptButton; 2],
        window: &mut Window,
        cx: &mut Context<Self>,
        apply: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let Some(permit) = self.queue_prompt_permit(cx) else {
            return;
        };
        let generation = self.generation;
        self.prompt_pending = true;
        let result = window.prompt(
            PromptLevel::Warning,
            tr(title),
            Some(&self.terminal.read(cx).operation_detail(detail)),
            &buttons,
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            let accepted = result.await == Ok(1);
            crate::app::interaction::update_origin(&this, cx, |view, window, cx| {
                if view.generation != generation {
                    return;
                }
                view.prompt_pending = false;
                let valid = permit.is_valid();
                drop(permit);
                if accepted && valid && view.queue_actions_allowed() {
                    apply(view, window, cx);
                }
                view.refresh_completed_uploads(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn submit_retry(&mut self, retry: Retry, cx: &mut Context<Self>) {
        let target = retry.ids().first().copied();
        if self.queue_actions_allowed()
            && self.client.is_connected()
            && retry.apply(&mut self.queue)
        {
            self.drive_queue(target, cx);
        }
    }

    fn reveal_download_button(
        id: impl Into<gpui::ElementId>,
        location: &DownloadLocation,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let location = location.clone();
        icon_button(id, Icon::Folder, download_location::label(&location))
            .tab_index(0)
            .on_click(cx.listener(move |this, _, _, cx| {
                if this.queue_actions_allowed() {
                    download_location::show_from(&location, cx, |this, error| {
                        this.error = Some(error)
                    });
                }
            }))
    }

    fn page_button(
        &self,
        page: TransferPage,
        count: usize,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let (id, icon, label) = page.label();
        let selected = self.transfer_page == page;
        let color = match (page, selected) {
            (TransferPage::Failed, _) => ui::colors().danger,
            (_, true) => ui::colors().accent,
            _ => ui::colors().muted,
        };
        div()
            .id(id)
            .debug_selector(move || id.into())
            .tab_index(0)
            .flex()
            .items_center()
            .h_full()
            .gap_1()
            .px_1()
            .cursor_pointer()
            .text_color(rgb(color))
            .hover(|style| style.bg(rgb(ui::colors().hover)))
            .focus(|style| style.bg(rgb(ui::colors().selected)))
            .when(selected, |tab| tab.border_b_2().border_color(rgb(color)))
            .tooltip(ui::hint(tr(label)))
            .child(ui::icon(icon).size(px(13.)).text_color(rgb(color)))
            .when(selected, |button| {
                button.child(div().min_w_0().truncate().child(tr(label)))
            })
            .child(count.to_string())
            .on_click(cx.listener(move |view, _, _, cx| {
                view.transfers_collapsed = false;
                view.select_transfer_page(page, None);
                cx.notify();
            }))
    }

    fn transfer_header(&self, pages: &[(TransferPage, usize)], cx: &Context<Self>) -> gpui::Div {
        let (glyph, label) = if self.transfers_collapsed {
            (Icon::ChevronUp, i18n_key::SFTP_EXPAND_TRANSFERS)
        } else {
            (Icon::ChevronDown, i18n_key::SFTP_COLLAPSE_TRANSFERS)
        };
        let mut header = div()
            .h(px(FILE_ROW_HEIGHT))
            .flex_shrink_0()
            .px(px(6.))
            .flex()
            .items_center()
            .gap_1()
            .border_t_1()
            .border_color(rgb(ui::colors().border))
            .bg(rgb(ui::colors().surface))
            .text_size(px(11.))
            .child(
                icon_button("toggle-file-transfers", glyph, label)
                    .debug_selector(|| "toggle-file-transfers".into())
                    .size(px(ui::metrics::CONTROL_COMPACT))
                    .tab_index(0)
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.transfers_collapsed = !view.transfers_collapsed;
                        cx.notify();
                    })),
            );
        if let &[(page, count)] = pages {
            let label = match page {
                TransferPage::Queue => {
                    rustterm::trf!(i18n_key::SFTP_TRANSFER_ITEM_COUNT, count = count)
                }
                TransferPage::Failed => {
                    rustterm::trf!(i18n_key::SFTP_FAILED_TRANSFER_COUNT, count = count)
                }
                TransferPage::History => self
                    .batch_label()
                    .unwrap_or_else(|| format!("{} · {count}", tr(i18n_key::SFTP_HISTORY))),
            };
            header = header.child(div().flex_1().min_w_0().truncate().child(label));
        } else {
            for &(page, count) in pages {
                header = header.child(self.page_button(page, count, cx));
            }
            header = header.child(div().flex_1());
        }
        if self.transfers_collapsed {
            return header;
        }
        match self.transfer_page {
            TransferPage::Queue => {
                let ids: Vec<_> = self.queue.cancellable_ids().collect();
                if ids.len() < 2 {
                    return header;
                }
                header.child(
                    text_button(
                        ("cancel-all-transfers", gpui::hash(&ids)),
                        i18n_key::SFTP_CANCEL_ALL,
                        ButtonStyle::Neutral,
                    )
                    .debug_selector(|| "cancel-all-transfers".into())
                    .flex_shrink_0()
                    .min_h(px(ui::metrics::CONTROL_COMPACT))
                    .px_1()
                    .py_0()
                    .text_size(px(11.))
                    .tooltip(ui::hint(tr(
                        i18n_key::TERMINAL_CANCEL_ALL_UNFINISHED_TRANSFERS,
                    )))
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.request_cancel_all(&ids, window, cx)
                    })),
                )
            }
            TransferPage::Failed if self.client.is_connected() => {
                let ids: Vec<_> = self.queue.failed_jobs().map(|row| row.id).collect();
                if ids.len() < 2 {
                    return header;
                }
                // A failure arriving mid-click changes the batch and needs a fresh press.
                header.child(
                    icon_button(
                        ("retry-failed-transfers", gpui::hash(&ids)),
                        Icon::Refresh,
                        i18n_key::SFTP_RETRY_FAILED,
                    )
                    .debug_selector(|| "retry-failed-transfers".into())
                    .tab_index(0)
                    .when(self.wide || pages.len() == 1, |button| {
                        button
                            .w_auto()
                            .px_2()
                            .gap_1()
                            .text_size(px(11.))
                            .child(tr(i18n_key::SFTP_RETRY_FAILED))
                    })
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.retry_transfer(Retry::Failures(ids.clone()), window, cx);
                    })),
                )
            }
            TransferPage::History => {
                let folder = self.batch_label().and_then(|_| {
                    batch_download_folder(
                        self.latest_batch()
                            .filter_map(TransferRow::download_location),
                    )
                });
                header.when_some(folder.as_ref(), |header, location| {
                    header.child(Self::reveal_download_button(
                        "show-download-batch",
                        location,
                        cx,
                    ))
                })
            }
            _ => header,
        }
    }

    fn latest_batch(&self) -> impl Iterator<Item = &TransferRow> {
        self.queue
            .rows
            .iter()
            .filter(|row| Some(row.batch) == self.queue.summary_batch)
    }

    fn batch_label(&self) -> Option<String> {
        let (files, skipped) =
            completed_batch_counts(self.latest_batch().map(|row| &row.progress.state))?;
        Some(rustterm::trf!(
            i18n_key::SFTP_LATEST_BATCH,
            result = transfer_counts(files, skipped)
        ))
    }

    pub(super) fn render_transfers(&mut self, cx: &mut Context<Self>) -> gpui::Div {
        let pages: Vec<_> = TransferPage::ALL
            .into_iter()
            .filter_map(|page| {
                let count = self
                    .queue
                    .rows
                    .iter()
                    .filter(|row| TransferPage::of(row) == page)
                    .count();
                (count > 0).then_some((page, count))
            })
            .collect();
        self.transfer_lists
            .retain(|page, _| pages.iter().any(|(active, _)| active == page));
        // A job can finish or fail before its first paint, especially while
        // folded. Follow its ID only until it is shown or the user picks a page.
        if let Some(TransferReveal::Pending(id)) = self.revealed_transfer
            && let Some(row) = self.queue.rows.iter().find(|row| row.id == id)
        {
            self.transfer_page = TransferPage::of(row);
        } else if !pages.iter().any(|(page, _)| *page == self.transfer_page)
            && let Some(&(page, _)) = pages.first()
        {
            self.select_transfer_page(page, None);
        }
        // Conflict decisions must remain available even when the row list is folded.
        let dock = self
            .keep_editor_focus(div(), cx)
            .flex()
            .flex_col()
            .min_h_0()
            .min_w_0()
            .child(self.transfer_header(&pages, cx))
            .children(self.render_conflict(cx));
        if self.transfers_collapsed {
            return dock;
        }
        let indices = self.transfer_page.indices(&self.queue.rows);
        let page = self.transfer_lists.entry(self.transfer_page).or_default();
        page.update(indices.iter().map(|&i| self.queue.rows[i].id));
        if let Some(TransferReveal::Pending(id)) = self.revealed_transfer {
            self.revealed_transfer = page.order.iter().position(|&job| job == id).map(|index| {
                page.scroll
                    .scroll_to_item_strict(index, ScrollStrategy::Center);
                TransferReveal::Visible(Highlight::new(Source::Sftp(id), cx, |view| {
                    view.revealed_transfer = None;
                }))
            });
        }
        let count = indices.len();
        let list = uniform_list(
            "file-transfers",
            count,
            cx.processor(
                move |this, range: std::ops::Range<usize>, _, cx| -> Vec<AnyElement> {
                    range
                        .filter_map(|index| this.queue.rows.get(*indices.get(index)?))
                        .map(|row| this.render_transfer(row, cx))
                        .collect()
                },
            ),
        )
        .map(ui::preserve_scroll_axes)
        .w_full()
        .min_w_0()
        .h_full()
        .track_scroll(&page.scroll);
        dock.child(
            div()
                .relative()
                .min_w_0()
                .h(px(count.min(4) as f32 * FILE_ROW_HEIGHT))
                .min_h(px(FILE_ROW_HEIGHT))
                .pr(px(ui::SCROLLBAR_WIDTH))
                .child(list)
                .child(ui::scrollbars(
                    "sftp-transfers-scrollbar",
                    None,
                    Some(page.scroll.0.borrow().base_handle.clone()),
                )),
        )
    }

    fn render_transfer(&self, row: &TransferRow, cx: &mut Context<Self>) -> AnyElement {
        let id = row.id;
        let name = escaped_name(row.displayed_name()).into_owned();
        let detail = row.path_hint();
        let (state, color) = row.status();
        let conflict = row.pending_conflict();
        let reviewing = conflict.is_some() && self.reviewing_conflict == Some(id);
        let status = if !self.wide && matches!(row.progress.state, SftpTransferState::Failed(_)) {
            tr(i18n_key::SFTP_TRANSFER_FAILED).to_owned()
        } else {
            state.clone()
        };
        let (icon, direction) = match row.direction {
            Direction::Upload => (Icon::Upload, i18n_key::TERMINAL_UPLOAD),
            Direction::Download => (Icon::Download, i18n_key::TERMINAL_DOWNLOAD),
        };
        div()
            .id(("transfer", id))
            .when(reviewing, |row| row.bg(rgb(ui::colors().selected)))
            .when(
                matches!(&self.revealed_transfer, Some(TransferReveal::Visible(mark)) if mark.source == Source::Sftp(id)),
                |row| {
                    row.debug_selector(move || format!("revealed-file-transfer-{id}"))
                        .bg(rgb(ui::colors().selected))
                },
            )
            .w_full()
            .min_w_0()
            .h(px(FILE_ROW_HEIGHT))
            .flex()
            .items_center()
            .gap(px(4.))
            .px(px(6.))
            .child(
                div()
                    .id(("transfer-direction", id))
                    .flex_shrink_0()
                    .tooltip(ui::hint(tr(direction)))
                    .child(
                        ui::icon(icon)
                            .size(px(14.))
                            .text_color(rgb(ui::colors().muted)),
                    ),
            )
            .child(
                div()
                    .id(("transfer-name", id))
                    .debug_selector(move || format!("transfer-name-{id}"))
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(name)
                    .tooltip(ui::hint(detail)),
            )
            .child(if let Some(question) = conflict.filter(|_| !reviewing) {
                let question = question.clone();
                text_button(
                    ("review-conflict", id),
                    i18n_key::SFTP_REVIEW_CONFLICT,
                    ButtonStyle::Neutral,
                )
                .debug_selector(move || format!("review-conflict-{id}"))
                .tab_index(0)
                .on_click(cx.listener(move |view, _, _, cx| {
                    if view.queue_actions_allowed()
                        && view.client.is_connected()
                        && view
                            .queue
                            .rows
                            .iter()
                            .any(|row| row.id == id && row.pending_conflict() == Some(&question))
                    {
                        view.reveal_transfer(id, cx);
                    }
                }))
                .into_any_element()
            } else {
                div()
                    .max_w(gpui::relative(0.5))
                    .min_w_0()
                    .truncate()
                    .id(("transfer-state", id))
                    .tooltip(ui::hint(state))
                    .text_color(rgb(color))
                    .child(status)
                    .into_any_element()
            })
            .when_some(row.download_location(), |d, location| {
                d.child(Self::reveal_download_button(
                    ("show-download", id),
                    location,
                    cx,
                ))
            })
            .children(row.actions(self, cx).map(|action| action.button(id, cx)))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::comparison_path;

    #[test]
    fn conflict_paths_show_the_first_difference_even_after_a_long_common_prefix() {
        let incoming = "/共享目录/存档/2026/服务器甲/报表\n.txt";
        let existing = "/共享目录/存档/2026/服务器乙/报表\n.txt";
        let label = comparison_path(incoming, existing);
        assert!(label.starts_with('…') && label.contains('甲'));
        assert!(comparison_path(existing, incoming).contains('乙'));
        assert!(label.ends_with(r"报表\n.txt"));
        let drive = r"D:\work\doc.txt";
        assert_eq!(comparison_path(drive, "/docs/doc.txt"), drive);
    }
}
