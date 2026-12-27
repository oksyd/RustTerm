#[cfg(test)]
pub(super) mod interaction_tests;

use super::TerminalView;
use crate::app::{
    download_location as locations,
    file_transfer::format_bytes,
    local_picker::{self, Purpose},
    transfer::{self, Activity, Source},
    ui::{self, Icon, escaped_name},
};
use gpui::{AnyElement, Context, Window, div, prelude::*, px, rgb};
use rustterm::config::Uuid;
use rustterm::i18n::messages as i18n_key;
use rustterm::i18n::tr;
use rustterm::session::{
    DownloadLocation, Session, ZmodemDirection, ZmodemPhase, ZmodemProgress, ZmodemSelection,
    ZmodemStatus,
};
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct TransferFeedback {
    // The active connection can still be transferring while an older run is on screen.
    background: Option<(Uuid, ZmodemStatus)>,
    highlight: Option<transfer::Highlight>,
    visible_success: Option<((Uuid, u64), Instant)>,
    last_download: Option<(Uuid, u64, DownloadLocation)>,
}

impl TransferFeedback {
    fn expired(&mut self, visible: Option<(Uuid, u64, ZmodemPhase)>, now: Instant) -> Option<u64> {
        let Some((run, id, ZmodemPhase::Completed)) = visible else {
            self.visible_success = None;
            return None;
        };
        if let Some((transfer, deadline)) = self.visible_success
            && transfer == (run, id)
        {
            return (now >= deadline).then_some(id);
        }
        self.visible_success = Some(((run, id), now + Duration::from_secs(4)));
        None
    }
}

impl TerminalView {
    pub(in crate::app) fn transfer_activity(&self) -> Option<Activity> {
        let live = self.current_run()?.id();
        let (run, status) = self
            .transfer_feedback
            .background
            .as_ref()
            .or(self.zmodem.as_ref())
            .filter(|(run, _)| *run == live)?;
        let failed = matches!(
            status.phase,
            ZmodemPhase::Failed | ZmodemPhase::CompletedWithSkips
        );
        if !status.is_active() && !failed {
            return None;
        }
        let mut detail = transfer_label(status);
        let metric = (status.phase == ZmodemPhase::Running).then(|| {
            let progress = &status.progress;
            detail.push_str(" · ");
            detail.push_str(&transfer_metric(progress, false).0);
            if let Some(rate) = progress.bytes_per_second.filter(|rate| *rate > 0) {
                detail.push_str(" · ");
                detail.push_str(&rustterm::trf!(
                    i18n_key::TERMINAL_ZMODEM_SPEED,
                    rate = format_bytes(rate)
                ));
            }
            transfer::progress(progress.bytes_transferred, progress.total_bytes)
        });
        Some(Activity {
            source: Source::Zmodem {
                run: *run,
                id: status.id,
            },
            count: 1,
            failed: usize::from(failed),
            detail,
            metric,
        })
    }

    pub(in crate::app) fn reveal_transfer(
        &mut self,
        run: Uuid,
        id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.current_run().is_some_and(|live| {
            live.id() == run && live.zmodem_status().is_some_and(|status| status.id == id)
        }) {
            return;
        }
        if self.history_run() != Some(run) {
            self.choose_run(self.runs.len().saturating_sub(1), window, cx);
        }
        self.poll_transfer(window, cx);
        self.transfer_feedback.highlight = Some(transfer::Highlight::new(
            Source::Zmodem { run, id },
            cx,
            |view| view.transfer_feedback.highlight = None,
        ));
    }

    pub(in crate::app) fn append_transfer_warnings(&self, warnings: &mut Vec<&'static str>) {
        if let Some(status) = self.current_run().and_then(Session::zmodem_status)
            && status.is_active()
        {
            match status.progress.direction {
                ZmodemDirection::Upload => transfer::Direction::Upload,
                ZmodemDirection::Download => transfer::Direction::Download,
            }
            .append_warning(warnings);
        }
    }

    pub(in crate::app) fn request_disconnect(
        &mut self,
        mut warnings: Vec<&'static str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.is_running() || self.viewing_archive() || self.chrome_blocked(cx) {
            return;
        }
        self.append_transfer_warnings(&mut warnings);
        if warnings.is_empty() {
            self.disconnect(cx);
            return;
        }
        let Some(permit) = self.window_state.prompts.acquire() else {
            return;
        };
        let generation = self.generation;
        transfer::confirm_disconnect(
            &self.operation_target(),
            warnings,
            permit,
            window,
            cx,
            move |view, decision, _, cx| {
                if decision == transfer::DisconnectDecision::Confirm
                    && generation == view.generation
                    && view.is_running()
                {
                    view.disconnect(cx);
                }
            },
        );
    }

    pub(super) fn poll_transfer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let run = self.runs.get(self.viewed_run);
        let mut status = run.and_then(Session::zmodem_status);
        let visible = run
            .zip(status.as_ref())
            .filter(|_| self.surface_visible)
            .map(|(run, status)| (run.id(), status.id, status.phase));
        if let Some(id) = self.transfer_feedback.expired(visible, Instant::now())
            && let Some(run) = run
        {
            run.dismiss_zmodem(id);
            status = run.zmodem_status();
        }
        let transfer = run.zip(status).map(|(run, status)| (run.id(), status));
        let background = self
            .current_run()
            .filter(|last| run.is_none_or(|shown| last.id() != shown.id()))
            .and_then(|live| live.zmodem_status().map(|status| (live.id(), status)));
        if self.zmodem != transfer || self.transfer_feedback.background != background {
            self.transfer_feedback.background = background;
            if let Some((run, status)) = &transfer
                && let Some(location) = download_location(status)
            {
                self.transfer_feedback.last_download = Some((*run, status.id, location));
            }
            self.zmodem = transfer;
            cx.emit(crate::app::pane::PaneEvent::TransferChanged);
            cx.notify();
        }
        if self.surface_visible
            && self.focus.is_focused(window)
            && let Some((run_id, status)) = &self.zmodem
            && status.phase == ZmodemPhase::Waiting
            && self.zmodem_prompt != Some((*run_id, status.id))
        {
            self.choose_transfer_files(*run_id, status.id, window, cx);
        }
    }

    fn transfer_run(&self, session_id: Uuid) -> Option<&Session> {
        self.runs
            .get(self.viewed_run)
            .filter(|run| run.id() == session_id)
    }

    pub(super) fn last_download(&self) -> Option<(u64, &DownloadLocation)> {
        let (run, id, location) = self.transfer_feedback.last_download.as_ref()?;
        self.transfer_run(*run).map(|_| (*id, location))
    }

    pub(super) fn show_last_download(&self, cx: &mut Context<Self>) {
        if !self.window_state.is_locked()
            && let Some((_, location)) = self.last_download()
        {
            locations::show_from(location, cx, |this, error| this.notices.report(error));
        }
    }

    fn choose_transfer_files(
        &mut self,
        session_id: Uuid,
        id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(run) = self.transfer_run(session_id) else {
            return;
        };
        let Some(status) = run
            .zmodem_status()
            .filter(|s| s.id == id && s.phase == ZmodemPhase::Waiting)
        else {
            return;
        };
        let Some(permit) = self.window_state.prompts.acquire() else {
            return;
        };
        let direction = status.progress.direction;
        self.zmodem_prompt = Some((session_id, id));
        let purpose = match direction {
            ZmodemDirection::Upload => Purpose::UploadFiles,
            ZmodemDirection::Download => Purpose::DownloadDirectory,
        };
        let response = local_picker::pick(purpose, &self.operation_target(), window, cx);
        cx.spawn_in(window, async move |this, cx| {
            let result = response.await;
            let _ = this.update(cx, |this, cx| {
                let valid = permit.is_valid();
                drop(permit);
                let Some(run) = this.runs.iter().find(|run| run.id() == session_id) else {
                    return;
                };
                if !valid {
                    let _ = run.cancel_zmodem(id);
                    return;
                }
                let selection = result.and_then(|mut paths| match direction {
                    ZmodemDirection::Download if paths.len() == 1 => {
                        paths.pop().map(ZmodemSelection::DownloadDirectory)
                    }
                    ZmodemDirection::Upload if !paths.is_empty() => {
                        Some(ZmodemSelection::UploadFiles(paths))
                    }
                    _ => None,
                });
                let result = match selection {
                    Some(selection) => run.accept_zmodem(id, selection),
                    None => run.cancel_zmodem(id),
                };
                if let Err(error) = result
                    && !matches!(
                        error,
                        rustterm::session::SendError::NoTransfer
                            | rustterm::session::SendError::Closed
                    )
                {
                    this.notices.report(rustterm::i18n::Message::with_arg(
                        i18n_key::TERMINAL_FILE_TRANSFER_REQUEST_WAS_NOT_ACCEPTED_ERROR,
                        "error",
                        rustterm::i18n::Message::from_error(error),
                    ));
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn cancel_transfer(&mut self, session_id: Uuid, id: u64, cx: &mut Context<Self>) {
        if let Some(run) = self.transfer_run(session_id)
            && let Err(error) = run.cancel_zmodem(id)
            && error != rustterm::session::SendError::NoTransfer
        {
            self.notices.report(rustterm::i18n::Message::with_arg(
                i18n_key::TERMINAL_COULD_NOT_CANCEL_FILE_TRANSFER_ERROR,
                "error",
                rustterm::i18n::Message::from_error(error),
            ));
            cx.notify();
        }
    }

    fn dismiss_transfer(&mut self, session_id: Uuid, id: u64, cx: &mut Context<Self>) {
        if let Some(run) = self.transfer_run(session_id) {
            run.dismiss_zmodem(id);
            self.zmodem = run.zmodem_status().map(|status| (session_id, status));
            cx.emit(crate::app::pane::PaneEvent::TransferChanged);
            cx.notify();
        }
    }

    fn transfer_details(&self, run_id: Uuid, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(status) = self
            .transfer_run(run_id)
            .and_then(Session::zmodem_status)
            .filter(|status| status.id == id)
        else {
            return;
        };
        let Some(permit) = self.window_state.prompts.acquire() else {
            return;
        };
        let (result, dialog) = show_transfer_details(&status, window, cx);
        let updates = dialog.map(|dialog| {
            cx.subscribe_self(move |view, event, cx| {
                if !matches!(event, crate::app::pane::PaneEvent::TransferChanged) {
                    return;
                }
                match &view.zmodem {
                    Some((run, status)) if (*run, status.id) == (run_id, id) => {
                        let (detail, error) = transfer_details(status);
                        dialog.update(detail, error, cx);
                    }
                    // Expiring the success banner should not interrupt reading the result.
                    None if view.history_run() == Some(run_id) => {}
                    _ => dialog.close(cx),
                }
            })
        });
        cx.spawn_in(window, async move |_, _| {
            let _ = result.await;
            drop(updates);
            drop(permit);
        })
        .detach();
    }

    pub(super) fn render_transfer(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let &(run_id, ref status) = self.zmodem.as_ref()?;
        if self.runs.get(self.viewed_run)?.id() != run_id {
            return None;
        }
        let id = status.id;
        let active = status.is_active();
        let running = status.phase == ZmodemPhase::Running;
        let progress = &status.progress;
        let palette = ui::colors();
        let (icon, ink) = match status.phase {
            ZmodemPhase::Failed => (Icon::Warning, palette.danger),
            ZmodemPhase::CompletedWithSkips => (Icon::Warning, palette.warning),
            ZmodemPhase::Completed => (Icon::Check, palette.success),
            _ => (
                match progress.direction {
                    ZmodemDirection::Upload => Icon::Upload,
                    ZmodemDirection::Download => Icon::Download,
                },
                palette.muted,
            ),
        };
        let (metric, percent) = if running {
            let compact = self.bounds.is_none_or(|pane| pane.size.width < px(400.));
            transfer_metric(progress, compact)
        } else {
            (String::new(), None)
        };
        let label = transfer_label(status);
        let revealed = self
            .transfer_feedback
            .highlight
            .as_ref()
            .is_some_and(|mark| mark.source == Source::Zmodem { run: run_id, id });
        Some(
            div()
                .id(format!("zmodem-{run_id}-{id}"))
                .debug_selector(|| "zmodem-bar".into())
                .map(ui::preserve_input_focus)
                .relative()
                .h(px(ui::metrics::ROW))
                .flex_shrink_0()
                .flex()
                .items_center()
                .gap(px(5.))
                .px(px(8.))
                .bg(rgb(if revealed {
                    palette.selected
                } else {
                    palette.raised
                }))
                .border_b_1()
                .border_color(rgb(palette.border))
                .text_size(px(ui::metrics::CAPTION))
                .child(ui::icon(icon).size(px(14.)).text_color(rgb(ink)))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(rgb(palette.text))
                        .id(("zmodem-label", self.index))
                        .when(revealed, |label| {
                            label.debug_selector(|| "revealed-zmodem-transfer".into())
                        })
                        .tooltip(ui::hint(label.clone()))
                        .child(label),
                )
                .when(running, |row| {
                    row.child(
                        div()
                            .flex_shrink_0()
                            .whitespace_nowrap()
                            .text_color(rgb(palette.muted))
                            .child(metric),
                    )
                })
                .when(status.phase == ZmodemPhase::Waiting, |row| {
                    row.child(
                        transfer_button(
                            ("transfer-choose", self.index),
                            i18n_key::TERMINAL_CHOOSE,
                            ui::ButtonStyle::Primary,
                        )
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.choose_transfer_files(run_id, id, window, cx)
                            },
                        )),
                    )
                })
                .when_some(
                    self.last_download().filter(|(last_id, _)| *last_id == id),
                    |row, (_, location)| {
                        row.child(
                            ui::icon_button(
                                ("show-zmodem-download", self.index),
                                Icon::Folder,
                                locations::label(location),
                            )
                            .tab_index(0)
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    if this.zmodem.as_ref().is_some_and(|(run, status)| {
                                        (*run, status.id) == (run_id, id)
                                    }) {
                                        this.show_last_download(cx);
                                    }
                                },
                            )),
                        )
                    },
                )
                .when(
                    !matches!(status.phase, ZmodemPhase::Waiting | ZmodemPhase::Cancelling),
                    |row| {
                        row.child(
                            transfer_button(
                                ("transfer-details", self.index),
                                i18n_key::COMMON_DETAILS,
                                ui::ButtonStyle::Neutral,
                            )
                            .on_click(cx.listener(
                                move |this, _, window, cx| {
                                    this.transfer_details(run_id, id, window, cx)
                                },
                            )),
                        )
                    },
                )
                .when(active && status.phase != ZmodemPhase::Cancelling, |row| {
                    row.child(
                        transfer_button(
                            ("transfer-cancel", self.index),
                            i18n_key::COMMON_CANCEL,
                            ui::ButtonStyle::Neutral,
                        )
                        .debug_selector(|| "zmodem-cancel".into())
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.cancel_transfer(run_id, id, cx)),
                        ),
                    )
                })
                .when(!active, |row| {
                    row.child(
                        ui::icon_button(
                            ("transfer-dismiss", self.index),
                            Icon::Close,
                            i18n_key::TERMINAL_DISMISS_TRANSFER_RESULT,
                        )
                        .debug_selector(|| "zmodem-dismiss".into())
                        .size(px(ui::metrics::CONTROL_COMPACT))
                        .on_click(
                            cx.listener(move |this, _, _, cx| {
                                this.dismiss_transfer(run_id, id, cx)
                            }),
                        ),
                    )
                })
                .when_some(percent, |row, percent| {
                    row.child(
                        div()
                            .absolute()
                            .bottom_0()
                            .left_0()
                            .w_full()
                            .h(px(2.))
                            .bg(rgb(palette.border))
                            .child(
                                div()
                                    .debug_selector(|| "zmodem-progress".into())
                                    .h_full()
                                    .w(gpui::relative(f32::from(percent) / 100.))
                                    .bg(rgb(palette.accent)),
                            ),
                    )
                })
                .into_any_element(),
        )
    }
}

fn transfer_button(
    id: impl Into<gpui::ElementId>,
    label: &'static str,
    style: ui::ButtonStyle,
) -> gpui::Stateful<gpui::Div> {
    ui::text_button(id, label, style)
        .flex_shrink_0()
        .whitespace_nowrap()
        .min_h(px(ui::metrics::CONTROL_COMPACT))
        .h(px(ui::metrics::CONTROL_COMPACT))
        .px(px(6.))
        .py_0()
        .text_size(px(ui::metrics::CAPTION))
}

fn transfer_label(status: &ZmodemStatus) -> String {
    let progress = &status.progress;
    let direction_key = |upload, download| match progress.direction {
        ZmodemDirection::Upload => upload,
        ZmodemDirection::Download => download,
    };
    match status.phase {
        ZmodemPhase::Waiting => tr(direction_key(
            i18n_key::TERMINAL_CHOOSE_FILES_TO_UPLOAD,
            i18n_key::TERMINAL_CHOOSE_A_DOWNLOAD_FOLDER,
        ))
        .into(),
        ZmodemPhase::Running => match (progress.total_files, &progress.current_file) {
            (Some(count), _) if count > 1 => rustterm::trf!(
                direction_key(
                    i18n_key::TERMINAL_ZMODEM_UPLOADING_FILES,
                    i18n_key::TERMINAL_ZMODEM_DOWNLOADING_FILES
                ),
                count = count
            ),
            (_, Some(name)) => rustterm::trf!(
                direction_key(
                    i18n_key::TERMINAL_ZMODEM_UPLOADING_FILE,
                    i18n_key::TERMINAL_ZMODEM_DOWNLOADING_FILE
                ),
                name = escaped_name(name).as_ref()
            ),
            _ => tr(direction_key(
                i18n_key::TERMINAL_ZMODEM_UPLOADING,
                i18n_key::TERMINAL_ZMODEM_DOWNLOADING,
            ))
            .into(),
        },
        ZmodemPhase::Completed => rustterm::trf!(
            direction_key(
                i18n_key::TERMINAL_ZMODEM_UPLOADED_FILES,
                i18n_key::TERMINAL_ZMODEM_DOWNLOADED_FILES
            ),
            count = status.files.len()
        ),
        ZmodemPhase::CompletedWithSkips => rustterm::trf!(
            i18n_key::SFTP_TRANSFER_COUNTS,
            files = status.files.len(),
            skipped = progress.files_skipped
        ),
        ZmodemPhase::Cancelling => tr(i18n_key::TERMINAL_CANCELLING).into(),
        ZmodemPhase::Cancelled => tr(i18n_key::TERMINAL_CANCELLED).into(),
        ZmodemPhase::Failed => tr(i18n_key::TERMINAL_FILE_TRANSFER_FAILED).into(),
    }
}

fn download_location(status: &ZmodemStatus) -> Option<DownloadLocation> {
    if status.progress.direction != ZmodemDirection::Download
        || !matches!(
            status.phase,
            ZmodemPhase::Completed | ZmodemPhase::CompletedWithSkips
        )
    {
        return None;
    }
    match status.files.as_slice() {
        [] => None,
        [file] => Some(DownloadLocation::File(file.clone())),
        // ZMODEM receives all published files under the directory chosen for this batch.
        [file, ..] => Some(DownloadLocation::Directory(file.parent()?.to_owned())),
    }
}

fn show_transfer_details(
    status: &ZmodemStatus,
    window: &mut Window,
    cx: &mut gpui::App,
) -> (
    impl Future<Output = Option<usize>> + use<>,
    Option<ui::prompt::TransferDialog>,
) {
    let (detail, error) = transfer_details(status);
    ui::prompt::TransferDialog::open(
        tr(i18n_key::TERMINAL_FILE_TRANSFER),
        &detail,
        error,
        window,
        cx,
    )
}

fn transfer_details(status: &ZmodemStatus) -> (String, Option<&str>) {
    let p = &status.progress;
    let mut lines = vec![transfer_label(status)];
    if status.phase == ZmodemPhase::Running {
        if p.total_files.is_some_and(|count| count > 1)
            && let Some(name) = &p.current_file
        {
            lines.push(escaped_name(name).into_owned());
        }
        lines.push(transfer_metric(p, false).0);
        if let Some(rate) = p.bytes_per_second.filter(|rate| *rate > 0) {
            lines.push(rustterm::trf!(
                i18n_key::TERMINAL_ZMODEM_SPEED,
                rate = format_bytes(rate)
            ));
            if let Some(time) = remaining_time(p, rate) {
                lines.push(rustterm::trf!(
                    i18n_key::TERMINAL_ZMODEM_TIME_REMAINING,
                    time = time
                ));
            }
        }
    }
    if matches!(
        status.phase,
        ZmodemPhase::Cancelled | ZmodemPhase::CompletedWithSkips
    ) && !status.message.is_empty()
    {
        lines.push(String::new());
        lines.push(status.message.clone());
    }
    append_file_list(
        &mut lines,
        i18n_key::TERMINAL_ZMODEM_SKIPPED_FILES,
        status
            .skipped_files
            .iter()
            .map(|s| escaped_name(s).into_owned()),
    );
    append_file_list(
        &mut lines,
        i18n_key::TERMINAL_ZMODEM_TRANSFERRED_FILES,
        status
            .files
            .iter()
            .map(|p| escaped_name(&p.to_string_lossy()).into_owned()),
    );
    let error = (status.phase == ZmodemPhase::Failed).then_some(status.message.as_str());
    (lines.join("\n"), error)
}

fn append_file_list(
    lines: &mut Vec<String>,
    title: &'static str,
    names: impl ExactSizeIterator<Item = String>,
) {
    let count = names.len();
    if count == 0 {
        return;
    }
    lines.push(String::new());
    lines.push(tr(title).into());
    lines.extend(names.take(16));
    if count > 16 {
        lines.push(
            rustterm::trf!(i18n_key::SFTP_ADDITIONAL_ITEM_COUNT, count = count - 16)
                .trim_start()
                .to_owned(),
        );
    }
}

fn remaining_time(progress: &ZmodemProgress, rate: u64) -> Option<String> {
    let remaining = progress
        .total_bytes?
        .checked_sub(progress.bytes_transferred)?;
    if remaining == 0 || rate == 0 {
        return None;
    }
    let seconds = remaining.div_ceil(rate);
    Some(if seconds >= 3600 {
        format!(
            "{}:{:02}:{:02}",
            seconds / 3600,
            seconds / 60 % 60,
            seconds % 60
        )
    } else {
        format!("{}:{:02}", seconds / 60, seconds % 60)
    })
}

fn transfer_metric(progress: &ZmodemProgress, compact: bool) -> (String, Option<u8>) {
    let bytes = progress.bytes_transferred;
    let Some(total) = progress.total_bytes.filter(|n| *n > 0) else {
        let label = rustterm::trf!(
            match progress.direction {
                ZmodemDirection::Upload => i18n_key::TERMINAL_ZMODEM_SENT_BYTES,
                ZmodemDirection::Download => i18n_key::TERMINAL_ZMODEM_RECEIVED_BYTES,
            },
            bytes = format_bytes(bytes)
        );
        return (label, None);
    };
    let percent = transfer::percent(bytes, total);
    let label = if compact {
        format!("{percent}%")
    } else {
        format!(
            "{} / {} · {percent}%",
            format_bytes(bytes),
            format_bytes(total)
        )
    };
    (label, Some(percent))
}

#[cfg(test)]
mod presentation_tests {
    use super::*;

    #[test]
    fn running_transfer_reports_readable_batch_sizes_even_without_a_total() {
        let mut progress = ZmodemProgress::new(ZmodemDirection::Upload);
        progress.bytes_transferred = 1536;
        progress.total_bytes = Some(4096);
        assert_eq!(
            transfer_metric(&progress, false),
            ("1.5 KiB / 4.0 KiB · 37%".into(), Some(37))
        );
        progress.direction = ZmodemDirection::Download;
        progress.total_bytes = None;
        progress.bytes_transferred = 1 << 20;
        assert_eq!(
            transfer_metric(&progress, false),
            (
                rustterm::trf!(i18n_key::TERMINAL_ZMODEM_RECEIVED_BYTES, bytes = "1.0 MiB"),
                None
            )
        );
    }

    fn running(direction: ZmodemDirection) -> ZmodemStatus {
        ZmodemStatus {
            id: 1,
            phase: ZmodemPhase::Running,
            progress: ZmodemProgress::new(direction),
            message: String::new(),
            files: Vec::new(),
            skipped_files: Vec::new(),
        }
    }

    #[test]
    fn reveal_uses_only_published_downloads_and_groups_files_by_directory() {
        use rustterm::session::DownloadLocation;
        let mut status = running(ZmodemDirection::Download);
        let folder = std::path::Path::new("received");
        status.files.push(folder.join("saved file.txt"));
        assert_eq!(download_location(&status), None);
        status.phase = ZmodemPhase::CompletedWithSkips;
        assert_eq!(
            download_location(&status),
            Some(DownloadLocation::File(status.files[0].clone()))
        );
        status.files.push(folder.join("other.txt"));
        assert_eq!(
            download_location(&status),
            Some(DownloadLocation::Directory(folder.into()))
        );
        status.progress.direction = ZmodemDirection::Upload;
        assert_eq!(download_location(&status), None);
    }

    #[test]
    fn batch_upload_shows_the_count_and_leaves_the_filename_rate_and_eta_in_details() {
        let mut status = running(ZmodemDirection::Upload);
        status.progress.total_files = Some(2);
        status.progress.current_file = Some("disk.img".into());
        status.progress.bytes_transferred = 1024;
        status.progress.total_bytes = Some(8192);
        status.progress.bytes_per_second = Some(1024);
        assert_eq!(
            transfer_metric(&status.progress, true),
            ("12%".into(), Some(12))
        );
        let label = transfer_label(&status);
        assert_eq!(
            label,
            rustterm::trf!(i18n_key::TERMINAL_ZMODEM_UPLOADING_FILES, count = 2)
        );
        let detail = transfer_details(&status).0;
        assert!(detail.contains("disk.img"));
        assert!(detail.contains("1.0 KiB / 8.0 KiB"));
        assert!(detail.contains(&rustterm::trf!(
            i18n_key::TERMINAL_ZMODEM_SPEED,
            rate = "1.0 KiB"
        )));
        assert!(detail.contains("0:07"));
    }

    #[test]
    fn download_and_empty_upload_never_invent_a_percentage_or_an_eta() {
        let mut status = running(ZmodemDirection::Download);
        status.progress.current_file = Some("report\n2026".into());
        status.progress.bytes_transferred = 1536;
        status.progress.bytes_per_second = Some(128);
        assert!(transfer_label(&status).contains(r"report\n2026"));
        let detail = transfer_details(&status).0;
        assert!(detail.contains(&rustterm::trf!(
            i18n_key::TERMINAL_ZMODEM_RECEIVED_BYTES,
            bytes = "1.5 KiB"
        )));
        assert!(!detail.contains('%'));
        assert_eq!(remaining_time(&status.progress, 128), None);
        let mut empty = running(ZmodemDirection::Upload);
        empty.progress.total_bytes = Some(0);
        assert_eq!(transfer_metric(&empty.progress, false).1, None);
        assert_eq!(remaining_time(&empty.progress, 128), None);
    }

    #[gpui::test]
    fn a_zmodem_failure_can_be_copied_without_the_file_list(app: &mut gpui::TestAppContext) {
        use futures_util::FutureExt;
        let cx = app.add_empty_window();
        let mut status = running(ZmodemDirection::Download);
        status.phase = ZmodemPhase::Failed;
        status.message = "disk full".into();
        status.files.push("saved/path".into());
        let response = cx.update(|window, cx| {
            ui::prompt::install(cx);
            show_transfer_details(&status, window, cx).0
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("home enter");
        cx.update(|_, cx| {
            assert_eq!(
                cx.read_from_clipboard().and_then(|item| item.text()),
                Some(status.message)
            )
        });
        cx.simulate_keystrokes("escape");
        assert!(response.now_or_never().is_some());
    }

    #[test]
    fn partial_result_distinguishes_retained_and_skipped_names_and_keeps_failure_details() {
        let mut status = running(ZmodemDirection::Download);
        status.phase = ZmodemPhase::CompletedWithSkips;
        status.progress.files_skipped = 1;
        status.skipped_files.push("already-exists".into());
        status.files.push("saved".into());
        let summary = rustterm::trf!(i18n_key::SFTP_TRANSFER_COUNTS, files = 1, skipped = 1);
        let groups = format!(
            "{}\nalready-exists\n\n{}\nsaved",
            tr(i18n_key::TERMINAL_ZMODEM_SKIPPED_FILES),
            tr(i18n_key::TERMINAL_ZMODEM_TRANSFERRED_FILES)
        );
        assert_eq!(
            transfer_details(&status).0,
            format!("{summary}\n\n{groups}")
        );
        status.message = rustterm::trf!(i18n_key::CONNECTIONS_ZMODEM_FILES_SKIPPED, count = 1);
        let discarded = rustterm::trf!(i18n_key::TERMINAL_BUFFERED_INPUTS_CANCELLED, count = 2);
        status.message.push_str(&discarded);
        assert!(transfer_details(&status).0.contains(&discarded));
        status.phase = ZmodemPhase::Failed;
        status.message = "disk full while saving a file".into();
        let (detail, error) = transfer_details(&status);
        assert_eq!(error, Some(status.message.as_str()));
        assert!(!detail.contains(&status.message));
        assert!(detail.ends_with(&groups));
    }
}

#[cfg(test)]
mod feedback_tests {
    use super::*;

    #[test]
    fn a_success_first_seen_after_completion_gets_its_full_visible_interval() {
        let now = Instant::now();
        let run = Uuid::new_v4();
        let done = Some((run, 1, ZmodemPhase::Completed));
        let mut feedback = TransferFeedback::default();
        assert_eq!(feedback.expired(done, now), None);
        assert_eq!(feedback.expired(None, now + Duration::from_secs(2)), None);
        let shown_again = now + Duration::from_secs(30);
        assert_eq!(feedback.expired(done, shown_again), None);
        assert_eq!(
            feedback.expired(done, shown_again + Duration::from_secs(3)),
            None
        );
        assert_eq!(
            feedback.expired(done, shown_again + Duration::from_secs(4)),
            Some(1)
        );
    }

    #[test]
    fn a_replacement_run_or_transfer_never_inherits_the_previous_deadline() {
        let first = Uuid::new_v4();
        let second = Uuid::new_v4();
        let mut feedback = TransferFeedback::default();
        let mut now = Instant::now();
        for (run, id) in [(first, 1), (first, 2), (second, 2), (first, 2)] {
            assert_eq!(
                feedback.expired(Some((run, id, ZmodemPhase::Completed)), now),
                None
            );
            now += Duration::from_secs(10);
        }
        assert_eq!(
            feedback.expired(Some((first, 2, ZmodemPhase::Completed)), now),
            Some(2)
        );
        for phase in [
            ZmodemPhase::Waiting,
            ZmodemPhase::Running,
            ZmodemPhase::Cancelling,
            ZmodemPhase::Cancelled,
            ZmodemPhase::CompletedWithSkips,
            ZmodemPhase::Failed,
        ] {
            assert_eq!(feedback.expired(Some((first, 2, phase)), now), None);
            now += Duration::from_secs(10);
            assert_eq!(feedback.expired(Some((first, 2, phase)), now), None);
        }
    }
}
