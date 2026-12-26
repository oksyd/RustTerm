use super::*;
use crate::app::{
    forms::ProfileKind,
    local_picker::{self, Purpose},
};
use rustterm::config::{Connection, RdpConfig};
use std::{
    fs,
    io::{Read, Write},
    path::Path,
};

fn valid_extension(path: &Path) -> bool {
    path.extension()
        .is_some_and(|s| s.eq_ignore_ascii_case("rdp"))
}

fn read(path: &Path) -> Result<Profile, Message> {
    let failed = || Message::new(i18n_key::RDP_FILE_READ_FAILED);
    if !valid_extension(path) || !fs::symlink_metadata(path).is_ok_and(|m| m.is_file()) {
        return Err(failed());
    }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
    }
    let file = options.open(path).map_err(|_| failed())?;
    if !file
        .metadata()
        .is_ok_and(|m| m.is_file() && m.len() <= RdpConfig::MAX_RDP_FILE_SIZE as u64)
    {
        return Err(failed());
    }
    let mut bytes = Vec::new();
    file.take(RdpConfig::MAX_RDP_FILE_SIZE as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| failed())?;
    let config = RdpConfig::import_rdp(&bytes).map_err(Message::from_error)?;
    let name = path
        .file_stem()
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.contains(char::is_control))
        .unwrap_or(&config.host)
        .to_owned();
    Ok(Profile::rdp(name, config))
}

fn save(path: &Path, bytes: &[u8]) -> Result<(), Message> {
    let failed = || Message::new(i18n_key::RDP_FILE_WRITE_FAILED);
    if !valid_extension(path) {
        return Err(failed());
    }
    let mut file =
        tempfile::NamedTempFile::new_in(path.parent().ok_or_else(failed)?).map_err(|_| failed())?;
    file.write_all(bytes)
        .and_then(|_| file.as_file().sync_all())
        .map_err(|_| failed())?;
    file.persist_noclobber(path)
        .map_err(|error| match error.error.kind() {
            std::io::ErrorKind::AlreadyExists => Message::new(i18n_key::RDP_FILE_EXISTS),
            _ => failed(),
        })?;
    Ok(())
}

impl Workspace {
    pub(super) fn open_rdp_file(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.process_rdp_file(async move { Some(vec![path]) }, None, window, cx);
    }

    pub(super) fn pick_rdp_file(
        &mut self,
        profile: Option<Profile>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.primary.state.is_locked() || self.host_state(window).prompts.is_busy() {
            return;
        }
        let (purpose, output) = if let Some(profile) = profile {
            let Connection::Rdp(config) = profile.connection else {
                return;
            };
            let bytes = match config.export_rdp() {
                Ok(bytes) => bytes,
                Err(error) => {
                    self.notices.report_in(
                        window,
                        NoticeSource::RdpFile,
                        Message::from_error(error),
                    );
                    cx.notify();
                    return;
                }
            };
            let filename = format!(
                "{}.rdp",
                profile
                    .name
                    .replace(['\\', '/', ':', '*', '?', '"', '<', '>', '|'], "_")
            );
            (Purpose::SaveRdp(filename), Some(bytes))
        } else {
            (Purpose::OpenRdp, None)
        };
        let response = local_picker::pick(purpose, "", window, cx);
        self.process_rdp_file(response, output, window, cx);
    }

    fn process_rdp_file(
        &mut self,
        paths: impl Future<Output = Option<Vec<PathBuf>>> + 'static,
        output: Option<Vec<u8>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(permit) = self.host_state(window).prompts.acquire() else {
            return;
        };
        cx.spawn_in(window, async move |this, cx| {
            let Some(mut paths) = paths.await else {
                return;
            };
            let Some(path) = paths.pop() else {
                return;
            };
            if !permit.is_valid() || !paths.is_empty() {
                return;
            }
            let result = cx
                .background_executor()
                .spawn(async move {
                    if let Some(bytes) = output {
                        let path = if path.extension().is_none() {
                            path.with_extension("rdp")
                        } else {
                            path
                        };
                        save(&path, &bytes).map(|_| None)
                    } else {
                        read(&path).map(Some)
                    }
                })
                .await;
            let _ = Self::update_host(&this, cx.window_handle(), cx, |this, window, cx| {
                let valid = permit.is_valid();
                drop(permit);
                if !valid || this.primary.state.is_locked() {
                    return;
                }
                match result {
                    Ok(profile) => {
                        this.notices
                            .resolve_in(window.window_handle().window_id(), NoticeSource::RdpFile);
                        if let Some(profile) = profile {
                            this.review_rdp_file(profile, window, cx);
                        }
                    }
                    Err(message) => this
                        .notices
                        .report_in(window, NoticeSource::RdpFile, message),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn review_rdp_file(
        &mut self,
        mut profile: Profile,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        profile.group = self.selected_library_group();
        self.edit_profile(Some(profile), ProfileKind::Rdp, window, cx);
        if let Some(Modal::Profile { form, .. }) = &self.primary.ui.dialog.modal {
            form.update(cx, |form, _| form.mark_imported_rdp());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rdp_file_export_is_atomic_and_never_overwrites_existing_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Desktop.rdp");
        let file = b"full address:s:desktop.example\r\nusername:s:user\r\n";
        save(&path, file).unwrap();
        assert!(save(&path, b"replacement").is_err());
        assert_eq!(fs::read(&path).unwrap(), file);
        let profile = read(&path).unwrap();
        assert_eq!(profile.name, "Desktop");
        let Connection::Rdp(config) = profile.connection else {
            panic!()
        };
        assert_eq!(config.host, "desktop.example");
        assert!(read(dir.path()).is_err());
        assert!(save(&dir.path().join("desktop.cmd"), file).is_err());
    }
    #[cfg(all(target_os = "linux", not(feature = "rdp-enterprise")))]
    #[gpui::test]
    fn gateway_file_cannot_be_edited_as_a_direct_profile(app: &mut gpui::TestAppContext) {
        let (directory, workspace, ref mut cx) =
            super::super::test_support::workspace(app, AppConfig::default());
        let path = directory.path().join("Gateway.rdp");
        fs::write(
            &path,
            b"full address:s:desktop.example\r\ngatewayhostname:s:gateway.example\r\ngatewayusagemethod:i:1\r\n",
        ).unwrap();
        let profile = read(&path).unwrap();
        workspace.update_in(cx, |this, window, cx| {
            let before = this.config.profiles.len();
            this.review_rdp_file(profile, window, cx);
            assert!(this.primary.ui.dialog.modal.is_none());
            assert!(
                this.notices
                    .latest()
                    .is_some_and(|m| m.render().contains("rdp-enterprise"))
            );
            assert_eq!(this.config.profiles.len(), before);
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn rdp_file_review_creates_a_new_unsaved_profile(app: &mut gpui::TestAppContext) {
        let (directory, workspace, ref mut cx) =
            super::super::test_support::workspace(app, AppConfig::default());
        let path = directory.path().join("Review.rdp");
        fs::write(
            &path,
            b"full address:s:desktop.example\r\nusername:s:user\r\n",
        )
        .unwrap();
        let profile = read(&path).unwrap();
        workspace.update_in(cx, |this, window, cx| {
            let before = this.config.profiles.len();
            this.review_rdp_file(profile, window, cx);
            let Some(Modal::Profile { form, .. }) = &this.primary.ui.dialog.modal else {
                panic!()
            };
            let form = form.read(cx);
            assert!(form.original.is_none());
            assert!(form.is_dirty(cx));
            assert_eq!(
                form.profile(&this.config.profiles, cx).unwrap().name,
                "Review"
            );
            assert_eq!(this.config.profiles.len(), before);
        });
    }
}
