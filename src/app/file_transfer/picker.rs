use super::*;
use crate::app::interaction::PromptPermit;
use crate::app::local_picker::{self, Purpose};
use std::io;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum LocalTarget {
    Ready(PathBuf),
    NeedsName { directory: PathBuf, is_dir: bool },
}

pub(super) struct TransferJob {
    pub(super) direction: Direction,
    pub(super) local: LocalTarget,
    pub(super) remote: String,
    pub(super) name: String,
}

impl TransferJob {
    fn download(entry: SftpEntry, local: LocalTarget) -> Self {
        Self {
            direction: Direction::Download,
            local,
            remote: entry.path,
            name: entry.name,
        }
    }

    pub(super) fn needs_name(directory: PathBuf, entry: SftpEntry) -> Self {
        let local = LocalTarget::NeedsName {
            directory,
            is_dir: entry.is_dir,
        };
        Self::download(entry, local)
    }
}

enum TransferRequest {
    UploadTo(String),
    SaveAs(SftpEntry),
    DownloadInto(Vec<SftpEntry>),
}

impl TransferRequest {
    fn download(entries: Vec<SftpEntry>) -> Self {
        if let [entry] = entries.as_slice()
            && !entry.is_dir
        {
            Self::SaveAs(entry.clone())
        } else {
            Self::DownloadInto(entries)
        }
    }

    fn purpose(&self) -> Purpose {
        match self {
            Self::UploadTo(_) => Purpose::UploadItems,
            Self::SaveAs(entry) => Purpose::SaveFile(entry.name.clone()),
            Self::DownloadInto(_) => Purpose::DownloadDirectory,
        }
    }

    fn jobs(self, paths: Vec<PathBuf>) -> Result<Vec<TransferJob>, rustterm::i18n::Message> {
        match (self, paths.as_slice()) {
            (Self::UploadTo(directory), _) => {
                if paths.len() > MAX_TRANSFER_ROWS {
                    return Err(rustterm::i18n::Message::with_arg(
                        i18n_key::SFTP_SELECT_AT_MOST_LIMIT_FILES_AT_A_TIME_UPLOAD_LARGER,
                        "limit",
                        MAX_TRANSFER_ROWS,
                    ));
                }
                paths.into_iter().map(|local| {
                    let name = local.file_name()
                        .and_then(|name| name.to_str())
                        .filter(|name| valid_remote_name(name))
                        .ok_or(i18n_key::TERMINAL_A_SELECTED_FILE_HAS_AN_UNSUPPORTED_NAME_RENAME_IT_AND)?
                        .to_owned();
                    Ok(TransferJob {direction: Direction::Upload, local: LocalTarget::Ready(local), remote:remote_join(&directory, &name), name})
                }).collect()
            }
            (Self::SaveAs(entry), [local]) => {
                let name = local
                    .file_name()
                    .ok_or(i18n_key::COMMON_COULD_NOT_OPEN_THE_FILE_PICKER_PLEASE_TRY_AGAIN)?;
                Ok(vec![TransferJob {
                    direction: Direction::Download,
                    local: LocalTarget::Ready(local.clone()),
                    remote: entry.path,
                    name: name.to_string_lossy().into_owned(),
                }])
            }
            (Self::DownloadInto(entries), [directory]) => Ok(entries
                .into_iter()
                .map(|entry| match local_transfer_path(directory, &entry.name) {
                    Ok(path) => TransferJob::download(entry, LocalTarget::Ready(path)),
                    Err(_) => TransferJob::needs_name(directory.clone(), entry),
                })
                .collect()),
            _ => Err(i18n_key::COMMON_COULD_NOT_OPEN_THE_FILE_PICKER_PLEASE_TRY_AGAIN.into()),
        }
    }
}

enum SaveConflict {
    New,
    ExistingFile,
}

fn save_conflict(path: &Path) -> io::Result<SaveConflict> {
    match std::fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(SaveConflict::New),
        Ok(metadata) if metadata.is_file() => Ok(SaveConflict::ExistingFile),
        Ok(_) => Err(io::ErrorKind::InvalidInput.into()),
        Err(error) => Err(error),
    }
}

async fn save_policy(
    path: PathBuf,
    permit: &PromptPermit,
    cx: &mut gpui::AsyncWindowContext,
) -> Result<Option<SftpConflictPolicy>, rustterm::i18n::Message> {
    let local = path.clone();
    let conflict = cx
        .background_executor()
        .spawn(async move { save_conflict(&local) })
        .await;
    match conflict {
        // A new file appearing after selection must not be overwritten without consent.
        Ok(SaveConflict::New) => Ok(Some(SftpConflictPolicy::Skip)),
        Ok(SaveConflict::ExistingFile) if permit.is_valid() => {
            let answer = cx
                .prompt(
                    PromptLevel::Warning,
                    tr(i18n_key::SFTP_OVERWRITE_EXISTING_LOCAL_FILE),
                    Some(&escaped_name(&path.to_string_lossy())),
                    &[
                        gpui::PromptButton::cancel(tr(i18n_key::COMMON_CANCEL)),
                        gpui::PromptButton::new(tr(i18n_key::SFTP_OVERWRITE)),
                    ],
                )
                .await;
            Ok((answer == Ok(1)).then_some(SftpConflictPolicy::Overwrite))
        }
        Ok(_) => Ok(None),
        Err(error) if error.kind() == io::ErrorKind::InvalidInput => Err(
            i18n_key::SFTP_OVERWRITE_CANNOT_REPLACE_FOLDERS_SYMBOLIC_LINKS_OR_SPECIAL_FILES.into(),
        ),
        Err(error) => Err(rustterm::i18n::Message::with_arg(
            i18n_key::TERMINAL_FILE_SELECTION_FAILED_ERROR,
            "error",
            rustterm::i18n::Message::from_error(error),
        )),
    }
}

impl FileTransferView {
    pub(super) fn choose_upload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.pick_transfer(
            TransferRequest::UploadTo(self.directory.clone()),
            window,
            cx,
        );
    }

    pub(super) fn download_entries(
        &mut self,
        entries: Vec<SftpEntry>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if entries.is_empty() {
            return;
        }
        if entries
            .iter()
            .any(|entry| entry.is_symlink || !valid_remote_name(&entry.name))
        {
            self.error = Some(
                i18n_key::SFTP_DIRECTORY_TRANSFERS_DO_NOT_FOLLOW_SYMBOLIC_LINKS_OR_SPECIAL_FILES
                    .into(),
            );
            cx.notify();
            return;
        }
        if entries.len() > MAX_TRANSFER_ROWS {
            self.error = Some(rustterm::i18n::Message::with_arg(
                i18n_key::SFTP_SELECT_AT_MOST_LIMIT_FILES_AT_A_TIME_DOWNLOAD_LARGER,
                "limit",
                MAX_TRANSFER_ROWS,
            ));
            cx.notify();
            return;
        }
        self.pick_transfer(TransferRequest::download(entries), window, cx);
    }

    pub(super) fn edit_download_name(
        &mut self,
        id: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.unavailable_reason(false).is_some() {
            return;
        }
        let Some(row) = self
            .queue
            .rows
            .iter()
            .find(|row| row.id == id && row.waiting_for_name())
        else {
            return;
        };
        let LocalTarget::NeedsName { is_dir, .. } = row.local else {
            return;
        };
        self.edit_name(
            NameAction::Download {
                id,
                name: row.name.clone(),
                is_dir,
            },
            window,
            cx,
        );
    }

    pub(super) fn skip_download(&mut self, id: usize, cx: &mut Context<Self>) {
        if self.prompt_pending || self.prompts.is_blocked() {
            return;
        }
        if let Some(row) = self
            .queue
            .rows
            .iter_mut()
            .find(|row| row.id == id && row.waiting_for_name())
        {
            row.progress.state = SftpTransferState::Completed(SftpTransferOutcome::Skipped);
            if self.editor.as_ref().is_some_and(|editor| matches!(editor.action, NameAction::Download {id: editing, ..} if editing == id)) {
                self.editor = None;
            }
            self.queue.publish_deferred_downloads();
            self.refresh_completed_uploads(cx);
            cx.emit(FileTransferEvent::Updated);
            cx.notify();
        }
    }

    pub(super) fn submit_download_name(
        &mut self,
        id: usize,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(row) = self
            .queue
            .rows
            .iter()
            .find(|row| row.id == id && row.waiting_for_name())
        else {
            self.cancel_name(window, cx);
            return;
        };
        let LocalTarget::NeedsName { directory, .. } = &row.local else {
            return;
        };
        let Ok(path) = local_transfer_path(directory, name) else {
            self.error = Some(i18n_key::SFTP_INVALID_LOCAL_NAME.into());
            cx.notify();
            return;
        };
        let policy = row.policy;
        if policy != SftpConflictPolicy::Overwrite {
            self.queue_named_download(id, path, policy, cx);
            self.focus(window, cx);
            return;
        }
        let Some(permit) = self.prompts.acquire() else {
            return;
        };
        self.prompt_pending = true;
        let generation = self.generation;
        cx.spawn_in(window, async move |this, cx| {
            let result = save_policy(path.clone(), &permit, cx).await;
            let _ = this.update_in(cx, |this, window, cx| {
                if generation != this.generation {
                    return;
                }
                let valid = permit.is_valid();
                drop(permit);
                this.prompt_pending = false;
                if valid && !this.closed && this.client.is_connected() {
                    match result {
                        Ok(Some(policy)) => {
                            this.queue_named_download(id, path, policy, cx);
                            this.focus(window, cx);
                        }
                        Err(error) => this.error = Some(error),
                        Ok(None) => {}
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn queue_named_download(
        &mut self,
        id: usize,
        path: PathBuf,
        policy: SftpConflictPolicy,
        cx: &mut Context<Self>,
    ) {
        let Some(row) = self
            .queue
            .rows
            .iter_mut()
            .find(|row| row.id == id && row.waiting_for_name())
        else {
            return;
        };
        if let Some(name) = path.file_name() {
            row.name = name.to_string_lossy().into_owned();
        }
        row.local = LocalTarget::Ready(path);
        row.policy = policy;
        self.editor = None;
        self.error = None;
        self.drive_queue(cx);
    }

    fn pick_transfer(
        &mut self,
        request: TransferRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.unavailable_reason(true).is_some() {
            return;
        }
        let Some(permit) = self.prompts.acquire() else {
            return;
        };
        self.prompt_pending = true;
        let generation = self.generation;
        let connection = self.terminal.read(cx).display_name().to_owned();
        let response = local_picker::pick(request.purpose(), &connection, window, cx);
        let policy = self.conflict_policy;
        cx.spawn_in(window, async move |this, cx| {
            let paths = response.await;
            let policy = match (&request, paths.as_deref(), policy) {
                (TransferRequest::SaveAs(_), Some([path]), SftpConflictPolicy::Overwrite) => {
                    save_policy(path.clone(), &permit, cx).await
                }
                _ => Ok(Some(policy)),
            };
            let _ = this.update(cx, |this, cx| {
                if generation != this.generation {
                    return;
                }
                let valid = permit.is_valid();
                drop(permit);
                this.prompt_pending = false;
                if !valid || this.closed || !this.client.is_connected() {
                    cx.notify();
                    return;
                }
                match (paths, policy) {
                    (Some(paths), Ok(Some(policy))) => match request.jobs(paths) {
                        Ok(jobs) => this.enqueue(jobs, policy, cx),
                        Err(error) => this.error = Some(error),
                    },
                    (_, Err(error)) => this.error = Some(error),
                    _ => {}
                }
                this.refresh_completed_uploads(cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, dir: bool) -> SftpEntry {
        SftpEntry {
            name: name.into(),
            path: format!("/remote/{name}"),
            is_dir: dir,
            is_symlink: false,
            size: 0,
            modified: None,
        }
    }

    #[test]
    fn a_single_file_keeps_the_chosen_save_name_while_folders_and_batches_keep_remote_names() {
        let folder = PathBuf::from("destination");
        let remote_file = entry("source.txt", false);
        let remote_dir = entry("archive", true);
        let saved = folder.join("renamed.txt");
        let plan = TransferRequest::download(vec![remote_file.clone()]);
        assert!(matches!(plan.purpose(), Purpose::SaveFile(name) if name == "source.txt"));
        let jobs = plan.jobs(vec![saved.clone()]).unwrap();
        assert_eq!(
            (&jobs[0].local, &jobs[0].remote, &jobs[0].name),
            (
                &LocalTarget::Ready(saved),
                &remote_file.path,
                &String::from("renamed.txt")
            )
        );

        for batch in [vec![remote_dir.clone()], vec![remote_dir, remote_file]] {
            let plan = TransferRequest::download(batch.clone());
            assert!(matches!(plan.purpose(), Purpose::DownloadDirectory));
            let jobs = plan.jobs(vec![folder.clone()]).unwrap();
            let destinations: Vec<_> = jobs.into_iter().map(|job| job.local).collect();
            assert_eq!(
                destinations,
                batch
                    .iter()
                    .map(|entry| LocalTarget::Ready(folder.join(&entry.name)))
                    .collect::<Vec<_>>()
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_batch_downloads_keep_valid_items_and_offer_a_local_name_for_each_incompatible_item()
    {
        let name = "report:daily.csv";
        let file = entry(name, false);
        let folder = PathBuf::from("destination");
        let batch = TransferRequest::download(vec![entry("log.txt", false), file.clone()]);
        let jobs = batch.jobs(vec![folder.clone()]).unwrap();
        assert_eq!(jobs.len(), 2);
        assert_eq!(jobs[0].local, LocalTarget::Ready(folder.join("log.txt")));
        assert_eq!(
            jobs[1].local,
            LocalTarget::NeedsName {
                directory: folder.clone(),
                is_dir: false
            }
        );
        assert_eq!(jobs[0].remote, "/remote/log.txt");
        assert_eq!(jobs[1].remote, "/remote/report:daily.csv");

        let renamed = folder.join("daily.csv");
        let jobs = TransferRequest::download(vec![file])
            .jobs(vec![renamed.clone()])
            .unwrap();
        assert_eq!(jobs[0].local, LocalTarget::Ready(renamed));
        assert_eq!(jobs[0].remote, "/remote/report:daily.csv");
    }

    #[test]
    fn save_as_distinguishes_a_new_path_from_a_replaceable_file_and_rejects_special_targets() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("report.txt");
        assert!(matches!(save_conflict(&file).unwrap(), SaveConflict::New));
        std::fs::write(&file, b"original").unwrap();
        assert!(matches!(
            save_conflict(&file).unwrap(),
            SaveConflict::ExistingFile
        ));
        assert!(save_conflict(dir.path()).is_err());
        #[cfg(unix)]
        {
            let link = dir.path().join("link");
            std::os::unix::fs::symlink(&file, &link).unwrap();
            assert!(save_conflict(&link).is_err());
        }
    }

    #[gpui::test]
    fn an_existing_save_destination_requires_explicit_overwrite(app: &mut gpui::TestAppContext) {
        use futures_util::FutureExt;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("report.txt");
        std::fs::write(&path, b"original").unwrap();
        let cx = app.add_empty_window();
        for (keys, expected) in [
            ("enter", None),
            ("right enter", Some(SftpConflictPolicy::Overwrite)),
        ] {
            let permit = PromptGate::default().acquire().unwrap();
            let target = path.clone();
            let task = cx.update(|window, cx| {
                ui::prompt::install(cx);
                window.spawn(cx, async move |cx| save_policy(target, &permit, cx).await)
            });
            let mut task = std::pin::pin!(task);
            cx.run_until_parked();
            assert!(task.as_mut().now_or_never().is_none());
            cx.simulate_keystrokes(keys);
            assert_eq!(task.now_or_never(), Some(Ok(expected)));
        }
    }
}
