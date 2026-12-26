use gpui::{Context, Task};
use rustterm::{
    config::Settings,
    i18n::{Message, messages as key},
    update::{self, Installation, Progress, Release, UpdateControl},
};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

#[derive(Default)]
pub enum Status {
    #[default]
    Idle,
    Checking,
    Current,
    Available,
    Preparing,
    Downloading {
        received: u64,
        total: u64,
        bytes_per_second: u64,
    },
    Verifying,
    Installing,
    Installed,
    Ready,
}

impl Status {
    fn progress(progress: Progress, started: &mut Option<Instant>, now: Instant) -> Self {
        match progress {
            Progress::Download { received, total } => {
                // Start timing when the archive stream opens, after the checksum request.
                let elapsed = now
                    .duration_since(*started.get_or_insert(now))
                    .as_secs_f64();
                Self::Downloading {
                    received,
                    total,
                    bytes_per_second: if elapsed > 0. {
                        (received as f64 / elapsed) as u64
                    } else {
                        0
                    },
                }
            }
            Progress::Verifying => Self::Verifying,
            Progress::Installing => Self::Installing,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AutomaticUpdates {
    Disabled,
    Check,
    DownloadPortable,
}

impl AutomaticUpdates {
    fn from_settings(settings: &Settings) -> Self {
        if !settings.check_updates {
            Self::Disabled
        } else if settings.auto_download_portable_updates {
            Self::DownloadPortable
        } else {
            Self::Check
        }
    }

    fn should_download(self, portable: bool, control: &UpdateControl) -> bool {
        self == Self::DownloadPortable && portable && !control.is_cancelled()
    }
}

pub struct Updates {
    pub status: Status,
    pub last_checked: Option<chrono::DateTime<chrono::Local>>,
    pub error: Option<Message>,
    pub release: Option<Release>,
    pub installation: Option<Installation>,
    automatic: AutomaticUpdates,
    proxy: String,
    cancel: Arc<UpdateControl>,
    _schedule: Task<()>,
    operation: Option<Task<()>>,
}
impl Updates {
    pub fn new(settings: &Settings, cx: &mut Context<Self>) -> Self {
        let schedule = cx.spawn(async move |this, cx| {
            // Leave startup/credential restoration responsive and do not open a modal.
            cx.background_executor().timer(Duration::from_secs(5)).await;
            loop {
                if this
                    .update(cx, |this, cx| {
                        if this.automatic != AutomaticUpdates::Disabled {
                            this.check(this.proxy.clone(), cx);
                        }
                    })
                    .is_err()
                {
                    break;
                }
                cx.background_executor()
                    .timer(Duration::from_secs(24 * 60 * 60))
                    .await;
            }
        });
        Self {
            status: Status::Idle,
            last_checked: None,
            error: None,
            release: None,
            installation: None,
            automatic: AutomaticUpdates::from_settings(settings),
            proxy: settings.update_proxy.clone(),
            cancel: Arc::new(UpdateControl::default()),
            _schedule: schedule,
            operation: None,
        }
    }

    pub fn configure(&mut self, settings: &Settings, cx: &mut Context<Self>) {
        let automatic = AutomaticUpdates::from_settings(settings);
        let changed = automatic != self.automatic || self.proxy != settings.update_proxy;
        self.automatic = automatic;
        self.proxy.clone_from(&settings.update_proxy);
        if changed && automatic != AutomaticUpdates::Disabled {
            self.check(self.proxy.clone(), cx);
        }
        cx.notify();
    }

    pub fn busy(&self) -> bool {
        matches!(self.status, Status::Checking) || self.updating()
    }
    pub fn updating(&self) -> bool {
        matches!(
            self.status,
            Status::Preparing | Status::Downloading { .. } | Status::Verifying | Status::Installing
        )
    }
    pub fn can_cancel(&self) -> bool {
        matches!(
            self.status,
            Status::Preparing | Status::Downloading { .. } | Status::Verifying
        ) && self.cancel.can_cancel()
    }
    pub fn prepare_exit(&self) -> bool {
        !self.busy() || self.cancel.cancel()
    }
    pub fn attention(&self) -> bool {
        self.release.is_some() || self.updating()
    }
    pub fn cancel(&mut self, cx: &mut Context<Self>) {
        if self.can_cancel() {
            self.cancel.cancel();
            cx.notify();
        }
    }
    pub fn message(&self) -> Message {
        if let Some(error) = &self.error {
            return error.clone();
        }
        let version = self
            .release
            .as_ref()
            .map_or("", |release| release.version.as_str());
        if self.updating()
            && !matches!(self.status, Status::Installing)
            && self.cancel.is_cancelled()
        {
            return key::UPDATES_CANCELLING.into();
        }
        match self.status {
            Status::Idle => key::UPDATES_IDLE.into(),
            Status::Checking => key::UPDATES_CHECKING.into(),
            Status::Current => key::UPDATES_CURRENT.into(),
            Status::Available => rustterm::msg!(key::UPDATES_AVAILABLE, version = version),
            Status::Preparing => key::UPDATES_PREPARING.into(),
            Status::Downloading {
                received, total, ..
            } => rustterm::msg!(
                key::UPDATES_DOWNLOADING,
                percent = received.saturating_mul(100) / total.max(1)
            ),
            Status::Verifying => key::UPDATES_VERIFYING.into(),
            Status::Installing => key::UPDATES_INSTALLING.into(),
            Status::Installed => rustterm::msg!(key::UPDATES_INSTALLED, version = version),
            Status::Ready => rustterm::msg!(key::UPDATES_READY, version = version),
        }
    }

    pub fn check(&mut self, proxy: String, cx: &mut Context<Self>) {
        if self.busy() || matches!(self.status, Status::Installed | Status::Ready) {
            return;
        }
        self.status = Status::Checking;
        self.error = None;
        self.release = None;
        self.cancel = Arc::new(UpdateControl::default());
        let worker = cx.background_executor().spawn(async move {
            let installation = Installation::current().ok();
            let result = update::check(&proxy, installation.as_ref());
            (installation, proxy, result)
        });
        self.operation = Some(cx.spawn(async move |this, cx| {
            let (installation, proxy, result) = worker.await;
            let _ = this.update(cx, |this, cx| {
                this.installation = installation;
                match result {
                    Ok(release) => {
                        this.last_checked = Some(chrono::Local::now());
                        this.status = if release.is_some() {
                            Status::Available
                        } else {
                            Status::Current
                        };
                        this.release = release;
                        if this.release.is_some()
                            && this.automatic.should_download(
                                this.installation
                                    .as_ref()
                                    .is_some_and(Installation::is_portable),
                                &this.cancel,
                            )
                        {
                            this.install(proxy, cx);
                            return;
                        }
                    }
                    Err(error) => {
                        this.status = Status::Idle;
                        this.error = Some(rustterm::msg!(
                            key::UPDATES_FAILED,
                            error = Message::from_error(error)
                        ));
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub fn install(&mut self, proxy: String, cx: &mut Context<Self>) {
        if self.busy() || matches!(self.status, Status::Installed | Status::Ready) {
            return;
        }
        let (Some(release), Some(installation)) = (self.release.clone(), self.installation.clone())
        else {
            return;
        };
        if let Err(error) = update::validate_proxy(&proxy) {
            self.error = Some(Message::from_error(error));
            cx.notify();
            return;
        }
        self.cancel = Arc::new(UpdateControl::default());
        let cancel = self.cancel.clone();
        let (send, mut receive) = tokio::sync::mpsc::channel(8);
        let mut worker = cx.background_executor().spawn(async move {
            let mut started = None;
            update::download_and_install(&release, &proxy, &installation, &cancel, |progress| {
                let _ = send.try_send(Status::progress(progress, &mut started, Instant::now()));
            })
        });
        self.status = Status::Preparing;
        self.error = None;
        self.operation = Some(cx.spawn(async move |this, cx| {
            loop {
                tokio::select! {
                    result = &mut worker => {
                        let _ = this.update(cx, |this, cx| {
                            this.finish_install(result);
                            cx.notify();
                        });
                        return;
                    }
                    Some(status) = receive.recv() => {
                        let _ = this.update(cx, |this, cx| {
                            this.status = status;
                            cx.notify();
                        });
                    }
                }
            }
        }));
        cx.notify();
    }

    fn finish_install(&mut self, result: anyhow::Result<()>) {
        self.status = match result {
            Ok(())
                if self
                    .installation
                    .as_ref()
                    .is_some_and(Installation::is_portable) =>
            {
                Status::Ready
            }
            Ok(()) => Status::Installed,
            Err(error) => {
                if !self.cancel.is_cancelled() {
                    self.error = Some(rustterm::msg!(
                        key::UPDATES_FAILED,
                        error = Message::from_error(error)
                    ));
                }
                Status::Available
            }
        };
    }
}
impl Drop for Updates {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::AppContext as _;

    #[test]
    fn transfer_rate_measures_bytes_per_second_from_the_start_of_the_archive() {
        let now = Instant::now();
        let mut start = None;
        let sample = |received| Progress::Download {
            received,
            total: 4096,
        };
        assert!(matches!(
            Status::progress(sample(0), &mut start, now),
            Status::Downloading {
                bytes_per_second: 0,
                ..
            }
        ));
        assert!(matches!(
            Status::progress(sample(2048), &mut start, now + Duration::from_secs(2)),
            Status::Downloading {
                bytes_per_second: 1024,
                ..
            }
        ));
    }

    #[gpui::test]
    fn cancelled_download_returns_to_available_without_a_failure(app: &mut gpui::TestAppContext) {
        let updates = app.new(|cx| {
            Updates::new(
                &Settings {
                    check_updates: false,
                    ..Settings::default()
                },
                cx,
            )
        });
        updates.update(app, |updates, cx| {
            updates.status = Status::Preparing;
            updates.cancel(cx);
            updates.finish_install(Err(anyhow::anyhow!("cancelled")));
            assert!(matches!(updates.status, Status::Available));
            assert!(updates.error.is_none());
            updates.cancel = Arc::default();
            updates.finish_install(Err(anyhow::anyhow!("network failure")));
            assert!(matches!(updates.status, Status::Available));
            assert!(updates.error.is_some());
        });
    }

    #[test]
    fn automatic_portable_download_preference_round_trips_without_opting_in_old_profiles() {
        let saved: Settings =
            toml::from_str("check_updates = true\nauto_download_portable_updates = true").unwrap();
        assert!(
            toml::to_string(&saved)
                .unwrap()
                .contains("auto_download_portable_updates = true")
        );
        let old: Settings = toml::from_str("check_updates = true").unwrap();
        assert!(
            !toml::to_string(&old)
                .unwrap()
                .contains("auto_download_portable_updates")
        );
    }

    #[test]
    fn automatic_download_requires_consent_and_a_portable_installation() {
        let control = UpdateControl::default();
        let mut settings = Settings::default();
        assert_eq!(
            AutomaticUpdates::from_settings(&settings).should_download(true, &control),
            cfg!(all(windows, target_arch = "x86_64"))
        );
        for (check, download, portable, expected) in [
            (true, true, true, true),
            (true, true, false, false),
            (true, false, true, false),
            (false, true, true, false),
        ] {
            settings.check_updates = check;
            settings.auto_download_portable_updates = download;
            assert_eq!(
                AutomaticUpdates::from_settings(&settings).should_download(portable, &control),
                expected
            );
        }
        assert!(control.cancel());
        assert!(!AutomaticUpdates::DownloadPortable.should_download(true, &control));
    }
}
