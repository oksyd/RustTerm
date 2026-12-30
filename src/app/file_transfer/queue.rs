//! Transfer plans belong to the pane, not to a particular SSH transport.
//! Pass the live client only when dispatching work.
use super::*;
use crate::app::transfer::{Activity, TransferFile};

impl TransferRow {
    fn activity(&self, count: usize, failed: usize) -> Activity {
        let state = match failed {
            _ if matches!(self.progress.state, SftpTransferState::Conflict(_)) => self.status().0,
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
            metric: running.then(|| self.progress_metric()),
        }
    }

    fn can_retry_with_batch(&self) -> bool {
        matches!(self.progress.state, SftpTransferState::Failed(_))
            && !self.cancel_requested
            && matches!(self.local, LocalTarget::Ready(_))
    }

    fn cancel(&mut self, plans: &mut TransferPlans) {
        if finished(&self.progress.state) || self.cancel_requested {
            return;
        }
        self.cancel_requested = true;
        if let Some(transfer) = &self.transfer {
            transfer.cancel();
        } else {
            self.finish_locally(SftpTransferState::Cancelled, plans);
            self.transfer = self.retry.take();
        }
    }

    fn requeue(&mut self, resume: bool, ask: impl FnOnce(usize) -> SftpConflictPolicy) {
        if matches!(self.policy, SftpConflictPolicy::Ask(_)) {
            self.policy = ask(self.batch);
        }
        let previous = self.transfer.take();
        self.retry = if resume { previous } else { None };
        if self.retry.is_none() {
            self.progress.bytes_done = 0;
            self.progress.total_bytes = None;
        }
        self.progress.state = SftpTransferState::Queued;
        self.cancel_requested = false;
    }

    fn listed(&self) -> bool {
        TransferPage::of(self) != TransferPage::History
    }
}

impl FileTransferView {
    pub(in crate::app) fn transfer_jobs(
        &self,
    ) -> impl Iterator<Item = (Activity, TransferFile)> + '_ {
        self.queue
            .rows
            .iter()
            .filter(|row| row.listed())
            .map(|row| {
                let activity = row.activity(
                    1,
                    usize::from(matches!(row.progress.state, SftpTransferState::Failed(_))),
                );
                let file = TransferFile {
                    name: escaped_name(&row.name).into_owned(),
                    paths: row.path_labels(),
                };
                (activity, file)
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
        let row = if let Some((row, _)) = self.pending_conflict() {
            Some(row)
        } else if failed > 0 {
            rows.iter()
                .find(|row| matches!(row.progress.state, SftpTransferState::Failed(_)))
        } else {
            self.queue.active_transfers().next()
        }?;
        Some(row.activity(count, failed))
    }
}

struct DeferredDownload {
    id: usize,
    batch: usize,
    policy: SftpConflictPolicy,
    job: TransferJob,
}

// Give downloads waiting for a visible slot an ID before asking for consent.
// The same ID follows each job into the list while the prompt is open.
#[derive(Default)]
pub(super) struct TransferPlans {
    next: usize,
    history_order: usize,
    deferred: VecDeque<DeferredDownload>,
}

impl TransferPlans {
    pub(super) fn next_history_order(&mut self) -> usize {
        self.history_order += 1;
        self.history_order
    }

    fn allocate(&mut self) -> usize {
        let id = self.next;
        self.next = id.wrapping_add(1);
        id
    }

    pub(super) fn defer(&mut self, batch: usize, policy: SftpConflictPolicy, job: TransferJob) {
        let id = self.allocate();
        self.deferred.push_back(DeferredDownload {
            id,
            batch,
            policy,
            job,
        });
    }
}

#[derive(Default)]
pub(super) struct TransferQueue {
    pub(super) rows: Vec<TransferRow>,
    pub(super) plans: TransferPlans,
    pub(super) summary_batch: Option<usize>,
    pub(super) uploaded_paths: BTreeSet<String>,
}

impl TransferQueue {
    pub(super) fn available(&self) -> usize {
        MAX_TRANSFER_ROWS.saturating_sub(self.rows.iter().filter(|row| row.listed()).count())
    }

    fn make_room(&mut self, count: usize) {
        // Reclaim the oldest history entries only. Failed rows own the plan
        // for a safe resume and must survive until the user resolves them.
        let evict = (self.rows.len() + count).saturating_sub(MAX_TRANSFER_ROWS);
        if evict == 0 {
            return;
        }
        let oldest: BTreeSet<_> = TransferPage::History
            .indices(&self.rows)
            .into_iter()
            .rev()
            .take(evict)
            .map(|index| self.rows[index].id)
            .collect();
        self.rows.retain(|row| {
            if !oldest.contains(&row.id) {
                return true;
            }
            if Some(row.batch) == self.summary_batch {
                self.summary_batch = None;
            }
            false
        });
    }

    pub(super) fn enqueue(&mut self, jobs: Vec<TransferJob>, policy: SftpConflictPolicy) -> bool {
        if jobs.is_empty() || jobs.len() > self.available() {
            return false;
        }
        self.make_room(jobs.len());
        // The batch ID is also the first job's ID, independent of display order.
        let batch = self.plans.next;
        self.summary_batch = Some(batch);
        for job in jobs {
            self.rows.push(TransferRow::new(
                self.plans.allocate(),
                batch,
                job,
                policy.clone(),
            ));
        }
        true
    }

    pub(super) fn active_transfers(&self) -> impl Iterator<Item = &TransferRow> {
        self.rows
            .iter()
            .filter(|row| !finished(&row.progress.state))
    }

    pub(super) fn has_work(&self) -> bool {
        self.active_transfers().any(|row| !row.waiting_for_name())
    }

    pub(super) fn pending_directions(&self) -> impl Iterator<Item = Direction> + '_ {
        self.active_transfers().map(|row| row.direction).chain(
            self.plans
                .deferred
                .iter()
                .map(|pending| pending.job.direction),
        )
    }

    pub(super) fn cancellable_ids(&self) -> impl Iterator<Item = usize> + '_ {
        self.active_transfers()
            .filter(|row| !row.cancel_requested)
            .map(|row| row.id)
            .chain(self.plans.deferred.iter().map(|pending| pending.id))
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
                        client.upload_tree(local.clone(), row.remote.clone(), row.policy.clone())
                    }
                    Direction::Download => {
                        client.download_tree(row.remote.clone(), local.clone(), row.policy.clone())
                    }
                }
            };
            match result {
                Ok(transfer) => {
                    row.retry = None;
                    let progress = transfer.progress();
                    row.transfer = Some(transfer);
                    self.uploaded_paths
                        .extend(row.update_progress(progress, &mut self.plans));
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
                    self.uploaded_paths
                        .extend(row.update_progress(progress, &mut self.plans));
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
        if self.plans.deferred.is_empty() {
            return false;
        }
        let count = self.available().min(self.plans.deferred.len());
        if count == 0 {
            return false;
        }
        self.make_room(count);
        for pending in self.plans.deferred.drain(..count) {
            self.rows.push(TransferRow::new(
                pending.id,
                pending.batch,
                pending.job,
                pending.policy,
            ));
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
        row.requeue(resume, |_| SftpConflictPolicy::ask());
        true
    }

    pub(super) fn failed_jobs(&self) -> impl Iterator<Item = &TransferRow> {
        self.rows.iter().filter(|row| row.can_retry_with_batch())
    }

    /// Do not include a job that failed while an overwrite confirmation was open.
    pub(super) fn retry_failed(&mut self, selected: &[usize]) -> bool {
        let mut changed = false;
        // A retry never inherits an old overwrite decision. Share new answers
        // only between the selected jobs from the same original batch.
        let mut batches = std::collections::BTreeMap::new();
        for row in &mut self.rows {
            if row.can_retry_with_batch() && selected.contains(&row.id) {
                row.requeue(true, |batch| {
                    batches
                        .entry(batch)
                        .or_insert_with(SftpConflictPolicy::ask)
                        .clone()
                });
                changed = true;
            }
        }
        changed
    }

    pub(super) fn dismiss_failed(&mut self, id: usize) -> bool {
        let Some(index) = self.rows.iter().position(|row| {
            row.id == id && matches!(row.progress.state, SftpTransferState::Failed(_))
        }) else {
            return false;
        };
        let row = self.rows.remove(index);
        if self.summary_batch == Some(row.batch) {
            self.summary_batch = None;
        }
        self.publish_deferred_downloads();
        true
    }

    pub(super) fn cancel(&mut self, id: usize) {
        if let Some(row) = self.rows.iter_mut().find(|row| row.id == id) {
            row.cancel(&mut self.plans);
            self.publish_deferred_downloads();
        }
    }

    pub(super) fn cancel_selected(&mut self, ids: &BTreeSet<usize>) {
        self.plans
            .deferred
            .retain(|pending| !ids.contains(&pending.id));
        for row in &mut self.rows {
            if ids.contains(&row.id) {
                row.cancel(&mut self.plans);
            }
        }
        self.publish_deferred_downloads();
    }

    pub(super) fn cancel_all(&mut self) {
        self.plans.deferred.clear();
        for row in &mut self.rows {
            row.cancel(&mut self.plans);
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

    #[test]
    fn almost_finished_transfers_show_the_remaining_bytes_and_the_same_percent() {
        let mut row = TransferRow::new(1, 0, upload("disk.iso"), SftpConflictPolicy::Rename);
        let total = 7_u64 << 30;
        row.progress.state = SftpTransferState::Running;
        row.progress.total_bytes = Some(total);
        row.progress.bytes_done = total - (40 << 20);
        let status = row.status().0;
        let activity = row.activity(1, 0);
        assert_eq!(activity.metric.as_deref(), Some("99%"));
        assert!(
            status.contains("99%") && status.contains("40.0 MiB"),
            "{status}"
        );
        assert!(activity.detail.contains(&status));
        row.progress.bytes_done = total;
        let finishing = row.status().0;
        assert_ne!(finishing, tr(i18n_key::TERMINAL_COMPLETED));
        assert!(!finishing.contains("7.0 GiB / 7.0 GiB"), "{finishing}");
        assert_eq!(row.activity(1, 0).metric.as_ref(), Some(&finishing));
        row.progress.total_bytes = None;
        assert_eq!(row.status().0, "7.0 GiB");
        assert_eq!(row.activity(1, 0).metric.as_deref(), Some("7.0 GiB"));
    }

    #[test]
    fn batch_cancel_tracks_deferred_downloads_across_promotion() {
        let mut queue = TransferQueue::default();
        let policy = SftpConflictPolicy::Rename;
        let pending = |name: &str| TransferJob {
            name: name.into(),
            remote: format!("/packages/{name}"),
            local: LocalTarget::NeedsName {
                directory: "destination".into(),
                is_dir: false,
            },
            direction: Direction::Download,
        };
        assert!(
            queue.enqueue(
                (0..MAX_TRANSFER_ROWS)
                    .map(|i| upload(&i.to_string()))
                    .collect(),
                policy.clone()
            )
        );
        queue.rows[0].progress.state = SftpTransferState::Failed("offline".into());
        queue.rows[1].cancel_requested = true;
        for name in ["promoted", "pending"] {
            queue.plans.defer(0, policy.clone(), pending(name));
        }
        let ids = queue.cancellable_ids().collect::<BTreeSet<_>>();
        assert_eq!(ids.len(), MAX_TRANSFER_ROWS);
        queue.rows[2].progress.state = SftpTransferState::Completed(SftpTransferOutcome::Skipped);
        assert!(queue.publish_deferred_downloads());
        queue.plans.defer(0, policy, pending("new"));
        queue.cancel_selected(&ids);
        assert!(matches!(
            queue.rows[0].progress.state,
            SftpTransferState::Failed(_)
        ));
        let active = queue.cancellable_ids().collect::<Vec<_>>();
        let remaining = queue.rows.iter().find(|r| r.name == "new").unwrap();
        assert_eq!(active, [remaining.id]);
    }

    #[test]
    fn history_uses_the_latest_completion_of_a_retried_job_without_reordering_the_queue() {
        let mut queue = TransferQueue::default();
        assert!(queue.enqueue(
            ["large", "second", "third", "last"].map(upload).into(),
            SftpConflictPolicy::Rename
        ));
        queue.cancel(0);
        assert!(queue.retry(0, false));
        queue.cancel(2);
        queue.rows[0].update_progress(
            SftpTransferProgress {
                state: SftpTransferState::Completed(SftpTransferOutcome::Transferred {
                    name: "large".into(),
                    files: 1,
                    skipped: 0,
                    needs_names: Default::default(),
                }),
                bytes_done: 32,
                total_bytes: Some(32),
            },
            &mut queue.plans,
        );
        assert_eq!(TransferPage::History.indices(&queue.rows), [0, 2]);
        assert_eq!(TransferPage::Queue.indices(&queue.rows), [1, 3]);
    }

    #[test]
    fn a_full_queue_reclaims_the_oldest_completion_even_if_it_was_queued_last() {
        let mut queue = TransferQueue::default();
        let jobs = (0..MAX_TRANSFER_ROWS)
            .map(|i| upload(&i.to_string()))
            .collect();
        assert!(queue.enqueue(jobs, SftpConflictPolicy::Rename));
        queue.cancel(MAX_TRANSFER_ROWS - 1);
        queue.cancel(0);
        assert!(queue.enqueue(vec![upload("new")], SftpConflictPolicy::Rename));
        assert!(queue.rows.iter().any(|row| row.id == 0));
        assert!(!queue.rows.iter().any(|row| row.id == MAX_TRANSFER_ROWS - 1));
    }

    #[test]
    fn full_queue_rejects_a_batch_atomically_until_a_failure_is_resolved() {
        let mut queue = TransferQueue::default();
        let policy = SftpConflictPolicy::Rename;
        queue.enqueue(
            (0..MAX_TRANSFER_ROWS)
                .map(|i| upload(&i.to_string()))
                .collect(),
            policy.clone(),
        );
        queue.poll(None);
        assert_eq!(queue.active_transfers().count(), 0);
        queue.enqueue(vec![upload("new")], policy.clone());
        assert_eq!(queue.rows.len(), MAX_TRANSFER_ROWS);
        assert!(
            queue
                .rows
                .iter()
                .all(|row| matches!(row.progress.state, SftpTransferState::Failed(_)))
        );
        assert_eq!(queue.summary_batch, Some(0));
        queue.plans.defer(0, policy, upload("deferred"));
        assert!(!queue.publish_deferred_downloads());
        assert_eq!(queue.plans.deferred.len(), 1);
        assert!(queue.retry(0, true));
        queue.rows[0].progress.state = SftpTransferState::Completed(SftpTransferOutcome::Skipped);
        assert!(queue.publish_deferred_downloads());
        assert!(queue.plans.deferred.is_empty());
        assert_eq!(queue.active_transfers().next().unwrap().name, "deferred");
        assert_eq!(queue.rows.len(), MAX_TRANSFER_ROWS);
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn batch_retry_does_not_pick_up_a_failure_between_press_and_release(
        app: &mut gpui::TestAppContext,
    ) {
        use crate::app::workspace::test_support;
        let (dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
        let (_server, files) = test_support::open_files(&ws, dir.path(), cx);
        files.update_in(cx, |view, _, cx| {
            ui::prompt::install(cx);
            view.queue.enqueue(
                ["a", "b", "c", "d"].map(upload).into(),
                SftpConflictPolicy::Rename,
            );
            view.queue.poll(None);
            view.queue.enqueue(
                ["later", "pending"].map(upload).into(),
                SftpConflictPolicy::Overwrite,
            );
            view.reveal_transfer(0, cx);
        });
        cx.run_until_parked();
        let point = cx.debug_bounds("retry-failed-transfers").unwrap().center();
        cx.simulate_mouse_down(point, gpui::MouseButton::Left, Default::default());
        files.update_in(cx, |view, _, cx| {
            view.queue.rows[4].progress.state = SftpTransferState::Failed("late failure".into());
            cx.notify();
        });
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("retry-failed-transfers")
                .unwrap()
                .contains(&point)
        );
        cx.simulate_mouse_up(point, gpui::MouseButton::Left, Default::default());
        cx.run_until_parked();
        files.read_with(cx, |view, _| {
            assert!(!view.prompts.is_busy(), "a new overwrite entered the retry");
            assert_eq!(view.queue.failed_jobs().count(), 5);
        });
        cx.simulate_click(point, Default::default());
        cx.run_until_parked();
        assert!(files.read_with(cx, |view, _| view.prompts.is_busy()));
        cx.simulate_keystrokes("escape");
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn batch_retry_never_restarts_cancelled_or_completed_jobs_and_requires_overwrite_consent(
        app: &mut gpui::TestAppContext,
    ) {
        use crate::app::workspace::test_support;
        let (dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
        let (_server, files) = test_support::open_files(&ws, dir.path(), cx);
        files.update_in(cx, |view, _, cx| {
            ui::prompt::install(cx);
            view.queue.enqueue(
                ["first", "second", "cancelled", "done"].map(upload).into(),
                SftpConflictPolicy::Rename,
            );
            view.queue.rows[1].policy = SftpConflictPolicy::Overwrite;
            view.queue.rows[2].progress.state = SftpTransferState::Cancelled;
            view.queue.rows[3].progress.state =
                SftpTransferState::Completed(SftpTransferOutcome::Skipped);
            view.queue.poll(None);
            cx.emit(FileTransferEvent::Updated);
            cx.notify();
        });
        cx.run_until_parked();
        let retry = cx
            .debug_bounds("retry-failed-transfers")
            .expect("two failures can be retried together");
        cx.simulate_click(retry.center(), Default::default());
        cx.run_until_parked();
        assert!(files.read_with(cx, |view, _| view.prompts.is_busy()));
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(files.read_with(cx, |view, _| !view.prompts.is_busy()
            && view.queue.active_transfers().count() == 0));
        cx.simulate_click(retry.center(), Default::default());
        cx.simulate_keystrokes("right enter");
        cx.run_until_parked();
        files.read_with(cx, |view, _| {
            let rows = &view.queue.rows;
            assert!(rows[..2].iter().all(|row| row.transfer.is_some()));
            assert_eq!(rows[1].policy, SftpConflictPolicy::Overwrite);
            assert!(matches!(
                rows[2].progress.state,
                SftpTransferState::Cancelled
            ));
            assert!(matches!(
                rows[3].progress.state,
                SftpTransferState::Completed(_)
            ));
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn a_pending_picker_blocks_transfer_clicks_only_until_it_closes(
        app: &mut gpui::TestAppContext,
    ) {
        use crate::app::workspace::test_support;
        let (dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
        let (_server, files) = test_support::open_files(&ws, dir.path(), cx);
        files.update_in(cx, |view, _, cx| {
            view.queue
                .enqueue(vec![upload("pending")], SftpConflictPolicy::Skip);
            view.reveal_transfer(0, cx);
        });
        cx.run_until_parked();
        let cancel = cx.debug_bounds("cancel-transfer-0").unwrap().center();
        let picker = files.read_with(cx, |view, _| view.prompts.acquire().unwrap());
        cx.simulate_click(cancel, Default::default());
        cx.run_until_parked();
        assert!(files.read_with(cx, |view, _| matches!(
            view.queue.rows[0].progress.state,
            SftpTransferState::Queued
        )));
        drop(picker);
        cx.simulate_click(cancel, Default::default());
        cx.run_until_parked();
        assert!(files.read_with(cx, |view, _| matches!(
            view.queue.rows[0].progress.state,
            SftpTransferState::Cancelled
        )));
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn retrying_a_single_upload_reveals_it_even_behind_a_full_queue(
        app: &mut gpui::TestAppContext,
    ) {
        use crate::app::workspace::test_support;
        let (dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
        let (_server, files) = test_support::open_files(&ws, dir.path(), cx);
        let source = dir.path().join("report.txt");
        std::fs::write(&source, b"new report").unwrap();
        files.update_in(cx, |view, _, cx| {
            view.enqueue_upload("/data".into(), &vec![source; 8], cx);
            view.queue.rows[7].progress.state = SftpTransferState::Failed("interrupted".into());
            view.reveal_transfer(7, cx);
        });
        cx.run_until_parked();
        let restart = cx.debug_bounds("restart-transfer-7").unwrap();
        cx.simulate_click(restart.center(), Default::default());
        cx.run_until_parked();
        let row = cx
            .debug_bounds("cancel-transfer-7")
            .expect("retried upload should stay in view");
        let header = cx.debug_bounds("toggle-file-transfers").unwrap();
        let badge = cx.debug_bounds("background-transfers").unwrap();
        assert!(row.top() >= header.bottom() && row.bottom() <= badge.top());
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn transfer_details_and_overwrite_consent_wait_for_address_paste(
        app: &mut gpui::TestAppContext,
    ) {
        use crate::app::workspace::test_support;
        let (dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
        let (_server, files) = test_support::open_files(&ws, dir.path(), cx);
        super::super::interaction_tests::select_report(&files, cx);
        files.update_in(cx, |view, _, cx| {
            ui::prompt::install(cx);
            view.queue
                .enqueue(vec![upload("previous")], SftpConflictPolicy::Overwrite);
            view.queue.poll(None);
            view.reveal_transfer(0, cx);
        });
        cx.run_until_parked();
        for (button, path) in [
            ("transfer-error-0", "/other"),
            ("restart-transfer-0", "/data"),
        ] {
            let copy =
                cx.update(|_, cx| crate::app::clipboard::SelectionBuffer::Clipboard.request(cx));
            cx.simulate_keystrokes("ctrl-l ctrl-v");
            let point = cx.debug_bounds(button).unwrap().center();
            cx.simulate_click(point, Default::default());
            cx.update(|_, cx| copy.publish(path.into(), cx));
            cx.run_until_parked();
            cx.simulate_keystrokes("enter");
            super::super::navigation::finish_listing(&files, cx);
            files.read_with(cx, |view, _| assert_eq!(view.directory, path, "{button}"));

            cx.simulate_click(point, Default::default());
            cx.run_until_parked();
            assert!(files.read_with(cx, |view, _| view.prompts.is_busy()));
            cx.simulate_keystrokes("escape");
            cx.run_until_parked();
        }
        files.read_with(cx, |view, _| {
            assert!(!view.prompts.is_busy());
            assert_eq!(view.queue.failed_jobs().count(), 1);
            assert!(view.queue.rows[0].transfer.is_none());
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn saturated_queue_retains_unnamed_downloads_in_close_warnings_and_accepts_new_work_after_dismissal(
        app: &mut gpui::TestAppContext,
    ) {
        use crate::app::workspace::test_support;
        let (dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
        let (_server, files) = test_support::open_files(&ws, dir.path(), cx);
        files.update_in(cx, |view, _, cx| {
            let policy = SftpConflictPolicy::Rename;
            let queue = &mut view.queue;
            queue.enqueue(
                (0..MAX_TRANSFER_ROWS)
                    .map(|n| upload(&n.to_string()))
                    .collect(),
                policy.clone(),
            );
            queue.poll(None);
            let mut waiting = upload("reserved");
            waiting.direction = Direction::Download;
            waiting.local = LocalTarget::NeedsName {
                directory: dir.path().into(),
                is_dir: false,
            };
            queue.plans.defer(0, policy.clone(), waiting);
            view.enqueue(vec![upload("new")], cx);
            assert!(view.error.is_some());
            let mut warnings = Vec::new();
            view.append_close_warnings(&mut warnings);
            assert!(warnings.contains(&i18n_key::WORKSPACE_CLOSE_DOWNLOADS));
            assert!(view.queue.dismiss_failed(0));
            assert_eq!(
                view.queue.active_transfers().next().unwrap().name,
                "reserved"
            );
            assert!(!view.queue.enqueue(vec![upload("new")], policy));
            assert!(view.queue.dismiss_failed(1));
            view.enqueue(vec![upload("new")], cx);
            assert!(view.error.is_none());
            assert_eq!(view.queue.failed_jobs().count(), MAX_TRANSFER_ROWS - 2);
            assert_eq!(view.queue.rows.last().unwrap().name, "new");
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn revealing_a_failed_job_uses_its_section_and_dismisses_only_its_record(
        app: &mut gpui::TestAppContext,
    ) {
        use crate::app::workspace::test_support;
        let (dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
        let (_server, files) = test_support::open_files(&ws, dir.path(), cx);
        files.update_in(cx, |view, _, cx| {
            view.queue.enqueue(
                [
                    "queued",
                    "server-production-weekly-archive.tar.gz",
                    "history",
                ]
                .map(upload)
                .into(),
                SftpConflictPolicy::Skip,
            );
            view.queue.rows[1].progress.state =
                SftpTransferState::Failed("unavailable remote path ".repeat(10));
            view.queue.rows[2].progress.state =
                SftpTransferState::Completed(SftpTransferOutcome::Skipped);
            view.reveal_transfer(1, cx);
            cx.notify();
        });
        cx.run_until_parked();
        let row = cx.debug_bounds("revealed-file-transfer-1").unwrap();
        let name = cx.debug_bounds("transfer-name-1").unwrap();
        let remove = cx.debug_bounds("dismiss-failed-transfer-1").unwrap();
        assert!(
            name.size.width >= px(100.),
            "truncated filename {name:?} in {row:?}"
        );
        assert!(row.right() >= remove.right());
        cx.simulate_click(remove.center(), Default::default());
        cx.run_until_parked();
        files.read_with(cx, |view, _| {
            assert_eq!(
                view.queue.rows.iter().map(|r| r.id).collect::<Vec<_>>(),
                [0, 2]
            );
            assert_eq!(view.queue.active_transfers().count(), 1);
            assert_eq!(view.transfer_activity().unwrap().failed, 0);
        });
    }

    #[test]
    fn queue_pressure_keeps_failed_jobs_retryable_including_deferred_children() {
        for deferred in [false, true] {
            let mut queue = TransferQueue::default();
            let policy = SftpConflictPolicy::Rename;
            queue.enqueue(
                (0..MAX_TRANSFER_ROWS)
                    .map(|i| upload(&i.to_string()))
                    .collect(),
                policy.clone(),
            );
            queue.rows[0].progress.state = SftpTransferState::Failed("interrupted".into());
            queue.rows[1].progress.state =
                SftpTransferState::Completed(SftpTransferOutcome::Skipped);
            if deferred {
                queue.plans.defer(0, policy, upload("next"));
                assert!(queue.publish_deferred_downloads());
            } else {
                queue.enqueue(vec![upload("next")], policy);
            }
            assert!(queue.retry(0, true), "lost failed job while making space");
            assert_eq!(queue.active_transfers().count(), MAX_TRANSFER_ROWS);
            assert!(queue.rows.len() <= MAX_TRANSFER_ROWS);
        }
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn a_transfer_badge_press_cannot_follow_a_replacement_job(app: &mut gpui::TestAppContext) {
        use crate::app::workspace::test_support;
        let (dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
        let (_server, files) = test_support::open_files(&ws, dir.path(), cx);
        files.update_in(cx, |view, _, cx| {
            view.queue
                .enqueue(vec![upload("first")], SftpConflictPolicy::Rename);
            cx.emit(FileTransferEvent::Updated);
            cx.notify();
        });
        cx.run_until_parked();
        let point = cx.debug_bounds("background-transfers").unwrap().center();
        cx.simulate_mouse_down(point, gpui::MouseButton::Left, Default::default());
        files.update_in(cx, |view, _, cx| {
            view.queue.rows[0].progress.state =
                SftpTransferState::Completed(SftpTransferOutcome::Skipped);
            view.queue
                .enqueue(vec![upload("second")], SftpConflictPolicy::Rename);
            cx.emit(FileTransferEvent::Updated);
            cx.notify();
        });
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("background-transfers")
                .unwrap()
                .contains(&point)
        );
        cx.simulate_mouse_up(point, gpui::MouseButton::Left, Default::default());
        cx.run_until_parked();
        assert!(files.read_with(cx, |view, _| view.revealed_transfer.is_none()));
        cx.simulate_click(point, Default::default());
        cx.run_until_parked();
        assert!(cx.debug_bounds("revealed-file-transfer-1").is_some());
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn finishing_another_job_keeps_the_last_remaining_menu_selection(
        app: &mut gpui::TestAppContext,
    ) {
        use crate::app::workspace::test_support;
        let (dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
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
    fn transfer_search_never_turns_two_pasted_names_into_one_job(app: &mut gpui::TestAppContext) {
        use crate::app::workspace::test_support;
        let (dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
        let (_server, files) = test_support::open_files(&ws, dir.path(), cx);
        files.update_in(cx, |view, _, cx| {
            assert!(view.queue.enqueue(
                vec![upload("draft"), upload("daily report.txt")],
                SftpConflictPolicy::Rename,
            ));
            view.queue.poll(None);
            cx.emit(FileTransferEvent::Updated);
            cx.notify();
        });
        cx.run_until_parked();
        let badge = cx.debug_bounds("background-transfers").unwrap().center();
        cx.simulate_click(badge, Default::default());
        cx.simulate_input("draft");
        cx.update(|_, cx| {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                "daily\r\nreport.txt".into(),
            ))
        });
        cx.simulate_keystrokes("ctrl-a ctrl-v enter");
        cx.run_until_parked();
        assert!(files.read_with(cx, |view, _| view.revealed_transfer.is_none()));
        assert!(cx.debug_bounds("input-validation-error").is_some());
        cx.simulate_keystrokes("ctrl-a");
        cx.simulate_input("daily report.txt");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(cx.debug_bounds("revealed-file-transfer-1").is_some());
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn transfer_menu_prefers_the_complete_filename_and_keeps_other_jobs_reachable(
        app: &mut gpui::TestAppContext,
    ) {
        use crate::app::workspace::test_support;
        let (dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
        let (_server, files) = test_support::open_files(&ws, dir.path(), cx);
        files.update_in(cx, |view, _, cx| {
            assert!(view.queue.enqueue(
                vec![upload("backup-report.txt"), upload("report.txt")],
                SftpConflictPolicy::Rename,
            ));
            view.queue.poll(None);
            cx.emit(FileTransferEvent::Updated);
            cx.notify();
        });
        cx.run_until_parked();
        for (key, expected) in [
            ("enter", "revealed-file-transfer-1"),
            ("down enter", "revealed-file-transfer-0"),
            ("click", "revealed-file-transfer-1"),
        ] {
            let badge = cx.debug_bounds("background-transfers").unwrap().center();
            cx.simulate_click(badge, Default::default());
            cx.run_until_parked();
            cx.simulate_input("report.txt");
            cx.run_until_parked();
            if key == "click" {
                let row = cx.debug_bounds("selected-transfer-menu-row").unwrap();
                cx.simulate_click(row.center(), Default::default());
            } else {
                cx.simulate_keystrokes(key);
            }
            cx.run_until_parked();
            assert!(
                cx.debug_bounds(expected).is_some(),
                "{key} did not reveal {expected}"
            );
        }
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn transfer_menu_finds_the_right_copy_of_a_failed_upload_by_directory(
        app: &mut gpui::TestAppContext,
    ) {
        use crate::app::workspace::test_support;
        let (dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
        let (_server, files) = test_support::open_files(&ws, dir.path(), cx);
        files.update_in(cx, |view, _, cx| {
            let mut second = upload("report.txt");
            second.remote = "/staging/report.txt".into();
            assert!(view.queue.enqueue(
                vec![upload("report.txt"), second],
                SftpConflictPolicy::Rename
            ));
            view.queue.poll(None);
            cx.emit(FileTransferEvent::Updated);
            cx.notify();
        });
        cx.run_until_parked();
        let badge = cx.debug_bounds("background-transfers").unwrap().center();
        cx.simulate_click(badge, Default::default());
        cx.run_until_parked();
        cx.simulate_input("missing");
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(files.read_with(cx, |view, _| view.revealed_transfer.is_none()));
        cx.simulate_keystrokes("ctrl-a");
        cx.simulate_input("staging");
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(cx.debug_bounds("revealed-file-transfer-1").is_some());
        assert!(cx.debug_bounds("revealed-file-transfer-0").is_none());
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn transfer_summary_and_reveal_agree_when_a_later_upload_fails(app: &mut gpui::TestAppContext) {
        use crate::app::workspace::test_support;
        let (dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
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
            let jobs = view.transfer_jobs().map(|(job, _)| job).collect::<Vec<_>>();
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
    fn batch_retry_only_picks_the_failures_seen_by_the_user_and_preserves_their_policy() {
        let mut queue = TransferQueue::default();
        queue.enqueue(
            ["one", "two", "later", "cancelled", "naming"]
                .map(upload)
                .into(),
            SftpConflictPolicy::Skip,
        );
        queue.rows[0].policy = SftpConflictPolicy::Rename;
        queue.rows[1].policy = SftpConflictPolicy::Overwrite;
        queue.rows[3].progress.state = SftpTransferState::Cancelled;
        queue.rows[4].local = LocalTarget::NeedsName {
            directory: "out".into(),
            is_dir: false,
        };
        queue.poll(None);
        queue.rows[2].progress.state = SftpTransferState::Running;
        let failed = queue.failed_jobs().map(|row| row.id).collect::<Vec<_>>();
        assert_eq!(failed, [0, 1]);
        queue.rows[2].progress.state = SftpTransferState::Failed("later".into());
        assert!(queue.retry_failed(&failed));
        assert!(!queue.retry_failed(&failed));
        assert_eq!(queue.rows[0].policy, SftpConflictPolicy::Rename);
        assert_eq!(queue.rows[1].policy, SftpConflictPolicy::Overwrite);
        assert_eq!(queue.rows[1].remote, "/packages/two");
        assert!(matches!(
            queue.rows[2].progress.state,
            SftpTransferState::Failed(_)
        ));
        assert!(matches!(
            queue.rows[3].progress.state,
            SftpTransferState::Cancelled
        ));
        assert!(queue.rows[4].waiting_for_name());
        assert!(!queue.dismiss_failed(0));
        assert!(queue.dismiss_failed(2));
        assert!(!queue.dismiss_failed(2));
        assert_eq!(queue.active_transfers().count(), 3);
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
