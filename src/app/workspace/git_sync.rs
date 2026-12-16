use super::{Modal, Workspace};
use crate::app::forms::{SettingsForm, SettingsSection, SyncAction};
use crate::app::workspace::NoticeSource;
use gpui::{Context, Entity, Task, Window};
use rustterm::{
    config::{
        AppConfig, Secret,
        sync::{rebase_local_edits, same_portable_config},
    },
    config_sync::{PasswordError, Preferences, Preparation, Session, Side},
    i18n::{Message, messages as key},
};
use std::time::Duration;

#[derive(Default)]
pub(super) struct GitSync {
    pub(super) session: Option<Session>,
    last_attempt: Option<Box<AppConfig>>,
    generation: u64,
    pub(super) busy: bool,
    pending: bool,
    debounce: Option<Task<()>>,
    feedback: Option<Message>,
    conflicts: Vec<String>,
}

impl GitSync {
    fn queue_local_change(&mut self) {
        if !self.pending {
            // Replace an idle poll with the first local edit's earlier deadline.
            self.debounce = None;
            self.pending = true;
        }
    }

    fn next_delay(&self) -> Duration {
        if self.pending {
            Duration::from_secs(2)
        } else {
            Duration::from_secs(300)
        }
    }
}

impl Workspace {
    pub(super) fn bind_sync_settings(
        &mut self,
        form: &Entity<SettingsForm>,
        cx: &mut Context<Self>,
    ) {
        let binding = Preferences::load(&self.paths);
        form.update(cx, |form, cx| {
            match binding {
                Ok(prefs) => form.sync.set_binding(prefs, cx),
                Err(err) => form.sync.feedback = Some(Message::from_error(err)),
            }
            form.sync.unlocked = self.git_sync.session.is_some();
            form.sync.busy = self.git_sync.busy;
            form.sync.conflicts.clone_from(&self.git_sync.conflicts);
            if self.git_sync.feedback.is_some() {
                form.sync.feedback.clone_from(&self.git_sync.feedback);
            }
        });
    }

    fn update_sync_form(&self, cx: &mut Context<Self>) {
        if let Some(Modal::Settings(form)) = &self.main_ui.dialog.modal {
            form.update(cx, |form, cx| {
                form.sync.busy = self.git_sync.busy;
                form.sync.unlocked = self.git_sync.session.is_some();
                form.sync.feedback.clone_from(&self.git_sync.feedback);
                form.sync.conflicts.clone_from(&self.git_sync.conflicts);
                cx.notify();
            });
        }
        cx.notify();
    }

    fn clear_sync_conflicts(&mut self) {
        self.git_sync.conflicts.clear();
        self.notices.resolve(NoticeSource::Sync);
    }

    pub(super) fn lock_git_sync(&mut self) {
        self.git_sync.session = None;
        self.git_sync.last_attempt = None;
        self.git_sync.pending = false;
        self.git_sync.debounce = None;
        self.clear_sync_conflicts();
        self.git_sync.feedback = None;
        self.git_sync.generation = self.git_sync.generation.wrapping_add(1);
    }

    pub(super) fn unlock_git_sync(&mut self, password: Secret, cx: &mut Context<Self>) {
        let paths = self.paths.clone();
        let generation = self.git_sync.generation;
        let task = cx
            .background_executor()
            .spawn(async move { Session::unlock(&paths, password.expose()) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.git_sync.generation != generation || this.lock_screen.locked {
                    return;
                }
                match result {
                    Ok(Some(session)) => {
                        this.git_sync.session = Some(session);
                        this.git_sync.pending = true;
                    }
                    Ok(None) => {}
                    Err(err) => this.git_sync.feedback = Some(Message::from_error(err)),
                }
                this.update_sync_form(cx);
            });
        })
        .detach();
    }

    pub(super) fn note_git_config_saved(&mut self) {
        if self.git_sync.session.is_some()
            && self.git_sync.conflicts.is_empty()
            && self
                .git_sync
                .last_attempt
                .as_deref()
                .is_none_or(|saved| !same_portable_config(saved, &self.config))
        {
            self.git_sync.queue_local_change();
        }
    }

    fn can_start_git_sync(&self) -> bool {
        !self.git_sync.busy
            && !self.saving
            && !self.save_failed
            && !self.modal_saving
            && !self.lock_screen.locked
            && !self.closing
            && !self.confirming_close
            && self.pending_credential_writes.is_empty()
    }

    pub(super) fn schedule_git_sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.git_sync.debounce.is_some()
            || self.git_sync.session.is_none()
            || !self.git_sync.conflicts.is_empty()
            || self.main_ui.dialog.modal.is_some()
            || !self.can_start_git_sync()
        {
            return;
        }
        // Coalesce local saves. While idle, also pick up another device's edits
        // and saved host fingerprints, which live outside AppConfig.
        let timer = cx.background_executor().timer(self.git_sync.next_delay());
        self.git_sync.debounce = Some(cx.spawn_in(window, async move |this, cx| {
            timer.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.git_sync.debounce = None;
                if this.git_sync.session.is_none() || !this.git_sync.conflicts.is_empty() {
                    return;
                }
                this.git_sync.pending = true;
                if this.main_ui.dialog.modal.is_none() && this.can_start_git_sync() {
                    this.prepare_git_sync(None, false, window, cx);
                }
            });
        }));
    }

    pub(super) fn git_sync_action(
        &mut self,
        form: Entity<SettingsForm>,
        action: SyncAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_start_git_sync() {
            if !self.git_sync.busy {
                self.git_sync.feedback = Some(key::SYNC_WAIT_FOR_SAVE.into());
                self.update_sync_form(cx);
            }
            return;
        }
        if !form.read(cx).allows_sync(action, cx) {
            return;
        }
        match action {
            SyncAction::Recovery => self.reveal_sync_recovery(&form, window, cx),
            SyncAction::Disconnect => {
                if let Err(err) = Preferences::disconnect(&self.paths) {
                    self.git_sync.feedback = Some(Message::from_error(err));
                } else {
                    self.lock_git_sync();
                    self.git_sync.feedback = Some(key::SYNC_DISCONNECTED.into());
                    form.update(cx, |form, cx| form.sync.set_binding(None, cx));
                }
                self.update_sync_form(cx);
            }
            SyncAction::Run(None) if form.read(cx).sync.needs_password() => {
                self.connect_git_sync(&form, window, cx);
            }
            SyncAction::Run(side) => self.prepare_git_sync(side, true, window, cx),
        }
    }

    fn connect_git_sync(
        &mut self,
        form: &Entity<SettingsForm>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_change_lock_settings(cx) {
            return;
        }
        let modal_generation = self.modal_generation;
        self.main_ui.dialog.error = None;
        let (prefs, password, origin) = form.update(cx, |form, cx| form.sync.request(cx));
        self.git_sync.busy = true;
        self.git_sync.feedback = None;
        self.git_sync.generation = self.git_sync.generation.wrapping_add(1);
        let generation = self.git_sync.generation;
        let paths = self.paths.clone();
        let task = cx.background_executor().spawn(async move {
            Session::connect(&paths, prefs, password.expose(), origin.expose())
        });
        self.update_sync_form(cx);
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.git_sync.busy = false;
                if this.git_sync.generation != generation || this.lock_screen.locked {
                    this.update_sync_form(cx);
                    return;
                }
                match result {
                    Ok(session) => {
                        if let Some(Modal::Settings(form)) = &this.main_ui.dialog.modal {
                            form.update(cx, |form, cx| {
                                form.sync
                                    .set_binding(Some(session.preferences().clone()), cx);
                            });
                        }
                        this.git_sync.session = Some(session);
                        this.git_sync.pending = true;
                        this.clear_sync_conflicts();
                        if this.can_start_git_sync() {
                            this.prepare_git_sync(None, true, window, cx);
                        }
                    }
                    Err(err) => match err.downcast::<PasswordError>() {
                        Ok(reason) => {
                            // The form needs its editable inputs back before moving focus.
                            this.update_sync_form(cx);
                            this.sync_password_error(modal_generation, reason, window, cx);
                            return;
                        }
                        Err(err) => this.git_sync.feedback = Some(Message::from_error(err)),
                    },
                }
                this.update_sync_form(cx);
            });
        })
        .detach();
    }

    fn sync_password_error(
        &mut self,
        modal_generation: usize,
        reason: PasswordError,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match reason {
            PasswordError::Device => self.reject_lock_change(
                modal_generation,
                super::locking::LockChangeError::IncorrectPassword,
                key::SYNC_PASSPHRASE,
                window,
                cx,
            ),
            PasswordError::Backup => {
                if modal_generation == self.modal_generation
                    && let Some(Modal::Settings(form)) = &self.main_ui.dialog.modal
                {
                    form.update(cx, |form, cx| {
                        form.reveal_field(
                            key::SYNC_REMOTE_SECRET,
                            key::SYNC_ERROR_BACKUP_PASSWORD.into(),
                            window,
                            cx,
                        )
                    });
                }
            }
        }
    }

    fn reveal_sync_recovery(
        &mut self,
        form: &Entity<SettingsForm>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.git_sync.session.clone() else {
            return;
        };
        let Some(hash) = self.config.app_lock.password_hash.clone() else {
            return;
        };
        if !self.can_change_lock_settings(cx) {
            return;
        }
        let password = form.update(cx, |form, cx| form.sync.take_recovery_password(cx));
        let Some(password) = password else { return };
        let modal_generation = self.modal_generation;
        self.main_ui.dialog.error = None;
        self.git_sync.busy = true;
        self.git_sync.feedback = None;
        let generation = self.git_sync.generation;
        let task = cx
            .background_executor()
            .spawn(async move { rustterm::app_lock::verify(password.expose(), &hash) });
        self.update_sync_form(cx);
        cx.spawn_in(window, async move |this, cx| {
            let verified = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.git_sync.busy = false;
                this.update_sync_form(cx);
                if generation == this.git_sync.generation && !this.lock_screen.locked {
                    match verified {
                        Ok(true) => {
                            if modal_generation == this.modal_generation
                                && let Some(Modal::Settings(form)) = &this.main_ui.dialog.modal
                            {
                                form.update(cx, |form, _| {
                                    form.sync.recovery_verified(Secret::new(
                                        session.recovery_key().to_string(),
                                    ));
                                });
                            }
                        }
                        Ok(false) => this.sync_password_error(
                            modal_generation,
                            PasswordError::Device,
                            window,
                            cx,
                        ),
                        Err(err) => {
                            if modal_generation == this.modal_generation {
                                this.main_ui.dialog.error = Some(Message::from_error(err));
                            }
                        }
                    }
                }
            });
        })
        .detach();
    }
    fn prepare_git_sync(
        &mut self,
        side: Option<Side>,
        manual: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.git_sync.session.clone() else {
            return;
        };
        self.git_sync.debounce = None;
        self.git_sync.busy = true;
        self.git_sync.pending = false;
        self.git_sync.feedback = None;
        let generation = self.git_sync.generation;
        let paths = self.paths.clone();
        let original = self.config.clone();
        self.git_sync.last_attempt = Some(Box::new(original.clone()));
        let read = cx.background_executor().spawn(async move {
            let result = session.prepare(&paths, &original, side);
            (original, result)
        });
        self.update_sync_form(cx);
        cx.spawn_in(window, async move |this, cx| {
            let (original, result) = read.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.git_sync.busy = false;
                if generation != this.git_sync.generation || this.lock_screen.locked {
                    this.update_sync_form(cx);
                    return;
                }
                let modal_ready = match &this.main_ui.dialog.modal {
                    None => true,
                    Some(Modal::Settings(form)) if manual => {
                        form.read(cx).git_sync_selected() && !form.read(cx).is_dirty(cx)
                    }
                    _ => false,
                };
                if !modal_ready
                    || !this.can_start_git_sync()
                    || !same_portable_config(&original, &this.config)
                {
                    this.git_sync.pending = true;
                    this.git_sync.feedback = Some(key::SYNC_RETRY.into());
                } else {
                    match result {
                        Ok(Preparation::Ready(plan)) => this.apply_git_sync(*plan, window, cx),
                        Ok(Preparation::Conflict(conflicts)) => {
                            this.git_sync.conflicts = conflicts;
                            this.git_sync.feedback = Some(key::SYNC_REVIEW_CONFLICTS.into());
                            if this.main_ui.dialog.modal.is_none() {
                                this.notices
                                    .report(NoticeSource::Sync, key::SYNC_REVIEW_CONFLICTS.into());
                            }
                        }
                        Err(err) => this.git_sync.feedback = Some(Message::from_error(err)),
                    }
                }
                this.update_sync_form(cx);
            });
        })
        .detach();
    }

    fn apply_git_sync(
        &mut self,
        plan: rustterm::config_sync::Plan,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.git_sync.session.clone() else {
            return;
        };
        self.git_sync.busy = true;
        self.saving = true;
        self.modal_saving = true;
        let paths = self.paths.clone();
        let original = self.config.clone();
        let task = cx.background_executor().spawn(async move {
            let result = session.apply(&paths, plan, &original);
            let (applied, warning) = match result {
                Ok(config) => (Some(config), None),
                Err(error) => {
                    // A directory fsync or baseline write can fail after the
                    // new config was installed. Keep memory aligned with disk.
                    (paths.load_config().ok(), Some(Message::from_error(error)))
                }
            };
            (original, applied, warning)
        });
        cx.spawn_in(window, async move |this, cx| {
            let (original, applied, warning) = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.git_sync.busy = false;
                this.saving = false;
                this.modal_saving = false;
                if let Some(applied) = applied {
                    let changed = !same_portable_config(&original, &applied);
                    if !this.lock_screen.locked && warning.is_none() {
                        this.git_sync.last_attempt = Some(Box::new(applied.clone()));
                    }
                    let edited = !same_portable_config(&original, &this.config);
                    let needs_rebase = edited || this.save_again;
                    if needs_rebase || warning.is_some() {
                        this.persisted_credentials.extend(
                            applied
                                .profiles
                                .iter()
                                .flat_map(rustterm::config::Profile::credential_references),
                        );
                    }
                    let merged = if needs_rebase {
                        rebase_local_edits(&original, &this.config, applied)
                    } else {
                        Ok(applied)
                    };
                    match merged {
                        Ok(config) => {
                            this.adopt_committed_config(
                                config,
                                !needs_rebase && warning.is_none(),
                                cx,
                            );
                            this.cleanup_credentials(cx);
                            this.git_sync.feedback = Some(key::SYNC_SUCCESS.into());
                            this.clear_sync_conflicts();
                            this.git_sync.pending = edited && !this.lock_screen.locked;
                            if changed
                                && !this.lock_screen.locked
                                && let Some(Modal::Settings(form)) = &this.main_ui.dialog.modal
                            {
                                form.update(cx, |form, cx| {
                                    *form = SettingsForm::new(
                                        &this.config.settings,
                                        &this.config.app_lock,
                                        this.updates.clone(),
                                        cx,
                                    );
                                    form.sync.set_binding(
                                        this.git_sync
                                            .session
                                            .as_ref()
                                            .map(|s| s.preferences().clone()),
                                        cx,
                                    );
                                    form.select_section(SettingsSection::Sync, window, cx);
                                });
                            }
                            this.save_again |= edited;
                        }
                        Err(err) => this.git_sync.feedback = Some(Message::from_error(err)),
                    }
                }
                if let Some(warning) = warning {
                    this.git_sync.feedback = Some(warning);
                    this.git_sync.pending = false;
                }
                if std::mem::take(&mut this.save_again) {
                    this.save(cx);
                }
                this.update_sync_form(cx);
            });
        })
        .detach();
    }
}

pub(super) enum LockBindingChange {
    Disconnect,
    Rewrap(Session, Secret),
}

impl LockBindingChange {
    pub(super) fn prepare(
        session: Option<Session>,
        paths: &rustterm::config::AppPaths,
        change: &crate::app::forms::LockChange,
    ) -> anyhow::Result<Option<Self>> {
        if !change.enabled {
            return Ok(Preferences::load(paths)?.map(|_| Self::Disconnect));
        }
        if change.password.expose().is_empty() {
            return Ok(None);
        }
        // Authenticate the old binding while its local lock hash is still
        // current. Only write the replacement after the app lock commits.
        let session = match session {
            Some(active) => Some(active),
            None => Session::unlock(paths, change.current.expose())?,
        };
        Ok(session
            .map(|active| Self::Rewrap(active, Secret::new(change.password.expose().to_owned()))))
    }

    pub(super) fn apply(
        self,
        paths: &rustterm::config::AppPaths,
    ) -> anyhow::Result<Option<Session>> {
        match self {
            Self::Disconnect => Preferences::disconnect(paths).map(|()| None),
            Self::Rewrap(active, password) => {
                active.rewrap(paths, password.expose())?;
                Session::unlock(paths, password.expose())
            }
        }
    }
}

impl Workspace {
    pub(super) fn apply_git_lock_change(
        &mut self,
        change: Option<anyhow::Result<Option<Session>>>,
        cx: &mut Context<Self>,
    ) -> Option<Message> {
        let change = change?;
        self.lock_git_sync();
        let error = match change {
            Ok(session) => {
                if !self.lock_screen.locked {
                    self.git_sync.session = session;
                    self.git_sync.pending = self.git_sync.session.is_some();
                }
                None
            }
            Err(err) => Some(rustterm::msg!(
                key::SYNC_LOCK_CHANGE_FAILED,
                error = Message::from_error(err)
            )),
        };
        self.git_sync.feedback.clone_from(&error);
        self.update_sync_form(cx);
        error
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn ending_sync_only_clears_its_own_conflict_banner(app: &mut gpui::TestAppContext) {
        let (_directory, workspace, cx) =
            super::super::test_support::workspace(app, AppConfig::default());
        workspace.update_in(cx, |ws, _, _| {
            ws.git_sync.conflicts.push("Desktop".into());
            ws.notices
                .report(NoticeSource::Sync, key::SYNC_REVIEW_CONFLICTS.into());
            ws.lock_git_sync();
            assert!(ws.notices.latest().is_none());
            ws.notices
                .report(NoticeSource::Workspace, key::UPDATES_BUSY_EXIT.into());
            ws.lock_git_sync();
            assert_eq!(
                ws.notices.latest().cloned(),
                Some(key::UPDATES_BUSY_EXIT.into())
            );
        });
    }

    #[test]
    fn local_saves_preempt_idle_poll_without_postponing_a_pending_sync() {
        let mut sync = GitSync {
            debounce: Some(Task::ready(())),
            ..Default::default()
        };
        let idle = sync.next_delay();
        sync.queue_local_change();
        assert!(sync.debounce.is_none());
        let local = sync.next_delay();
        assert!(local < idle);
        sync.debounce = Some(Task::ready(()));
        sync.queue_local_change();
        assert!(sync.debounce.is_some());
        assert_eq!(sync.next_delay(), local);
    }
}
