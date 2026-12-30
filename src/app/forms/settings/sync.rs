use super::*;
use rustterm::config_sync::{Preferences, Side, validate_remote};

mod page;

#[derive(Clone, Copy)]
pub enum SyncAction {
    Run(Option<Side>),
    Disconnect,
    Recovery,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SyncPage {
    LockRequired,
    SaveFirst,
    Working,
    Connect,
    Connected,
    Conflicts,
}

#[derive(Default)]
enum Recovery {
    #[default]
    Closed,
    Verify,
    Ready(Secret),
    Copied,
}

pub(crate) struct SyncForm {
    repository: Entity<TextInput>,
    pub(super) password: Entity<TextInput>,
    remote_secret: Entity<TextInput>,
    saved: Option<Preferences>,
    pub(crate) unlocked: bool,
    pub(crate) busy: bool,
    configuring_lock: bool,
    pub(crate) feedback: Option<Message>,
    pub(crate) conflicts: Vec<String>,
    include_credentials: bool,
    include_keys: bool,
    restore: bool,
    recovery: Recovery,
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
            configuring_lock: false,
            feedback: None,
            conflicts: Vec::new(),
            include_credentials: false,
            include_keys: false,
            restore: false,
            recovery: Recovery::Closed,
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
        self.clear_secrets(cx);
    }

    pub(super) fn all_inputs(&self) -> [Entity<TextInput>; 3] {
        [
            self.repository.clone(),
            self.password.clone(),
            self.remote_secret.clone(),
        ]
    }

    fn scope_changed(&self) -> bool {
        self.saved.as_ref().is_some_and(|prefs| {
            self.include_keys != prefs.include_keys
                || self.include_credentials != prefs.include_credentials
        })
    }

    pub(crate) fn needs_password(&self) -> bool {
        !self.unlocked || self.saved.is_none() || self.scope_changed()
    }

    pub(super) fn reveal_restore_input(&mut self) -> &Entity<TextInput> {
        self.restore = true;
        &self.remote_secret
    }

    fn repository_error(&self, cx: &App) -> Option<anyhow::Error> {
        let address = self.repository.read(cx).value().trim();
        if address.is_empty() {
            return None;
        }
        validate_remote(address).err()
    }

    pub(crate) fn request(&mut self, cx: &mut App) -> (Preferences, Secret, Secret) {
        let preferences = Preferences {
            repository: self.repository.read(cx).value().trim().to_owned(),
            include_credentials: self.include_credentials,
            include_keys: self.include_keys,
        };
        let password = Secret::new(self.password.read(cx).value().to_owned());
        let remote = Secret::new(if self.restore {
            self.remote_secret.read(cx).value().to_owned()
        } else {
            String::new()
        });
        self.clear_password_inputs(cx);
        (preferences, password, remote)
    }

    pub(crate) fn take_recovery_password(&mut self, cx: &mut App) -> Option<Secret> {
        if !matches!(self.recovery, Recovery::Verify) || self.password.read(cx).value().is_empty() {
            return None;
        }
        let secret = Secret::new(self.password.read(cx).value().to_owned());
        self.password.update(cx, |input, cx| input.clear(cx));
        Some(secret)
    }

    pub(crate) fn recovery_verified(&mut self, key: Secret) {
        if matches!(self.recovery, Recovery::Verify) {
            self.recovery = Recovery::Ready(key);
        }
    }

    pub(crate) fn submit_action(&self) -> SyncAction {
        if matches!(self.recovery, Recovery::Verify) {
            SyncAction::Recovery
        } else {
            SyncAction::Run(None)
        }
    }

    fn clear_password_inputs(&mut self, cx: &mut App) {
        self.password.update(cx, |input, cx| input.clear(cx));
        self.remote_secret.update(cx, |input, cx| input.clear(cx));
    }

    pub(crate) fn clear_secrets(&mut self, cx: &mut App) {
        self.clear_password_inputs(cx);
        self.recovery = Recovery::Closed;
    }
}

impl SettingsForm {
    pub(crate) fn git_sync_selected(&self) -> bool {
        self.section == SettingsSection::Sync
    }

    pub(crate) fn has_sync_edits(&self, cx: &App) -> bool {
        if self.sync.busy {
            return false;
        }
        if self.sync.saved.is_some() {
            return self.sync.scope_changed();
        }
        self.sync.include_keys
            || self.sync.include_credentials
            || !self.sync.repository.read(cx).value().trim().is_empty()
    }

    pub(crate) fn continue_sync_after_save(&self, cx: &App) -> bool {
        self.git_sync_selected()
            || self.has_sync_edits(cx)
            || (self.sync.configuring_lock && self.lock.enabled)
    }

    pub(crate) fn resume_sync(
        &mut self,
        settings: &Settings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.values.clone_from(settings);
        self.initial.clone_from(settings);
        self.custom_palette = None;
        self.sync.configuring_lock = false;
        if !self.lock.configured {
            self.sync.set_binding(None, cx);
        }
        self.select_section(SettingsSection::Sync, window, cx);
    }

    fn sync_state(&self, cx: &App) -> SyncPage {
        if self.sync.busy {
            SyncPage::Working
        } else if self.is_dirty(cx) {
            SyncPage::SaveFirst
        } else if !self.lock.configured {
            SyncPage::LockRequired
        } else if self.sync.needs_password() {
            SyncPage::Connect
        } else if !self.sync.conflicts.is_empty() {
            SyncPage::Conflicts
        } else {
            SyncPage::Connected
        }
    }

    pub(super) fn sync_inputs(&self, cx: &App) -> Vec<Entity<TextInput>> {
        let mut inputs = Vec::new();
        match self.sync_state(cx) {
            SyncPage::Connect => {
                if self.sync.saved.is_none() {
                    inputs.push(self.sync.repository.clone());
                }
                inputs.push(self.sync.password.clone());
                if self.sync.restore {
                    inputs.push(self.sync.remote_secret.clone());
                }
            }
            SyncPage::Connected if matches!(self.sync.recovery, Recovery::Verify) => {
                inputs.push(self.sync.password.clone());
            }
            _ => {}
        }
        inputs
    }

    fn sync_input_required(&self, cx: &App) -> Option<Message> {
        if let Some(input) = crate::app::forms::rejected_input(self.sync_inputs(cx), cx) {
            return input.read(cx).rejection().map(Message::new);
        }
        if self.sync.repository.read(cx).value().trim().is_empty() {
            Some(i18n_key::SYNC_ENTER_REPOSITORY.into())
        } else if self.sync.repository_error(cx).is_some() {
            Some(i18n_key::SYNC_ERROR_REPOSITORY_FORMAT.into())
        } else if self.sync.password.read(cx).value().is_empty() {
            Some(i18n_key::SYNC_ENTER_PASSWORD.into())
        } else if self.sync.restore && self.sync.remote_secret.read(cx).value().is_empty() {
            Some(i18n_key::SYNC_ENTER_REMOTE_SECRET.into())
        } else {
            None
        }
    }

    pub(crate) fn allows_sync(&self, action: SyncAction, cx: &App) -> bool {
        self.sync_blocker(action, cx).is_none()
    }

    fn sync_blocker(&self, action: SyncAction, cx: &App) -> Option<Message> {
        if !self.git_sync_selected() {
            return Some(i18n_key::SYNC_BUSY.into());
        }
        if self.has_pending_input(cx) {
            return Some(i18n_key::COMMON_FINISH_THE_CURRENT_INPUT_OR_DIALOG_FIRST.into());
        }
        match (action, self.sync_state(cx)) {
            (SyncAction::Run(None), SyncPage::Connect) => self.sync_input_required(cx),
            (SyncAction::Run(None), SyncPage::Connected)
                if matches!(self.sync.recovery, Recovery::Closed) =>
            {
                None
            }
            (SyncAction::Run(Some(_)), SyncPage::Conflicts) => None,
            (SyncAction::Recovery, SyncPage::Connected)
                if matches!(self.sync.recovery, Recovery::Verify) =>
            {
                let password = self.sync.password.read(cx);
                password.rejection().map(Message::new).or_else(|| {
                    password
                        .value()
                        .is_empty()
                        .then(|| i18n_key::SYNC_RECOVERY_AUTH.into())
                })
            }
            (
                SyncAction::Disconnect,
                SyncPage::Connected | SyncPage::Connect | SyncPage::Conflicts,
            ) if self.sync.saved.is_some() => None,
            _ => Some(i18n_key::SYNC_BUSY.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sync_page(
        app: &mut gpui::TestAppContext,
        linked: bool,
    ) -> (Entity<SettingsForm>, &mut gpui::VisualTestContext) {
        app.add_window_view(|window, cx| {
            let settings = Settings {
                check_updates: false,
                ..Settings::default()
            };
            let lock = AppLockConfig {
                password_hash: Some("configured".into()),
                ..Default::default()
            };
            let updates = cx.new(|cx| Updates::new(&settings, cx));
            let mut form = SettingsForm::new(&settings, &lock, updates, window, cx);
            form.select_section(SettingsSection::Sync, window, cx);
            if linked {
                form.sync.set_binding(
                    Some(Preferences {
                        repository: "https://example.invalid/personal.git".into(),
                        ..Default::default()
                    }),
                    cx,
                );
                form.sync.unlocked = true;
            }
            form
        })
    }

    #[gpui::test]
    fn tab_reveals_sync_restore_and_recovery_before_activation(app: &mut gpui::TestAppContext) {
        for (linked, id) in [(false, "sync-restore"), (true, "sync-recovery-toggle")] {
            let (form, cx) = sync_page(app, linked);
            cx.update(|window, _| window.activate_window());
            cx.simulate_resize(gpui::size(px(850.), px(220.)));
            cx.run_until_parked();
            let scroll = form.read_with(cx, |form, _| form.scroll_handle());
            let visible = |cx: &mut gpui::VisualTestContext| {
                ui::fully_visible(cx.debug_bounds(id).unwrap(), scroll.bounds())
            };
            assert!(!visible(cx), "{id} should start offscreen");
            cx.update(|window, cx| {
                if linked {
                    window.focus_prev(cx); // Disconnect
                }
                window.focus_prev(cx);
            });
            cx.run_until_parked();
            assert!(visible(cx), "{id} received focus offscreen");
            cx.simulate_keystrokes("space");
            cx.simulate_event(gpui::KeyUpEvent {
                keystroke: gpui::Keystroke::parse("space").unwrap(),
            });
            cx.run_until_parked();
            cx.update(|window, cx| {
                let sync = &form.read(cx).sync;
                let input = if linked {
                    &sync.password
                } else {
                    &sync.remote_secret
                };
                assert!(input.read(cx).focus_handle().is_focused(window), "{id}");
            });
        }
    }

    #[gpui::test]
    fn tab_reveals_sync_and_disconnect_on_a_short_page(app: &mut gpui::TestAppContext) {
        let (form, cx) = sync_page(app, true);
        cx.simulate_resize(gpui::size(px(850.), px(260.)));
        let (send, actions) = std::sync::mpsc::channel();
        let _subscription = cx.update(|window, cx| {
            window.activate_window();
            cx.subscribe(&form, move |_, event, _| {
                if let SettingsAction::Sync(action) = event {
                    send.send(*action).unwrap();
                }
            })
        });
        cx.run_until_parked();
        let scroll = form.read_with(cx, |form, _| form.scroll_handle());
        let activate = |cx: &mut gpui::VisualTestContext, id| {
            cx.run_until_parked();
            assert!(
                ui::fully_visible(cx.debug_bounds(id).unwrap(), scroll.bounds()),
                "{id}"
            );
            cx.simulate_keystrokes("space");
            cx.simulate_event(gpui::KeyUpEvent {
                keystroke: gpui::Keystroke::parse("space").unwrap(),
            });
            actions.try_recv().unwrap()
        };
        cx.update(|window, cx| window.focus_prev(cx));
        assert!(matches!(
            activate(cx, "disconnect-sync"),
            SyncAction::Disconnect
        ));
        cx.update(|window, cx| {
            window.focus_next(cx);
            window.focus_next(cx);
        });
        assert!(matches!(activate(cx, "run-sync"), SyncAction::Run(None)));
    }

    #[gpui::test]
    fn starting_sync_without_a_repository_explains_the_missing_input(
        app: &mut gpui::TestAppContext,
    ) {
        let (form, cx) = sync_page(app, false);
        cx.simulate_resize(gpui::size(px(920.), px(1100.)));
        cx.run_until_parked();
        let button = cx.debug_bounds("run-sync").unwrap();
        cx.simulate_mouse_move(button.center(), None, Default::default());
        cx.run_until_parked();
        cx.background_executor
            .advance_clock(std::time::Duration::from_secs(1));
        cx.run_until_parked();
        assert!(cx.debug_bounds("ui-tooltip").is_some());
        cx.simulate_click(button.center(), Default::default());
        assert!(!form.read_with(cx, |form, cx| form.allows_sync(SyncAction::Run(None), cx)));
    }

    #[gpui::test]
    fn invalid_repositories_do_not_consume_the_password_or_start_sync(
        app: &mut gpui::TestAppContext,
    ) {
        let (form, cx) = sync_page(app, false);
        form.update_in(cx, |form, _, cx| {
            form.sync
                .repository
                .update(cx, |field, cx| field.set_value("not a remote", cx));
            form.sync
                .password
                .update(cx, |field, cx| field.set_value("example", cx));
            assert!(!form.allows_sync(SyncAction::Run(None), cx));
            assert_eq!(form.sync.password.read(cx).value(), "example");
            form.sync.repository.update(cx, |field, cx| {
                field.set_value("git@example.invalid:personal.git", cx)
            });
            assert!(form.allows_sync(SyncAction::Run(None), cx));
        });
    }

    #[gpui::test]
    fn sync_waits_for_a_replacement_repository_before_accepting_actions(
        app: &mut gpui::TestAppContext,
    ) {
        let (form, cx) = sync_page(app, false);
        cx.simulate_resize(gpui::size(px(920.), px(1100.)));
        form.update_in(cx, |form, window, cx| {
            window.activate_window();
            form.sync.repository.update(cx, |field, cx| {
                field.set_value("https://example.invalid/old.git", cx);
                field.focus_handle().focus(window, cx);
            });
            form.sync
                .password
                .update(cx, |field, cx| field.set_value("example", cx));
            assert!(form.allows_sync(SyncAction::Run(None), cx));
        });
        cx.run_until_parked();
        let copy = cx.update(|_, cx| crate::app::clipboard::SelectionBuffer::Clipboard.request(cx));
        cx.simulate_keystrokes("ctrl-a ctrl-v");
        form.read_with(cx, |form, cx| {
            assert!(form.sync.repository.read(cx).is_pasting());
            assert!(!form.allows_sync(SyncAction::Run(None), cx));
        });
        let button = cx.debug_bounds("run-sync").unwrap();
        cx.simulate_click(button.center(), Default::default());
        let new = "https://example.invalid/new.git";
        cx.update(|_, cx| copy.publish(new.into(), cx));
        cx.run_until_parked();
        form.read_with(cx, |form, cx| {
            assert_eq!(form.sync.repository.read(cx).value(), new);
            assert!(form.allows_sync(SyncAction::Run(None), cx));
        });
    }

    #[gpui::test]
    fn rejected_password_does_not_allow_sync_using_a_previous_entry(
        app: &mut gpui::TestAppContext,
    ) {
        let (form, cx) = sync_page(app, false);
        cx.simulate_resize(gpui::size(px(920.), px(1100.)));
        form.update_in(cx, |form, window, cx| {
            window.activate_window();
            form.sync.repository.update(cx, |field, cx| {
                field.set_value("git@example.invalid:personal.git", cx)
            });
        });
        cx.run_until_parked();
        let password = cx.debug_bounds("sync-password-input").unwrap();
        cx.simulate_click(password.center(), Default::default());
        cx.simulate_input("previous");
        assert!(form.read_with(cx, |form, cx| form.allows_sync(SyncAction::Run(None), cx)));
        crate::app::text_input::paste_oversized_text(cx);
        assert!(cx.debug_bounds("input-validation-error").is_some());
        form.read_with(cx, |form, cx| {
            assert!(!form.allows_sync(SyncAction::Run(None), cx));
        });
    }

    #[gpui::test]
    fn conflict_resolution_and_recovery_do_not_share_the_normal_sync_action(
        app: &mut gpui::TestAppContext,
    ) {
        let (form, cx) = sync_page(app, true);
        form.update_in(cx, |form, _, cx| {
            form.sync.conflicts.push("Terminal".into());
            cx.notify();
        });
        cx.update(|_, cx| {
            assert!(!form.read(cx).allows_sync(SyncAction::Run(None), cx));
            assert!(
                form.read(cx)
                    .allows_sync(SyncAction::Run(Some(Side::Local)), cx)
            );
            assert!(
                form.read(cx)
                    .allows_sync(SyncAction::Run(Some(Side::Remote)), cx)
            );
        });
        assert!(cx.debug_bounds("sync-conflict-options").is_some());
        form.update_in(cx, |form, _, cx| {
            form.sync.conflicts.clear();
            cx.notify();
        });
        let expand = cx.debug_bounds("sync-recovery-toggle").unwrap();
        cx.simulate_click(expand.center(), Default::default());
        form.update_in(cx, |form, window, cx| {
            assert!(matches!(form.sync.submit_action(), SyncAction::Recovery));
            assert!(!form.allows_sync(SyncAction::Run(None), cx));
            form.sync
                .password
                .update(cx, |field, cx| field.set_value("example", cx));
            form.select_section(SettingsSection::Terminal, window, cx);
            form.select_section(SettingsSection::Sync, window, cx);
            assert!(form.sync.password.read(cx).value().is_empty());
            assert!(form.inputs(cx).is_empty());
            assert!(form.allows_sync(SyncAction::Run(None), cx));
        });
    }

    #[gpui::test]
    fn a_rejected_backup_opens_the_recovery_input_and_focuses_it(app: &mut gpui::TestAppContext) {
        let (form, cx) = sync_page(app, false);
        form.update_in(cx, |form, window, cx| {
            assert_eq!(form.inputs(cx).len(), 2);
            assert!(form.reveal_field(
                i18n_key::SYNC_REMOTE_SECRET,
                i18n_key::SYNC_ERROR_BACKUP_PASSWORD.into(),
                window,
                cx,
            ));
            assert_eq!(form.inputs(cx).last(), Some(&form.sync.remote_secret));
            assert!(
                form.sync
                    .remote_secret
                    .read(cx)
                    .focus_handle()
                    .is_focused(window)
            );
            assert!(!form.allows_sync(SyncAction::Run(None), cx));
        });
    }

    #[gpui::test]
    fn a_recovery_key_can_only_be_copied_once_per_verification(app: &mut gpui::TestAppContext) {
        let (form, cx) = sync_page(app, true);
        let toggle = cx.debug_bounds("sync-recovery-toggle").unwrap();
        cx.simulate_click(toggle.center(), Default::default());
        form.update_in(cx, |form, _, cx| {
            assert!(!form.allows_sync(SyncAction::Recovery, cx));
            form.sync
                .recovery_verified(Secret::new("test recovery key".into()));
            cx.notify();
        });
        let copy = cx.debug_bounds("copy-sync-recovery").unwrap();
        let earlier =
            cx.update(|_, cx| crate::app::clipboard::SelectionBuffer::Clipboard.request(cx));
        cx.simulate_click(copy.center(), Default::default());
        cx.update(|_, cx| {
            earlier.publish("previous terminal selection".into(), cx);
            let form = form.read(cx);
            assert!(matches!(form.sync.recovery, Recovery::Copied));
            assert_eq!(
                cx.read_from_clipboard()
                    .and_then(|item| item.text())
                    .as_deref(),
                Some("test recovery key")
            );
        });
        for _ in 0..2 {
            cx.simulate_click(toggle.center(), Default::default());
        }
        cx.update(|_, cx| {
            assert!(matches!(form.read(cx).sync.recovery, Recovery::Verify));
        });
    }

    #[gpui::test]
    fn a_connected_repository_has_no_editable_inputs_until_authentication_is_needed(
        app: &mut gpui::TestAppContext,
    ) {
        let (form, cx) = sync_page(app, true);
        cx.update(|_, cx| {
            assert!(form.read(cx).inputs(cx).is_empty());
            assert!(form.read(cx).allows_sync(SyncAction::Run(None), cx));
        });
        let toggle = cx.debug_bounds("sync-credentials").unwrap();
        cx.simulate_click(toggle.center(), Default::default());
        cx.update(|_, cx| {
            let form = form.read(cx);
            assert_eq!(form.inputs(cx), std::slice::from_ref(&form.sync.password));
            assert!(!form.allows_sync(SyncAction::Run(None), cx));
            assert!(!form.is_dirty(cx));
            assert!(form.has_sync_edits(cx));
            assert!(form.sync.include_credentials && !form.sync.include_keys);
        });
        let keys = cx.debug_bounds("sync-keys").unwrap();
        cx.simulate_click(keys.center(), Default::default());
        cx.update(|_, cx| {
            let sync = &form.read(cx).sync;
            assert!(sync.include_credentials && sync.include_keys);
        });
        let cancel = cx.debug_bounds("reset-sync-options").unwrap();
        cx.simulate_click(cancel.center(), Default::default());
        cx.update(|_, cx| {
            let form = form.read(cx);
            assert!(!form.has_sync_edits(cx));
            assert!(form.allows_sync(SyncAction::Run(None), cx));
            assert!(!form.sync.include_credentials && !form.sync.include_keys);
        });
    }

    #[gpui::test]
    fn returning_to_sync_keeps_the_restore_choice_but_clears_both_passwords(
        app: &mut gpui::TestAppContext,
    ) {
        let (form, cx) = sync_page(app, false);
        cx.update(|window, _| window.activate_window());
        cx.simulate_resize(gpui::size(px(920.), px(1100.)));
        cx.run_until_parked();
        let click = |cx: &mut gpui::VisualTestContext, id: &'static str| {
            let target = cx.debug_bounds(id).expect(id);
            cx.simulate_click(target.center(), Default::default());
            cx.run_until_parked();
        };
        click(cx, "sync-address-input");
        cx.simulate_input("https://example.invalid/personal.git");
        click(cx, "sync-password-input");
        cx.simulate_input("device password");
        click(cx, "sync-restore");
        cx.simulate_input("original password");
        let run = SyncAction::Run(None);
        assert!(form.read_with(cx, |form, cx| form.allows_sync(run, cx)));

        click(cx, SettingsSection::Terminal.label());
        click(cx, SettingsSection::Sync.label());
        form.read_with(cx, |form, cx| {
            assert!(form.sync.password.read(cx).value().is_empty());
            assert!(form.sync.remote_secret.read(cx).value().is_empty());
        });
        click(cx, "sync-password-input");
        cx.simulate_input("device password");
        assert!(!form.read_with(cx, |form, cx| form.allows_sync(run, cx)));
        // Tab past the restore toggle to the original password field.
        for _ in 0..2 {
            cx.update(|window, cx| window.focus_next(cx));
            cx.run_until_parked();
        }
        cx.simulate_input("recovery key");
        form.update_in(cx, |form, _, cx| {
            assert!(form.allows_sync(run, cx));
            let (prefs, _, backup) = form.sync.request(cx);
            assert_eq!(backup.expose(), "recovery key");
            form.sync.set_binding(Some(prefs), cx);
            assert_eq!(form.inputs(cx), std::slice::from_ref(&form.sync.password));
        });
    }

    #[gpui::test]
    fn restoring_on_a_new_device_keeps_local_and_remote_passwords_separate(
        app: &mut gpui::TestAppContext,
    ) {
        let (form, cx) = app.add_window_view(|window, cx| {
            let settings = Settings::default();
            let lock = AppLockConfig {
                password_hash: Some("configured".into()),
                ..Default::default()
            };
            let updates = cx.new(|cx| Updates::new(&settings, cx));
            SettingsForm::new(&settings, &lock, updates, window, cx)
        });
        cx.update(|window, cx| {
            form.update(cx, |form, cx| {
                form.select_section(SettingsSection::Sync, window, cx);
                form.sync.repository.update(cx, |i, cx| {
                    i.set_value("https://example.invalid/personal.git", cx)
                });
                assert!(!form.allows_sync(SyncAction::Run(None), cx));
                form.sync
                    .password
                    .update(cx, |i, cx| i.set_value("device password", cx));
                assert!(form.allows_sync(SyncAction::Run(None), cx));
                form.sync.restore = true;
                assert!(!form.allows_sync(SyncAction::Run(None), cx));
                form.sync
                    .remote_secret
                    .update(cx, |i, cx| i.set_value("backup password", cx));
                assert!(form.allows_sync(SyncAction::Run(None), cx));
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
                assert!(form.allows_sync(SyncAction::Run(None), cx));
                form.sync.include_keys = true;
                assert!(!form.allows_sync(SyncAction::Run(None), cx));
                form.sync.recovery = Recovery::Ready(Secret::new("test recovery secret".into()));
                form.clear_lock_secrets(cx);
                assert!(matches!(form.sync.recovery, Recovery::Closed));
            });
        });
    }
}
