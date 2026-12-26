use super::*;
use crate::app::local_picker::{self, Purpose};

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
            Self::UploadTo(directory) => Purpose::UploadItems(directory.clone()),
            Self::SaveAs(entry) => Purpose::SaveFile(entry.name.clone()),
            Self::DownloadInto(entries) => Purpose::DownloadItems(entries.len()),
        }
    }

    fn jobs(self, paths: &[PathBuf]) -> Result<Vec<TransferJob>, rustterm::i18n::Message> {
        match (self, paths) {
            (Self::UploadTo(directory), _) => {
                if paths.len() > MAX_TRANSFER_ROWS {
                    return Err(rustterm::i18n::Message::with_arg(
                        i18n_key::SFTP_SELECT_AT_MOST_LIMIT_FILES_AT_A_TIME_UPLOAD_LARGER,
                        "limit",
                        MAX_TRANSFER_ROWS,
                    ));
                }
                paths.iter().map(|local| {
                    let name = local.file_name()
                        .and_then(|name| name.to_str())
                        .filter(|name| valid_remote_name(name))
                        .ok_or(i18n_key::TERMINAL_A_SELECTED_FILE_HAS_AN_UNSUPPORTED_NAME_RENAME_IT_AND)?;
                    Ok(TransferJob {
                        direction: Direction::Upload,
                        local: LocalTarget::Ready(local.clone()),
                        remote: remote_join(&directory, name),
                        name: name.to_owned(),
                    })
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

impl FileTransferView {
    pub(super) fn enqueue_upload(
        &mut self,
        directory: String,
        paths: &[PathBuf],
        cx: &mut Context<Self>,
    ) {
        self.enqueue_request(TransferRequest::UploadTo(directory), paths, cx);
    }

    fn enqueue_request(
        &mut self,
        request: TransferRequest,
        paths: &[PathBuf],
        cx: &mut Context<Self>,
    ) {
        match request.jobs(paths) {
            Ok(jobs) => self.enqueue(jobs, cx),
            Err(error) => self.error = Some(error),
        }
    }

    pub(super) fn choose_upload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.pick_transfer(
            TransferRequest::UploadTo(self.directory.clone()),
            window,
            cx,
        );
    }

    pub(super) fn download_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.download_entries(self.selected_entries(), window, cx);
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
        if entries.len() > self.queue.available() {
            self.blocked_download = Some(entries.len());
            self.error = None;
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
        if self.session_unavailable().is_some() {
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
            .iter_mut()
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
        if let Some(name) = path.file_name() {
            row.name = name.to_string_lossy().into_owned();
        }
        row.local = LocalTarget::Ready(path);
        // Naming an incompatible child is a new, explicit destination.
        row.policy = SftpConflictPolicy::ask();
        self.editor = None;
        self.error = None;
        self.drive_queue(Some(id), cx);
        self.focus_handle(cx).focus(window, cx);
    }

    fn pick_transfer(
        &mut self,
        request: TransferRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.listing_unavailable().is_some() {
            return;
        }
        let Some(permit) = self.prompts.acquire() else {
            return;
        };
        self.prompt_pending = true;
        let generation = self.generation;
        let connection = self.terminal.read(cx).operation_target();
        let capacity = cx.new(|_| self.queue.available());
        let slots = capacity.clone();
        let observer = cx.observe_self(move |view, cx| {
            let available = view.queue.available();
            if available != *slots.read(cx) {
                slots.write(cx, available);
            }
        });
        let response = local_picker::pick_with_capacity(
            request.purpose(),
            &connection,
            Some(capacity),
            window,
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            let paths = response.await;
            drop(observer);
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
                if let Some(paths) = paths {
                    this.enqueue_request(request, &paths, cx);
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
    fn upload_uses_the_same_remote_folder_for_the_picker_and_jobs() {
        let plan = TransferRequest::UploadTo("/srv/reports".into());
        let Purpose::UploadItems(folder) = plan.purpose() else {
            panic!("expected an upload picker");
        };
        assert_eq!(folder, "/srv/reports");
        let jobs = plan.jobs(&[PathBuf::from("report.txt")]).unwrap();
        assert_eq!(jobs[0].remote, format!("{folder}/report.txt"));
    }

    #[test]
    fn a_single_file_keeps_the_chosen_save_name_while_folders_and_batches_keep_remote_names() {
        let folder = PathBuf::from("destination");
        let remote_file = entry("source.txt", false);
        let remote_dir = entry("archive", true);
        let saved = folder.join("renamed.txt");
        let plan = TransferRequest::download(vec![remote_file.clone()]);
        assert!(matches!(plan.purpose(), Purpose::SaveFile(name) if name == "source.txt"));
        let jobs = plan.jobs(std::slice::from_ref(&saved)).unwrap();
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
            assert!(
                matches!(plan.purpose(), Purpose::DownloadItems(count) if count == batch.len())
            );
            let jobs = plan.jobs(std::slice::from_ref(&folder)).unwrap();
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
        let jobs = batch.jobs(std::slice::from_ref(&folder)).unwrap();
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
            .jobs(std::slice::from_ref(&renamed))
            .unwrap();
        assert_eq!(jobs[0].local, LocalTarget::Ready(renamed));
        assert_eq!(jobs[0].remote, "/remote/report:daily.csv");
    }
}
