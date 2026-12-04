use super::*;
use crate::app::interaction::PromptPermit;
use crate::app::local_picker::{self, Purpose};
use std::io;

pub(super) type TransferJob = (Direction, PathBuf, String, String);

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
                    Ok((Direction::Upload, local, remote_join(&directory, &name), name))
                }).collect()
            }
            (Self::SaveAs(entry), [local]) => {
                let name = local
                    .file_name()
                    .ok_or(i18n_key::COMMON_COULD_NOT_OPEN_THE_FILE_PICKER_PLEASE_TRY_AGAIN)?;
                Ok(vec![(
                    Direction::Download,
                    local.clone(),
                    entry.path,
                    name.to_string_lossy().into_owned(),
                )])
            }
            (Self::DownloadInto(entries), [directory]) => entries
                .into_iter()
                .map(|entry| {
                    let target = local_transfer_path(directory, &entry.name).map_err(|_| {
                        i18n_key::CONNECTIONS_A_DIRECTORY_ENTRY_CONTAINS_A_PATH_SEPARATOR_OR_A_SPECIAL
                    })?;
                    Ok((
                        Direction::Download,
                        target,
                        entry.path,
                        entry.name,
                    ))
                })
                .collect(),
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
            (&jobs[0].1, &jobs[0].2, &jobs[0].3),
            (&saved, &remote_file.path, &String::from("renamed.txt"))
        );

        for batch in [vec![remote_dir.clone()], vec![remote_dir, remote_file]] {
            let plan = TransferRequest::download(batch.clone());
            assert!(matches!(plan.purpose(), Purpose::DownloadDirectory));
            let jobs = plan.jobs(vec![folder.clone()]).unwrap();
            let destinations: Vec<_> = jobs.iter().map(|job| job.1.clone()).collect();
            assert_eq!(
                destinations,
                batch
                    .iter()
                    .map(|entry| folder.join(&entry.name))
                    .collect::<Vec<_>>()
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_windows_batch_rejects_a_name_that_can_only_be_saved_under_another_name() {
        let name = "report:daily.csv";
        let file = entry(name, false);
        let folder = PathBuf::from("destination");
        let batch = TransferRequest::download(vec![entry("log.txt", false), file.clone()]);
        assert!(batch.jobs(vec![folder.clone()]).is_err());

        let renamed = folder.join("daily.csv");
        let jobs = TransferRequest::download(vec![file])
            .jobs(vec![renamed.clone()])
            .unwrap();
        assert_eq!(jobs[0].1, renamed);
        assert_eq!(jobs[0].2, "/remote/report:daily.csv");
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
