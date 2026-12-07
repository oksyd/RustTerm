use super::*;
use rustterm::config_sync::{Preferences, Side};

#[derive(Clone, Copy)]
pub enum SyncAction {
    Run(Option<Side>),
    Disconnect,
    Recovery,
}

pub(crate) struct SyncForm {
    repository: Entity<TextInput>,
    password: Entity<TextInput>,
    remote_secret: Entity<TextInput>,
    saved: Option<Preferences>,
    pub(crate) unlocked: bool,
    pub(crate) busy: bool,
    pub(crate) feedback: Option<Message>,
    pub(crate) conflicts: Vec<String>,
    include_credentials: bool,
    include_keys: bool,
    restore: bool,
    pub(crate) recovery: Option<Secret>,
    copied: bool,
    reveal: bool,
}

impl SyncForm {
    pub(super) fn new(cx: &mut Context<SettingsForm>) -> Self {
        Self {
            repository: cx.new(|cx| TextInput::new(i18n_key::SYNC_REPOSITORY, false, cx)),
            password: cx.new(|cx| TextInput::new(i18n_key::SYNC_PASSPHRASE, true, cx)),
            remote_secret: cx.new(|cx| TextInput::new(i18n_key::SYNC_REMOTE_SECRET, true, cx)),
            saved: None,
            unlocked: false,
            busy: false,
            feedback: None,
            conflicts: Vec::new(),
            include_credentials: false,
            include_keys: false,
            restore: false,
            recovery: None,
            copied: false,
            reveal: false,
        }
    }

    pub(crate) fn set_binding(&mut self, prefs: Option<Preferences>, cx: &mut App) {
        self.include_credentials = prefs.as_ref().is_some_and(|p| p.include_credentials);
        self.include_keys = prefs.as_ref().is_some_and(|p| p.include_keys);
        self.repository.update(cx, |field, cx| {
            field.set_value(
                prefs
                    .as_ref()
                    .map(|p| p.repository.clone())
                    .unwrap_or_default(),
                cx,
            );
            field.set_read_only(prefs.is_some(), cx);
        });
        self.saved = prefs;
        self.restore = false;
    }

    pub(super) fn all_inputs(&self) -> [Entity<TextInput>; 3] {
        [
            self.repository.clone(),
            self.password.clone(),
            self.remote_secret.clone(),
        ]
    }

    pub(crate) fn needs_password(&self) -> bool {
        !self.unlocked
            || self.saved.as_ref().is_none_or(|p| {
                self.include_keys != p.include_keys
                    || self.include_credentials != p.include_credentials
            })
    }

    pub(crate) fn request(&mut self, cx: &mut App) -> (Preferences, Secret, Secret) {
        let preferences = Preferences {
            repository: self.repository.read(cx).value().trim().to_owned(),
            include_credentials: self.include_credentials,
            include_keys: self.include_keys,
        };
        let password = Secret::new(self.password.read(cx).value().to_owned());
        let remote = Secret::new(self.remote_secret.read(cx).value().to_owned());
        self.password.update(cx, |input, cx| input.clear(cx));
        self.remote_secret.update(cx, |input, cx| input.clear(cx));
        self.restore = false;
        (preferences, password, remote)
    }

    pub(crate) fn take_recovery_password(&mut self, cx: &mut App) -> Option<Secret> {
        if !self.reveal || self.password.read(cx).value().is_empty() {
            return None;
        }
        let secret = Secret::new(self.password.read(cx).value().to_owned());
        self.password.update(cx, |input, cx| input.clear(cx));
        self.reveal = false;
        Some(secret)
    }

    pub(crate) fn submit_action(&self) -> SyncAction {
        if self.reveal && !self.needs_password() {
            SyncAction::Recovery
        } else {
            SyncAction::Run(None)
        }
    }

    pub(crate) fn clear_secrets(&mut self, cx: &mut App) {
        self.password.update(cx, |input, cx| input.clear(cx));
        self.remote_secret.update(cx, |input, cx| input.clear(cx));
        self.recovery = None;
        self.copied = false;
        self.reveal = false;
    }
}

impl SettingsForm {
    pub(crate) fn git_sync_selected(&self) -> bool {
        self.section == SettingsSection::Sync
    }

    pub(super) fn sync_inputs(&self) -> Vec<Entity<TextInput>> {
        if !self.lock.configured || self.sync.busy {
            return Vec::new();
        }
        let mut inputs = vec![self.sync.repository.clone()];
        if self.sync.needs_password() || self.sync.reveal {
            inputs.push(self.sync.password.clone());
            if self.sync.restore {
                inputs.push(self.sync.remote_secret.clone());
            }
        }
        inputs
    }

    pub(crate) fn sync_ready(&self, cx: &App) -> bool {
        self.lock.configured
            && !self.sync.busy
            && !self.is_dirty(cx)
            && !self.sync.repository.read(cx).value().trim().is_empty()
            && (!self.sync.needs_password() || !self.sync.password.read(cx).value().is_empty())
            && (!self.sync.restore || !self.sync.remote_secret.read(cx).value().is_empty())
    }

    pub(super) fn sync_page(&self, cx: &Context<Self>) -> Div {
        let mut page = column();
        if !self.lock.configured {
            return page.child(hint(i18n_key::SYNC_NEEDS_LOCK)).child(
                div().child(
                    ui::text_button(
                        "sync-configure-lock",
                        i18n_key::SYNC_CONFIGURE_LOCK,
                        ui::ButtonStyle::Primary,
                    )
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.select_section(SettingsSection::Security, window, cx)
                    })),
                ),
            );
        }
        let sync = &self.sync;
        page = page
            .child(section_heading(i18n_key::SYNC_REPOSITORY))
            .child(div().child(sync.repository.clone()))
            .child(hint(i18n_key::SYNC_REPOSITORY_HELP))
            .child(
                toggle(
                    "sync-credentials",
                    i18n_key::SYNC_SAVED_SECRETS,
                    Some(i18n_key::SYNC_SAVED_SECRETS_HELP),
                    sync.include_credentials,
                )
                .when(!sync.busy, |row| {
                    row.on_click(cx.listener(|this, _, _, cx| {
                        this.sync.include_credentials = !this.sync.include_credentials;
                        cx.notify();
                    }))
                }),
            )
            .child(
                toggle(
                    "sync-keys",
                    i18n_key::SYNC_MANAGED_KEYS,
                    Some(i18n_key::SYNC_MANAGED_KEYS_HELP),
                    sync.include_keys,
                )
                .when(!sync.busy, |row| {
                    row.on_click(cx.listener(|this, _, _, cx| {
                        this.sync.include_keys = !this.sync.include_keys;
                        cx.notify();
                    }))
                }),
            );
        if sync.needs_password() {
            page = page
                .child(section_heading(i18n_key::SYNC_PASSPHRASE))
                .child(div().child(sync.password.clone()))
                .child(
                    div().child(
                        ui::choice_button(
                            "sync-restore",
                            i18n_key::SYNC_RECOVERY_OPTIONAL,
                            sync.restore,
                            !sync.busy,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.sync.restore = !this.sync.restore;
                            if !this.sync.restore {
                                this.sync
                                    .remote_secret
                                    .update(cx, |input, cx| input.clear(cx));
                            }
                            cx.notify();
                        })),
                    ),
                );
            if sync.restore {
                page = page.child(div().child(sync.remote_secret.clone()));
            }
        }
        let ready = self.sync_ready(cx);
        if sync.busy {
            page = page.child(hint(i18n_key::SYNC_BUSY));
        } else if self.is_dirty(cx) {
            page = page.child(hint(i18n_key::SYNC_SAVE_DRAFT));
        } else if let Some(feedback) = &sync.feedback {
            page = page.child(div().text_size(px(12.)).child(feedback.render()));
        }
        let mut actions = div().mt_2().flex().flex_wrap().gap_2();
        if sync.conflicts.is_empty() {
            let label = if sync.saved.is_some() {
                i18n_key::SYNC_NOW
            } else {
                i18n_key::SYNC_CONNECT
            };
            actions = actions.child(
                ui::text_button_enabled("run-sync", label, ui::ButtonStyle::Primary, ready)
                    .on_click(cx.listener(|_, _, _, cx| {
                        cx.emit(SettingsAction::Sync(SyncAction::Run(None)))
                    })),
            );
        } else {
            page = page
                .child(section_heading(i18n_key::SYNC_CONFLICTS))
                .children(
                    sync.conflicts
                        .iter()
                        .map(|path| div().text_size(px(12.)).child(path.clone())),
                );
            for (label, side) in [
                (i18n_key::SYNC_LOCAL, Side::Local),
                (i18n_key::SYNC_REMOTE, Side::Remote),
            ] {
                actions = actions.child(
                    ui::text_button_enabled(label, label, ui::ButtonStyle::Neutral, ready)
                        .on_click(cx.listener(move |_, _, _, cx| {
                            cx.emit(SettingsAction::Sync(SyncAction::Run(Some(side))))
                        })),
                );
            }
        }
        if sync.saved.is_some() {
            actions =
                actions.child(
                    ui::text_button_enabled(
                        "disconnect-sync",
                        i18n_key::SYNC_DISCONNECT,
                        ui::ButtonStyle::Neutral,
                        !sync.busy,
                    )
                    .on_click(cx.listener(|_, _, _, cx| {
                        cx.emit(SettingsAction::Sync(SyncAction::Disconnect))
                    })),
                );
        }
        page = page.child(actions);
        if sync.recovery.is_some() {
            page = page
                .child(section_heading(i18n_key::SYNC_RECOVERY))
                .child(hint(i18n_key::SYNC_RECOVERY_HELP))
                .child(
                    div().child(
                        ui::text_button(
                            "copy-sync-recovery",
                            if sync.copied {
                                i18n_key::SYNC_RECOVERY_COPIED
                            } else {
                                i18n_key::SYNC_COPY_RECOVERY
                            },
                            ui::ButtonStyle::Neutral,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(key) = &this.sync.recovery {
                                cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                    key.expose().to_owned(),
                                ));
                                this.sync.copied = true;
                                cx.notify();
                            }
                        })),
                    ),
                );
        }
        if sync.saved.is_some() {
            if sync.recovery.is_none() && !sync.needs_password() {
                page = page.child(section_heading(i18n_key::SYNC_RECOVERY));
                if sync.reveal {
                    page = page
                        .child(hint(i18n_key::SYNC_RECOVERY_AUTH))
                        .child(div().child(sync.password.clone()))
                        .child(
                            div().child(
                                ui::text_button_enabled(
                                    "unlock-sync-recovery",
                                    i18n_key::SYNC_UNLOCK_RECOVERY,
                                    ui::ButtonStyle::Neutral,
                                    !sync.busy && !sync.password.read(cx).value().is_empty(),
                                )
                                .on_click(cx.listener(
                                    |_, _, _, cx| {
                                        cx.emit(SettingsAction::Sync(SyncAction::Recovery))
                                    },
                                )),
                            ),
                        );
                } else {
                    page = page.child(
                        div().child(
                            ui::text_button_enabled(
                                "get-sync-recovery",
                                i18n_key::SYNC_UNLOCK_RECOVERY,
                                ui::ButtonStyle::Neutral,
                                !sync.busy,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.sync.reveal = true;
                                cx.notify();
                            })),
                        ),
                    );
                }
            }
            page = page.child(hint(i18n_key::SYNC_PASSWORD_HISTORY));
        }
        page
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn restoring_on_a_new_device_keeps_local_and_remote_passwords_separate(
        app: &mut gpui::TestAppContext,
    ) {
        let (form, cx) = app.add_window_view(|_, cx| {
            let settings = Settings::default();
            let lock = AppLockConfig {
                password_hash: Some("configured".into()),
                ..Default::default()
            };
            let updates = cx.new(|cx| Updates::new(&settings, cx));
            SettingsForm::new(&settings, &lock, updates, cx)
        });
        cx.update(|window, cx| {
            form.update(cx, |form, cx| {
                form.select_section(SettingsSection::Sync, window, cx);
                form.sync.repository.update(cx, |i, cx| {
                    i.set_value("https://example.invalid/personal.git", cx)
                });
                assert!(!form.sync_ready(cx));
                form.sync
                    .password
                    .update(cx, |i, cx| i.set_value("device password", cx));
                assert!(form.sync_ready(cx));
                form.sync.restore = true;
                assert!(!form.sync_ready(cx));
                form.sync
                    .remote_secret
                    .update(cx, |i, cx| i.set_value("backup password", cx));
                assert!(form.sync_ready(cx));
                let (prefs, device, backup) = form.sync.request(cx);
                assert_eq!(prefs.repository, "https://example.invalid/personal.git");
                assert!(!prefs.include_credentials && !prefs.include_keys);
                assert_eq!(device.expose(), "device password");
                assert_eq!(backup.expose(), "backup password");
                assert!(form.sync.password.read(cx).value().is_empty());
                assert!(form.sync.remote_secret.read(cx).value().is_empty());
                assert!(!form.is_dirty(cx));
                form.sync.set_binding(Some(prefs), cx);
                form.sync.unlocked = true;
                assert!(form.sync_ready(cx));
                form.sync.include_keys = true;
                assert!(!form.sync_ready(cx));
                form.sync.recovery = Some(Secret::new("test recovery secret".into()));
                form.clear_lock_secrets(cx);
                assert!(form.sync.recovery.is_none());
            });
        });
    }
}
