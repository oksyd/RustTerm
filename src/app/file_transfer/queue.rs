//! Transfer plans belong to the pane, not to a particular SSH transport.
//! Pass the live client only when dispatching work.
use super::*;
use crate::app::transfer::{Activity, progress};

impl TransferRow {
    fn activity(&self, count: usize, failed: usize) -> Activity {
        let state = match failed {
            0 => self.status().0,
            1 => tr(i18n_key::SFTP_TRANSFER_FAILED).to_owned(),
            _ => rustterm::trf!(i18n_key::SFTP_FAILED_TRANSFER_COUNT, count = failed),
        };
        let arrow = match self.direction {
            Direction::Upload => "↑",
            Direction::Download => "↓",
        };
        let running =
            !self.cancel_requested && matches!(self.progress.state, SftpTransferState::Running);
        Activity {
            source: Source::Sftp(self.id),
            count,
            failed,
            detail: format!("{arrow} {} · {state}", escaped_name(&self.name)),
            metric: running.then(|| progress(self.progress.bytes_done, self.progress.total_bytes)),
        }
    }

    fn listed(&self) -> bool {
        !matches!(
            self.progress.state,
            SftpTransferState::Cancelled | SftpTransferState::Completed(_)
        )
    }
}

impl FileTransferView {
    pub(in crate::app) fn transfer_jobs(&self) -> impl Iterator<Item = Activity> + '_ {
        self.queue
            .rows
            .iter()
            .filter(|row| row.listed())
            .map(|row| {
                row.activity(
                    1,
                    usize::from(matches!(row.progress.state, SftpTransferState::Failed(_))),
                )
            })
    }

    pub(in crate::app) fn has_transfer(&self, id: usize) -> bool {
        self.queue
            .rows
            .iter()
            .any(|row| row.id == id && row.listed())
    }

    /// Only format one row per queue until the user opens the transfer menu.
    pub(in crate::app) fn transfer_activity(&self) -> Option<Activity> {
        let rows = &self.queue.rows;
        let (count, failed) = transfer_activity(rows.iter().map(|row| &row.progress.state));
        let row = if failed > 0 {
            rows.iter()
                .find(|row| matches!(row.progress.state, SftpTransferState::Failed(_)))
        } else {
            self.queue.active_transfers().next()
        }?;
        Some(row.activity(count, failed))
    }

    pub(in crate::app) fn reveal_transfer(&mut self, id: usize, cx: &mut Context<Self>) {
        let Some(index) = self.queue.rows.iter().position(|row| row.id == id) else {
            return;
        };
        self.transfer_scroll
            .scroll_to_item_strict(index, ScrollStrategy::Center);
        self.revealed_transfer = Some(Highlight::new(Source::Sftp(id), cx, |view| {
            view.revealed_transfer = None;
        }));
    }
}

#[derive(Default)]
pub(super) struct TransferQueue {
    pub(super) rows: Vec<TransferRow>,
    deferred_downloads: VecDeque<(usize, SftpConflictPolicy, TransferJob)>,
    next_transfer: usize,
    pub(super) summary_batch: Option<usize>,
    pub(super) refresh_after_upload: bool,
}

impl TransferQueue {
    pub(super) fn enqueue(&mut self, jobs: Vec<TransferJob>, policy: SftpConflictPolicy) {
        if self.rows.len() + jobs.len() > MAX_TRANSFER_ROWS {
            self.rows.retain(|row| !finished(&row.progress.state));
        }
        let batch = self.next_transfer;
        self.summary_batch = Some(batch);
        for job in jobs {
            self.push_transfer(job, batch, policy);
        }
    }

    pub(super) fn active_transfers(&self) -> impl Iterator<Item = &TransferRow> {
        self.rows
            .iter()
            .filter(|row| !finished(&row.progress.state))
    }

    fn push_transfer(&mut self, job: TransferJob, batch: usize, policy: SftpConflictPolicy) {
        let id = self.next_transfer;
        self.next_transfer = self.next_transfer.wrapping_add(1);
        self.rows.push(TransferRow::new(id, batch, job, policy));
    }

    fn advance_queue(&mut self, client: &SftpClient) -> bool {
        let mut slots = ACTIVE_TRANSFERS.saturating_sub(
            self.rows
                .iter()
                .filter(|row| row.transfer.is_some() && !finished(&row.progress.state))
                .count(),
        );
        let mut changed = false;
        for row in &mut self.rows {
            if slots == 0 {
                break;
            }
            if row.transfer.is_some() || !matches!(row.progress.state, SftpTransferState::Queued) {
                continue;
            }
            let LocalTarget::Ready(local) = &row.local else {
                continue;
            };
            let result = if let Some(previous) = &row.retry {
                previous.retry(client)
            } else {
                match row.direction {
                    Direction::Upload => {
                        client.upload_tree(local.clone(), row.remote.clone(), row.policy)
                    }
                    Direction::Download => {
                        client.download_tree(row.remote.clone(), local.clone(), row.policy)
                    }
                }
            };
            match result {
                Ok(transfer) => {
                    row.retry = None;
                    let progress = transfer.progress();
                    row.transfer = Some(transfer);
                    self.refresh_after_upload |=
                        row.update_progress(progress, &mut self.deferred_downloads);
                    slots -= 1;
                }
                // Another channel may still be releasing its permit. Keep the item queued
                // instead of turning a short-lived limit into a failed user transfer.
                Err(SftpError::Busy) => break,
                Err(error) => {
                    row.transfer = row.retry.take();
                    row.progress.state = SftpTransferState::Failed(error.to_string());
                }
            }
            changed = true;
        }
        changed
    }

    pub(super) fn poll(&mut self, client: Option<&SftpClient>) -> bool {
        let mut changed = false;
        for row in &mut self.rows {
            if finished(&row.progress.state) {
                continue;
            }
            if let Some(transfer) = &row.transfer {
                let progress = transfer.progress();
                if progress != row.progress {
                    self.refresh_after_upload |=
                        row.update_progress(progress, &mut self.deferred_downloads);
                    changed = true;
                }
            }
        }
        if let Some(client) = client {
            changed |= self.advance_queue(client);
        } else {
            // Workers finish on their own transport. Never send waiting work to
            // its replacement implicitly, including a retry waiting for a slot.
            for row in &mut self.rows {
                if row.transfer.is_none()
                    && matches!(row.local, LocalTarget::Ready(_))
                    && matches!(row.progress.state, SftpTransferState::Queued)
                {
                    row.transfer = row.retry.take();
                    row.progress.state =
                        SftpTransferState::Failed(SftpError::Disconnected.to_string());
                    changed = true;
                }
            }
        }
        changed |= self.publish_deferred_downloads();
        changed
    }
    pub(super) fn publish_deferred_downloads(&mut self) -> bool {
        if self.deferred_downloads.is_empty() {
            return false;
        }
        let slots = MAX_TRANSFER_ROWS.saturating_sub(self.active_transfers().count());
        let count = slots.min(self.deferred_downloads.len());
        if count == 0 {
            return false;
        }
        if self.rows.len() + count > MAX_TRANSFER_ROWS {
            self.rows.retain(|row| {
                if finished(&row.progress.state) {
                    if Some(row.batch) == self.summary_batch {
                        self.summary_batch = None;
                    }
                    return false;
                }
                true
            });
        }
        for _ in 0..count {
            if let Some((batch, policy, job)) = self.deferred_downloads.pop_front() {
                self.push_transfer(job, batch, policy);
            }
        }
        true
    }

    pub(super) fn retry(&mut self, id: usize, resume: bool) -> bool {
        let Some(row) = self.rows.iter_mut().find(|row| {
            row.id == id
                && matches!(
                    row.progress.state,
                    SftpTransferState::Failed(_) | SftpTransferState::Cancelled
                )
        }) else {
            return false;
        };
        row.retry = if resume {
            row.transfer.take()
        } else {
            row.transfer = None;
            None
        };
        if !resume {
            row.progress.bytes_done = 0;
            row.progress.total_bytes = None;
        }
        row.progress.state = SftpTransferState::Queued;
        row.cancel_requested = false;
        true
    }

    pub(super) fn cancel_all(&mut self) {
        self.deferred_downloads.clear();
        for row in &mut self.rows {
            if !finished(&row.progress.state) {
                row.cancel_requested = true;
                if let Some(transfer) = &row.transfer {
                    transfer.cancel();
                } else {
                    row.progress.state = SftpTransferState::Cancelled;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn upload(name: &str) -> TransferJob {
        TransferJob {
            name: name.into(),
            local: LocalTarget::Ready(name.into()),
            remote: format!("/packages/{name}"),
            direction: Direction::Upload,
        }
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn finishing_another_job_keeps_the_last_remaining_menu_selection(
        app: &mut gpui::TestAppContext,
    ) {
        use crate::app::workspace::test_support;
        let (dir, ws, cx) = test_support::workspace(app, Default::default());
        let (_server, files) = test_support::open_files(&ws, dir.path(), cx);
        files.update_in(cx, |view, _, cx| {
            view.queue.enqueue(
                vec![upload("first"), upload("second")],
                SftpConflictPolicy::Rename,
            );
            cx.emit(FileTransferEvent::Updated);
            cx.notify();
        });
        cx.run_until_parked();
        let badge = cx.debug_bounds("background-transfers").unwrap().center();
        cx.simulate_click(badge, Default::default());
        cx.simulate_keystrokes("end");
        cx.run_until_parked();
        files.update_in(cx, |view, _, cx| {
            view.queue.rows[0].progress.state =
                SftpTransferState::Completed(SftpTransferOutcome::Skipped);
            cx.emit(FileTransferEvent::Updated);
            cx.notify();
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(cx.debug_bounds("revealed-file-transfer-1").is_some());
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn transfer_summary_and_reveal_agree_when_a_later_upload_fails(app: &mut gpui::TestAppContext) {
        use crate::app::workspace::test_support;
        let (dir, ws, cx) = test_support::workspace(app, Default::default());
        let (_server, files) = test_support::open_files(&ws, dir.path(), cx);
        files.update_in(cx, |view, _, cx| {
            view.queue.enqueue(
                ["active", "waiting", "a", "b", "c", "d", "interrupted"]
                    .map(upload)
                    .into(),
                SftpConflictPolicy::Rename,
            );
            view.queue.rows[0].progress.state = SftpTransferState::Running;
            view.queue.rows[6].progress.state = SftpTransferState::Failed("interrupted".into());
            let activity = view.transfer_activity().unwrap();
            assert_eq!((activity.count, activity.failed), (7, 1));
            assert!(
                activity.detail.contains("interrupted"),
                "{}",
                activity.detail
            );
            let Source::Sftp(id) = activity.source else {
                panic!("expected SFTP")
            };
            assert_eq!(id, view.queue.rows[6].id);
            let jobs = view.transfer_jobs().collect::<Vec<_>>();
            assert_eq!(jobs.len(), 7);
            assert!(jobs[0].metric.is_some());
            assert!(jobs[1].detail.contains(tr(i18n_key::TERMINAL_QUEUED)));
            assert_eq!(jobs[6].source, activity.source);
            cx.emit(FileTransferEvent::Updated);
            cx.notify();
        });
        cx.run_until_parked();
        let badge = cx.debug_bounds("background-transfers").unwrap().center();
        cx.simulate_click(badge, Default::default());
        cx.run_until_parked();
        // The keyboard selection belongs to the failed file even if the
        // leading upload finishes and the menu shrinks before Enter.
        cx.simulate_keystrokes("end");
        cx.run_until_parked();
        files.update_in(cx, |view, _, cx| {
            view.queue.rows[0].progress.state =
                SftpTransferState::Completed(SftpTransferOutcome::Skipped);
            cx.emit(FileTransferEvent::Updated);
            cx.notify();
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(cx.debug_bounds("revealed-file-transfer-6").is_some());
        cx.background_executor.advance_clock(Duration::from_secs(2));
        cx.run_until_parked();
        assert!(files.read_with(cx, |view, _| view.revealed_transfer.is_none()));
        cx.simulate_click(badge, Default::default());
        cx.run_until_parked();
        cx.simulate_keystrokes("home down");
        cx.run_until_parked();
        files.update_in(cx, |view, _, cx| {
            view.queue.rows[1].progress.state = SftpTransferState::Cancelled;
            cx.emit(FileTransferEvent::Updated);
            cx.notify();
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(cx.debug_bounds("revealed-file-transfer-2").is_some());
        files.update_in(cx, |view, _, _| {
            view.queue.rows[4].progress.state = SftpTransferState::Failed("local error".into());
            let summary = view.transfer_activity().unwrap();
            assert_eq!((summary.count, summary.failed), (5, 2));
            let failures = rustterm::trf!(i18n_key::SFTP_FAILED_TRANSFER_COUNT, count = 2);
            assert_eq!(summary.detail, format!("↑ c · {failures}"));
        });
    }

    #[test]
    fn offline_queue_never_replays_an_upload_and_keeps_history_and_original_targets() {
        let mut queue = TransferQueue::default();
        queue.enqueue(
            vec![upload("done"), upload("pending"), upload("cancelled")],
            SftpConflictPolicy::Rename,
        );
        queue.rows[0].progress.state = SftpTransferState::Completed(SftpTransferOutcome::Skipped);
        queue.rows[2].progress.state = SftpTransferState::Cancelled;
        assert!(queue.poll(None));
        assert!(!queue.poll(None));
        assert_eq!(queue.rows.len(), 3);
        assert!(!queue.retry(0, true));
        assert!(matches!(
            queue.rows[1].progress.state,
            SftpTransferState::Failed(_)
        ));
        assert_eq!(queue.active_transfers().count(), 0);
        assert!(queue.retry(1, true));
        assert!(!queue.retry(1, true));
        let row = queue.active_transfers().next().unwrap();
        assert_eq!(row.remote, "/packages/pending");
        assert_eq!(row.policy, SftpConflictPolicy::Rename);
        assert!(matches!(
            queue.rows[2].progress.state,
            SftpTransferState::Cancelled
        ));
    }
}
