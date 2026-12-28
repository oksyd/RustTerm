//! Editable drafts remain alive until their configuration is durably saved.
use super::locking;
#[cfg(test)]
use super::persistence::profile_reference;
use super::sidebar::LibraryItem;
use super::{CredentialState, LeaveAction, Modal, NoticeSource, Workspace};
use crate::app::forms::{
    ProfileForm, ProfileSource, SettingsAction, SettingsForm, SettingsSection,
};
use crate::app::text_input::{InputEvent, TextInput};
use gpui::Focusable;
use gpui::prelude::*;
use gpui::{App, Context, Entity, PromptLevel, WeakFocusHandle, Window};
use rustterm::config::{AppConfig, Connection, Group, Profile, Uuid};
use rustterm::i18n::messages as i18n_key;
use rustterm::i18n::{Message, set_language, tr};
use rustterm::session::Session;
use std::time::Duration;

mod credential_commit;

struct FormCommit {
    original: AppConfig,
    saved: credential_commit::SaveOutcome,
}

enum DraftOutcome {
    Discarded,
    Saved,
}

fn name_input(placeholder: &'static str, value: &str, cx: &mut App) -> Entity<TextInput> {
    cx.new(|cx| {
        let mut input = TextInput::new(placeholder, false, cx);
        input.set_value(value, cx);
        input.select_all(cx);
        input
    })
}

impl Modal {
    fn library_item(&self, cx: &App) -> Option<LibraryItem> {
        match self {
            Self::Group { id, .. } => Some(LibraryItem::Group(Some(*id))),
            Self::Profile { form, .. } => {
                let draft = form.read(cx);
                (!draft.editing_vpn()).then(|| LibraryItem::Profile(draft.id()))
            }
            _ => None,
        }
    }
}

impl super::window_ui::DialogState {
    pub(super) fn inputs(&self, cx: &App) -> Vec<Entity<TextInput>> {
        match &self.modal {
            Some(Modal::Auth {
                auto_connect: true, ..
            }) => Vec::new(),
            Some(Modal::Profile { form, .. }) => form.read(cx).inputs(cx),
            Some(Modal::Settings(form)) => form.read(cx).inputs(cx),
            Some(Modal::Group { input, .. } | Modal::SessionAlias { input, .. }) => {
                vec![input.clone()]
            }
            Some(Modal::Auth {
                profile,
                secret,
                secondary_secret,
                tunnel,
                ..
            }) => {
                let editable = |profile: &Profile, input: &Entity<TextInput>| {
                    super::auth_fields::credential(&profile.connection).is_some()
                        && self.credential_state(input) == CredentialState::Manual
                };
                let mut inputs = Vec::new();
                if editable(profile, secret) {
                    inputs.push(secret.clone());
                }
                inputs.extend(secondary_secret.iter().cloned());
                if let Some(tunnel) = tunnel
                    && editable(&tunnel.profile, &tunnel.secret)
                {
                    inputs.push(tunnel.secret.clone());
                }
                inputs
            }
            _ => Vec::new(),
        }
    }
    pub(super) fn initial_input(&self, cx: &App) -> Option<Entity<TextInput>> {
        let inputs = self.inputs(cx);
        if matches!(
            &self.modal,
            Some(Modal::Auth {
                auto_connect: false,
                ..
            })
        ) {
            self.missing_auth_input(cx)
                .cloned()
                .or_else(|| inputs.into_iter().next())
        } else {
            inputs.into_iter().next()
        }
    }

    pub(super) fn has_pending_input(&self, cx: &App) -> bool {
        crate::app::forms::has_pending_input(&self.inputs(cx), cx)
    }

    pub(super) fn focus_rejected_edit(&self, window: &mut Window, cx: &mut App) -> bool {
        let rejected = match &self.modal {
            Some(Modal::Profile { form, .. }) => {
                form.update(cx, |form, cx| form.reveal_rejected_edit(cx))
            }
            Some(Modal::Settings(form)) => {
                form.update(cx, |form, cx| form.reveal_rejected_edit(window, cx))
            }
            _ => crate::app::forms::rejected_input(self.inputs(cx), cx),
        };
        let Some(input) = rejected else {
            return false;
        };
        input.read(cx).focus_handle().focus(window, cx);
        true
    }
}
impl Workspace {
    pub(super) fn open_settings(
        &mut self,
        section: SettingsSection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.lock_screen.locked
            || self.closing
            || self.modal_saving
            || self.active_authentication(window, cx).is_some()
            || self.host_state(window).prompts.is_busy()
            || self.input_composing(window, cx)
        {
            return;
        }
        if let Some(Modal::Settings(form)) = &self.primary.ui.dialog.modal {
            if matches!(
                section,
                SettingsSection::Security | SettingsSection::Sync | SettingsSection::Updates
            ) {
                form.update(cx, |form, cx| form.select_section(section, window, cx));
            } else {
                form.focus_handle(cx).focus(window, cx);
            }
            return;
        }
        if self.primary.ui.dialog.modal.is_some() || self.ui_for(window).palette.editing_command() {
            return;
        }
        self.remember_popup_focus(window, cx);
        self.primary.ui.menu.close();
        self.ui_for_mut(window).palette.hide();
        let form = cx.new(|cx| {
            SettingsForm::new(
                &self.config.settings,
                &self.config.app_lock,
                self.updates.clone(),
                window,
                cx,
            )
        });
        self.bind_sync_settings(&form, cx);
        form.update(cx, |form, cx| form.select_section(section, window, cx));
        let owner = cx.weak_entity();
        self.modal_action_subscription = Some(window.subscribe(
            &form,
            cx,
            move |form, action: &SettingsAction, window, cx| {
                let _ = owner.update(cx, |this, cx| {
                    if let SettingsAction::Sync(action) = action {
                        this.git_sync_action(form, *action, cx);
                        return;
                    }
                    if !matches!(
                        this.updates.read(cx).status,
                        crate::app::updates::Status::Installed | crate::app::updates::Status::Ready
                    ) {
                        return;
                    }
                    if this.modal_dirty(cx) {
                        this.primary.ui.dialog.error =
                            Some(i18n_key::UPDATES_SAVE_BEFORE_RESTART.into());
                        cx.notify();
                        return;
                    }
                    this.confirm_exit(true, window, cx);
                });
            },
        ));
        self.primary.ui.dialog.modal = Some(Modal::Settings(form));
        cx.notify();
    }

    pub(super) fn adopt_committed_config(
        &mut self,
        candidate: AppConfig,
        durable: bool,
        cx: &mut Context<Self>,
    ) {
        let retained: std::collections::HashSet<_> = candidate.credential_references().collect();
        self.credential_cleanup.extend(
            self.config
                .credential_references()
                .filter(|id| !retained.contains(id)),
        );
        self.reconcile_palette_targets(&candidate);
        self.reconcile_library_targets(&candidate);
        self.config = candidate;
        self.pane_profiles.refresh(&self.config.profiles);
        self.regroup_tabs();
        self.refresh_pve_links(cx);
        self.invalidate_connection_results();
        self.persist_workspace(cx);
        if durable {
            self.persisted_credentials = retained;
        } else {
            // The rename happened. Keep that state and protect both sets of
            // references until a later save confirms directory durability.
            self.persisted_credentials
                .extend(self.config.credential_references());
        }
        self.updates.update(cx, |updates, cx| {
            updates.configure(&self.config.settings, cx)
        });
        set_language(self.config.settings.language);
        crate::app::ui::set_theme(self.config.settings.app_theme, cx);
        crate::app::ui::set_file_icon_theme(self.config.settings.sftp_icon_theme, cx);
        Session::set_global_history_budget(self.config.settings.global_history_bytes);
        for (id, pane) in self.panes.iter() {
            let saved = self.pane_profiles.current(id).and_then(|original| {
                self.config
                    .profiles
                    .iter()
                    .find(|profile| profile.id == original.id)
            });
            match (
                pane,
                saved.map(|profile| (&profile.name, &profile.connection)),
            ) {
                (crate::app::pane::Pane::Terminal(view), Some((_, Connection::Ssh(config)))) => {
                    view.update(cx, |view, cx| {
                        view.set_configured_production(config.production_protection, cx)
                    });
                }
                (crate::app::pane::Pane::Rdp(view), Some((title, Connection::Rdp(config)))) => {
                    view.update(cx, |view, cx| view.apply_live_profile(title, config, cx));
                }
                _ => {}
            }
            pane.apply_settings(&self.config.settings, cx);
        }
        for files in self.panes.file_views() {
            files.update(cx, |files, cx| files.apply_settings(cx));
        }
        self.session_filter.update(cx, |_, cx| cx.notify());
    }

    pub(super) fn modal_dirty(&self, cx: &App) -> bool {
        match &self.primary.ui.dialog.modal {
            Some(Modal::Profile { form, .. }) => {
                let form = form.read(cx);
                form.vpn_edit_dirty(cx) || form.is_dirty(cx)
            }
            Some(Modal::Settings(form)) => {
                form.read(cx).is_dirty(cx) || form.read(cx).has_sync_edits(cx)
            }
            Some(Modal::Group {
                input,
                original_name,
                ..
            }) => input.read(cx).value() != original_name.as_deref().unwrap_or_default(),
            _ => false,
        }
    }
    pub(super) fn dismiss_modal(&mut self, cx: &mut Context<Self>) {
        self.cancel_profile_test(cx);
        // Theme selection is a visual preview. A successful save updates the
        // config first; every other dismissal restores the committed choice.
        crate::app::ui::set_theme(self.config.settings.app_theme, cx);
        self.primary.ui.dialog.reset();
        self.modal_observer = None;
        self.modal_action_subscription = None;
        self.settings_position = Default::default();
        self.modal_generation += 1;
    }

    pub(super) fn dismiss_window_modal(&mut self, window: &Window, cx: &mut Context<Self>) {
        if window.window_handle() == self.primary.state.handle {
            self.dismiss_modal(cx);
        } else {
            self.ui_for_mut(window).dialog.reset();
        }
    }

    pub(super) fn modal_in(&self, window: &Window) -> Option<&Modal> {
        self.ui_for(window).dialog.modal.as_ref()
    }

    pub(super) fn modal_key(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.modal_in(window).is_none()
            || !crate::app::ui::popup::accepts_modifiers(&event.keystroke)
            || self.ui_for(window).dialog.has_pending_input(cx)
        {
            return false;
        }
        match event.keystroke.key.as_str() {
            "tab" => self.cycle_modal_focus(event.keystroke.modifiers.shift, window, cx),
            "escape" => {
                if !event.is_held {
                    self.request_leave_modal(LeaveAction::CloseModal, window, cx);
                }
            }
            _ => return false,
        }
        window.prevent_default();
        cx.stop_propagation();
        cx.notify();
        true
    }

    pub(super) fn bind_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal_in(window).is_none() {
            return;
        }
        let dialog = &self.ui_for(window).dialog;
        let inputs = dialog.inputs(cx);
        let newly_opened = dialog.inputs_bound.is_none();
        if newly_opened && inputs.is_empty() && !self.host_state(window).prompts.is_busy() {
            self.restore_focus(window, cx);
        }
        if window.window_handle() == self.primary.state.handle && self.modal_observer.is_none() {
            self.modal_observer = match &self.ui_for(window).dialog.modal {
                Some(Modal::Profile { form, .. }) => {
                    let mut stamp = form.read(cx).probe_stamp(cx);
                    Some(cx.observe(form, move |this, form, cx| {
                        let current = form.read(cx).probe_stamp(cx);
                        if current != stamp {
                            if form.read(cx).test_affected_by_edit(None) {
                                this.cancel_profile_test(cx);
                            }
                            stamp = current;
                        }
                        cx.notify();
                    }))
                }
                Some(Modal::Settings(form)) => Some(cx.observe(form, |_, _, cx| cx.notify())),
                _ => None,
            };
        }
        let ids: Vec<_> = inputs.iter().map(Entity::entity_id).collect();
        let dialog = &mut self.ui_for_mut(window).dialog;
        if dialog.inputs_bound.as_ref() == Some(&ids) {
            return;
        }
        dialog.inputs_bound = Some(ids);
        dialog.subscriptions.clear();
        if matches!(&dialog.modal, Some(Modal::Profile { form, .. }) if form.read(cx).deleting_vpn())
        {
            dialog.cancel.focus(window, cx);
        }
        let scroll = match &dialog.modal {
            Some(Modal::Settings(form)) => form.read(cx).scroll_handle(),
            Some(Modal::Profile { form, .. }) => form
                .read(cx)
                .scroll_handle()
                .unwrap_or_else(|| dialog.scroll.clone()),
            _ => dialog.scroll.clone(),
        };
        for input in &inputs {
            input.update(cx, |input, _| input.set_scroll_container(scroll.clone()));
            // A workspace may have rendered into another window since this
            // dialog opened. Deliver its events to the window that owns the input.
            let owner = cx.weak_entity();
            let subscription = window.subscribe(input, cx, move |input, event, window, cx| {
                let _ = owner.update(cx, |ws, cx| ws.modal_input(&input, event, window, cx));
            });
            dialog.subscriptions.push(subscription);
        }
        if newly_opened && !inputs.is_empty() {
            self.restore_focus(window, cx);
        }
    }

    fn modal_input(
        &mut self,
        input: &Entity<TextInput>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !matches!(event, InputEvent::Submit) {
            if let InputEvent::Rejected(reason) = event {
                input.update(cx, |field, cx| field.show_rejection(reason, cx));
            }
            if matches!(self.modal_in(window), Some(Modal::SessionAlias { .. })) {
                let invalid =
                    !super::session_names::SessionNames::valid_alias(input.read(cx).value());
                self.ui_for_mut(window).dialog.error =
                    invalid.then(|| i18n_key::WORKSPACE_ALIAS_INVALID.into());
            }
            if matches!(&self.ui_for(window).dialog.modal, Some(Modal::Profile { form, .. }) if form.read(cx).test_affected_by_edit(Some(input)))
            {
                self.cancel_profile_test(cx);
            }
            // Manual edits revoke autofill, including typing and
            // then clearing a credential while the vault is loading.
            if let Some(Modal::Auth { credentials, .. }) = &mut self.ui_for_mut(window).dialog.modal
            {
                credentials.remove(&input.entity_id());
            }
            cx.notify();
            return;
        }
        if self.primary.state.is_locked()
            || self.ui_for(window).dialog.has_pending_input(cx)
            || self.closing
            || self.modal_saving
        {
            return;
        }
        if let Some(Modal::Settings(form)) = &self.ui_for(window).dialog.modal
            && form.read(cx).git_sync_selected()
        {
            let action = form.read(cx).sync.submit_action();
            self.git_sync_action(form.clone(), action, cx);
        } else if matches!(self.ui_for(window).dialog.modal, Some(Modal::Auth { .. })) {
            if !self.modal_submit_enabled(window, cx) {
                return;
            }
            if let Some(missing) = self.ui_for(window).dialog.missing_auth_input(cx)
                && missing != input
            {
                missing.read(cx).focus_handle().focus(window, cx);
            } else {
                self.authenticate(window, cx);
            }
        } else {
            self.save_modal(window, cx);
        }
    }

    pub(super) fn modal_submit_enabled(&self, window: &Window, cx: &App) -> bool {
        if self.modal_saving {
            return false;
        }
        match &self.ui_for(window).dialog.modal {
            Some(Modal::Settings(form)) => {
                self.config_writer.failed() || form.read(cx).is_dirty(cx)
            }
            Some(Modal::Auth { auto_connect, .. }) => {
                !auto_connect && !self.ui_for(window).dialog.auth_credentials_loading()
            }
            Some(Modal::SessionAlias { input, .. }) => {
                super::session_names::SessionNames::valid_alias(input.read(cx).value())
            }
            Some(Modal::Profile { .. } | Modal::Group { .. }) => true,
            _ => false,
        }
    }
    pub(super) fn cycle_modal_focus(&self, backwards: bool, window: &mut Window, cx: &mut App) {
        if backwards {
            window.focus_prev(cx);
        } else {
            window.focus_next(cx);
        }
        if !self
            .ui_for(window)
            .dialog
            .focus
            .contains_focused(window, cx)
        {
            if backwards {
                if self.modal_submit_enabled(window, cx) {
                    self.ui_for(window).dialog.save.focus(window, cx);
                } else {
                    self.ui_for(window).dialog.cancel.focus(window, cx);
                }
            } else {
                self.ui_for(window).dialog.focus.focus(window, cx);
                window.focus_next(cx);
            }
        }
    }
    pub(super) fn edit_profile(
        &mut self,
        source: ProfileSource,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.primary.state.is_locked() {
            return;
        }
        if let ProfileSource::Edit(profile) = &source
            && let Connection::Rdp(config) = &profile.connection
            && let Err(error) = rustterm::rdp::check_support(config)
        {
            self.notices.report(
                NoticeSource::Workspace,
                rustterm::i18n::Message::from_error(error),
            );
            cx.notify();
            return;
        }
        self.remember_popup_focus(window, cx);
        let default_group = self.selected_library_group();
        let form = cx.new(|cx| {
            let mut form = ProfileForm::new(
                source,
                self.config.groups.clone(),
                self.config.profiles.clone(),
                default_group,
                self.host_state(window).prompts.clone(),
                cx,
            );
            form.set_vpn_library(&self.config);
            form.set_key_storage(&self.path, self.config.app_lock.password_hash.clone());
            form
        });
        let owner = cx.weak_entity();
        self.modal_action_subscription = Some(window.subscribe(
            &form,
            cx,
            move |_, scope: &crate::app::forms::ProbeScope, window, cx| {
                let _ = owner.update(cx, |ws, cx| ws.test_profile(*scope, window, cx));
            },
        ));
        form.update(cx, |form, cx| form.focus(window, cx));
        self.primary.ui.dialog.modal = Some(Modal::Profile { form, retry: None });
        cx.notify();
    }
    // The existing input owns the selection and its page owns the scroll offset.
    // Keep both intact when dismissing a prompt or returning from a failed save.
    fn resume_editor(&self, previous: Option<WeakFocusHandle>, window: &mut Window, cx: &mut App) {
        let dialog = &self.ui_for(window).dialog;
        if self.primary.state.is_locked() {
            self.focus_lock_password(window, cx);
        } else if let Some(focus) = previous.and_then(|handle| handle.upgrade())
            && (dialog.focus.contains(&focus, window)
                || dialog
                    .inputs(cx)
                    .iter()
                    .any(|input| input.read(cx).focus_handle() == focus))
        {
            focus.focus(window, cx);
        } else {
            self.restore_focus(window, cx);
        }
    }

    pub(super) fn request_leave_modal(
        &mut self,
        action: LeaveAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.primary.state.is_locked()
            || (self.modal_saving && window.window_handle() == self.primary.state.handle)
            || self.ui_for(window).dialog.has_pending_input(cx)
            || self.host_state(window).prompts.is_busy()
        {
            return;
        }
        let gateway = match self.modal_in(window) {
            Some(Modal::Profile { form, .. }) if form.read(cx).editing_vpn() => Some(form.clone()),
            _ => None,
        };
        if let Some(form) = &gateway
            && form.read(cx).deleting_vpn()
        {
            form.update(cx, |form, cx| form.cancel_vpn_deletion(window, cx));
            self.primary.ui.dialog.error = None;
            if matches!(action, LeaveAction::CloseModal) {
                cx.notify();
                return;
            }
        }
        let dirty = gateway.as_ref().map_or_else(
            || self.modal_dirty(cx),
            |form| form.read(cx).vpn_edit_dirty(cx),
        );
        if window.window_handle() != self.primary.state.handle || !dirty {
            if matches!(action, LeaveAction::CloseModal)
                && matches!(self.ui_for(window).dialog.modal, Some(Modal::Auth { .. }))
            {
                self.cancel_reconnect_for_modal(window, cx);
            }
            self.finish_leaving_modal(action, DraftOutcome::Discarded, window, cx);
            return;
        }
        let Some(permit) = self.host_state(window).prompts.acquire() else {
            return;
        };
        let generation = self.modal_generation;
        let sync_pending = matches!(&self.ui_for(window).dialog.modal, Some(Modal::Settings(form)) if form.read(cx).has_sync_edits(cx));
        let only_sync = sync_pending
            && matches!(&self.ui_for(window).dialog.modal, Some(Modal::Settings(form)) if !form.read(cx).is_dirty(cx));
        let mut choices = vec![
            tr(i18n_key::WORKSPACE_KEEP_EDITING),
            tr(i18n_key::WORKSPACE_DISCARD_CHANGES),
        ];
        if !only_sync {
            choices.push(tr(if sync_pending {
                i18n_key::SYNC_SAVE_AND_CONTINUE
            } else {
                i18n_key::COMMON_SAVE
            }));
        }
        let previous = window.focused(cx).map(|handle| handle.downgrade());
        let response = window.prompt(
            PromptLevel::Warning,
            tr(if only_sync {
                i18n_key::SYNC_DISCARD_TITLE
            } else {
                i18n_key::WORKSPACE_SAVE_YOUR_CHANGES
            }),
            Some(tr(if gateway.is_some() {
                i18n_key::CONNECTIONS_VPN_UNSAVED
            } else if sync_pending {
                i18n_key::SYNC_DISCARD_DETAIL
            } else {
                i18n_key::WORKSPACE_THIS_FORM_CONTAINS_UNSAVED_CHANGES
            })),
            &choices,
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            let response = response.await;
            crate::app::interaction::update_origin(&this, cx, |this, window, cx| {
                let valid = permit.is_valid();
                drop(permit);
                if !valid || generation != this.modal_generation {
                    return;
                }
                if response == Ok(1) {
                    this.finish_leaving_modal(action, DraftOutcome::Discarded, window, cx);
                } else {
                    this.resume_editor(previous, window, cx);
                    if response == Ok(2) && !only_sync {
                        let next = if sync_pending {
                            LeaveAction::ContinueSync
                        } else {
                            action
                        };
                        this.save_modal_then(next, window, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
    fn finish_leaving_modal(
        &mut self,
        action: LeaveAction,
        outcome: DraftOutcome,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(Modal::Profile { form, .. }) = self.modal_in(window)
            && form.read(cx).return_to_connection()
        {
            let form = form.clone();
            self.cancel_profile_test(cx);
            self.primary.ui.dialog.error = None;
            let committed = matches!(outcome, DraftOutcome::Saved).then_some(&self.config);
            form.update(cx, |form, cx| form.close_vpn_editor(committed, window, cx));
            if matches!(action, LeaveAction::CloseWindow | LeaveAction::Exit) {
                self.request_leave_modal(action, window, cx);
            }
            cx.notify();
            return;
        }
        if matches!(action, LeaveAction::ContinueSync)
            && !self.lock_screen.locked
            && let Some(Modal::Settings(form)) = &self.ui_for(window).dialog.modal
        {
            let form = form.clone();
            self.ui_for_mut(window).dialog.error = None;
            form.update(cx, |form, cx| {
                form.resume_sync(&self.config.settings, window, cx)
            });
            return;
        }
        let returning = if matches!(action, LeaveAction::CloseModal)
            && window.window_handle() == self.primary.state.handle
        {
            self.retry_on_save(cx)
        } else {
            None
        };
        self.dismiss_window_modal(window, cx);
        self.restore_popup_focus(window, cx);
        match action {
            LeaveAction::CloseModal if let Some(review) = returning => {
                self.return_from_review(review, cx)
            }
            LeaveAction::Retry(retry) => self.retry_after_save(retry, window, cx),
            LeaveAction::Exit => {
                self.request_exit(window, cx);
            }
            LeaveAction::CloseWindow => {
                self.request_window_close(window, cx);
            }
            _ => {}
        }
        cx.notify();
    }
    fn edited_config(&self, cx: &App) -> anyhow::Result<AppConfig> {
        let mut config = self.config.clone();
        match &self.primary.ui.dialog.modal {
            Some(Modal::Profile { form, .. }) => {
                let form = form.read(cx);
                if form.editing_vpn() {
                    form.apply_vpn_edit(&mut config, cx)?;
                } else {
                    let profile = form.profile(&self.config.profiles, cx)?;
                    apply_profile(&mut config, profile);
                }
            }
            Some(Modal::Settings(form)) => {
                config.settings = form.read(cx).settings(cx)?;
            }
            Some(Modal::Group {
                id,
                parent,
                original_name,
                input,
            }) => {
                let name = input.read(cx).value().to_owned();
                // A retry after an uncertain commit edits the already installed group.
                if let Some(group) = config.groups.iter_mut().find(|group| group.id == *id) {
                    group.name = name;
                } else if original_name.is_none() {
                    config.groups.push(Group {
                        id: *id,
                        name,
                        parent: *parent,
                    });
                } else {
                    anyhow::bail!(tr(i18n_key::WORKSPACE_THIS_GROUP_NO_LONGER_EXISTS));
                }
            }
            _ => anyhow::bail!(tr(i18n_key::WORKSPACE_THERE_IS_NO_EDITABLE_FORM_OPEN)),
        }
        config.validate()?;
        Ok(config)
    }

    pub(super) fn edit_group(
        &mut self,
        editing: Option<Uuid>,
        parent: Option<Uuid>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.closing
            || self.lock_screen.locked
            || self.modal_in(window).is_some()
            || self.host_state(window).prompts.is_busy()
        {
            return;
        }
        let (id, parent, original_name) = match editing {
            Some(id) => {
                let Some(group) = self.config.groups.iter().find(|g| g.id == id) else {
                    return;
                };
                (id, group.parent, Some(group.name.clone()))
            }
            None => (Uuid::new_v4(), parent, None),
        };
        let input = name_input(
            i18n_key::WORKSPACE_GROUP_NAME,
            original_name.as_deref().unwrap_or_default(),
            cx,
        );
        self.remember_popup_focus(window, cx);
        input.read(cx).focus_handle().focus(window, cx);
        self.primary.ui.dialog.modal = Some(Modal::Group {
            id,
            parent,
            original_name,
            input,
        });
        cx.notify();
    }

    pub(super) fn edit_session_alias(
        &mut self,
        pane: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let alias = self.session_names.alias(pane).unwrap_or_default();
        let input = name_input(i18n_key::WORKSPACE_SESSION_ALIAS, alias, cx);
        self.remember_popup_focus(window, cx);
        self.ui_for_mut(window).dialog.modal = Some(Modal::SessionAlias { pane, input });
        cx.notify();
    }

    pub(super) fn save_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(Modal::SessionAlias { pane, input }) = self.modal_in(window) {
            if self.closing
                || self.primary.state.is_locked()
                || self.ui_for(window).dialog.has_pending_input(cx)
                || self.host_state(window).prompts.is_busy()
                || !self.modal_submit_enabled(window, cx)
                || self.ui_for(window).dialog.focus_rejected_edit(window, cx)
            {
                return;
            }
            let pane = *pane;
            if self.pane_window(pane) == Some(window.window_handle())
                && self.session_names.contains(pane)
            {
                let value = input.read(cx).value().to_owned();
                self.session_names.set_alias(pane, &value);
                self.refresh_session_name(pane, cx);
                if self.window_focus(window) == pane {
                    self.sync_session_title(window);
                }
            }
            self.finish_leaving_modal(LeaveAction::CloseModal, DraftOutcome::Saved, window, cx);
            return;
        }
        if !self.config_writer.failed()
            && matches!(&self.primary.ui.dialog.modal, Some(Modal::Settings(form)) if !form.read(cx).is_dirty(cx))
        {
            return;
        }
        let action = match &self.primary.ui.dialog.modal {
            Some(Modal::Settings(form)) if form.read(cx).continue_sync_after_save(cx) => {
                LeaveAction::ContinueSync
            }
            Some(Modal::Profile { .. }) => self
                .retry_on_save(cx)
                .map_or(LeaveAction::CloseModal, LeaveAction::Retry),
            _ => LeaveAction::CloseModal,
        };
        self.save_modal_then(action, window, cx);
    }
    fn save_modal_then(
        &mut self,
        action: LeaveAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.closing
            || self.primary.state.is_locked()
            || self.modal_saving
            || self.primary.ui.dialog.has_pending_input(cx)
            || self.host_state(window).prompts.is_busy()
            || self.primary.ui.dialog.focus_rejected_edit(window, cx)
        {
            return;
        }
        let changes = self
            .edited_config(cx)
            .and_then(|_| match &self.primary.ui.dialog.modal {
                Some(Modal::Settings(form)) => Ok((form.read(cx).lock_change(cx)?, None)),
                Some(Modal::Profile { form, .. }) => {
                    let form = form.read(cx);
                    if let Some(id) = form.vpn_editor_id() {
                        let secret = if form.deleting_vpn() {
                            None
                        } else {
                            form.vpn_password_override(&self.config.profiles, cx)?
                        };
                        return Ok((
                            None,
                            secret.map(|secret| credential_commit::CredentialEdit::Gateway {
                                id,
                                secret,
                            }),
                        ));
                    }
                    Ok((
                        None,
                        Some(credential_commit::CredentialEdit::Profile(
                            credential_commit::ProfileCredentials {
                                id: form.id(),
                                destination: form.credential_change(cx)?,
                                route_password: form
                                    .route_password_override(&self.config.profiles, cx)?,
                            },
                        )),
                    ))
                }
                _ => Ok((None, None)),
            });
        let (lock_change, credential_change) = match changes {
            Ok(change) => change,
            Err(error) => {
                let shown = match &self.primary.ui.dialog.modal {
                    Some(Modal::Profile { form, .. }) => form.update(cx, |form, cx| {
                        form.reveal_validation_error(&error, window, cx)
                    }),
                    Some(Modal::Settings(form)) => form.update(cx, |form, cx| {
                        form.reveal_validation_error(&error, window, cx)
                    }),
                    Some(Modal::Group { input, .. })
                        if let Some((i18n_key::COMMON_NAME, message)) =
                            crate::app::forms::validation_details(&error) =>
                    {
                        input.update(cx, |name, cx| {
                            name.set_validation_error(message, cx);
                            name.focus_handle().focus(window, cx);
                        });
                        true
                    }
                    _ => false,
                };
                self.primary.ui.dialog.error = (!shown).then(|| Message::from_error(error));
                cx.notify();
                return;
            }
        };
        let changing_lock = lock_change.is_some();
        let sync_session = self.git_sync.session.clone();
        if changing_lock && self.git_sync.busy {
            self.primary.ui.dialog.error = Some(i18n_key::SYNC_WAIT_FOR_OPERATION.into());
            cx.notify();
            return;
        }
        if changing_lock && !self.can_change_lock_settings(cx) {
            return;
        }
        self.cancel_profile_test(cx);
        self.modal_saving = true;
        let generation = self.modal_generation;
        let previous = window.focused(cx).map(|handle| handle.downgrade());
        // The captured secrets survive an idle lock. Keep the draft intact for write retries.
        self.primary.ui.dialog.focus.focus(window, cx);
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            // Only saves and current credential writes can change the commit snapshot.
            // Vault reads, cleanup, and superseded writes need not delay this form.
            // Other windows can keep browsing while the shared configuration is committed.
            while this
                .update(cx, |this, _| {
                    this.config_writer.saving() || !this.pending_credential_writes.is_empty()
                })
                .unwrap_or(false)
            {
                cx.background_executor()
                    .timer(Duration::from_millis(20))
                    .await;
            }
            let candidate = this.update(cx, |this, cx| {
                let candidate = this.edited_config(cx)?;
                let original = this
                    .config_writer
                    .begin(&this.config)
                    .ok_or_else(|| anyhow::anyhow!(tr(i18n_key::WORKSPACE_SAVING)))?;
                Ok::<_, anyhow::Error>((candidate, this.paths.clone(), original))
            });
            let (mut candidate, path, original) = match candidate {
                Ok(Ok(candidate)) => candidate,
                Ok(Err(error)) => {
                    let _ = Self::update_host(&this, cx.window_handle(), cx, |this, window, cx| {
                        this.modal_saving = false;
                        this.primary.ui.dialog.error = Some(Message::from_error(error));
                        this.resume_editor(previous, window, cx);
                        cx.notify();
                    });
                    return;
                }
                Err(_) => return,
            };
            let prepared = cx
                .background_executor()
                .spawn(async move {
                    if let Some(change) = &lock_change {
                        candidate.app_lock =
                            locking::resolve_lock_change(&candidate.app_lock, change)?;
                    }
                    let binding = lock_change.map(|change| {
                        super::git_sync::LockBindingChange::prepare(sync_session, &path, &change)
                    });
                    let saved = credential_commit::save(candidate, credential_change, &path);
                    let binding = binding.and_then(|change| {
                        if saved.result.is_err() {
                            return None;
                        }
                        match change {
                            Ok(change) => change.map(|change| change.apply(&path)),
                            Err(err) => Some(Err(err)),
                        }
                    });
                    Ok::<_, locking::LockChangeError>((saved, binding))
                })
                .await;
            crate::app::interaction::update_origin(&this, cx, |this, window, cx| {
                this.modal_saving = false;
                let (saved, binding) = match prepared {
                    Ok(prepared) => prepared,
                    Err(error) => {
                        if this.config_writer.finish() {
                            this.save(cx);
                        }
                        this.reject_lock_change(
                            generation,
                            error,
                            i18n_key::SETTINGS_CURRENT_LOCK_PASSWORD,
                            window,
                            cx,
                        );
                        cx.notify();
                        return;
                    }
                };
                let sync_error = this.apply_git_lock_change(binding, cx);
                this.finish_form_save(
                    FormCommit { original, saved },
                    changing_lock,
                    action,
                    previous,
                    window,
                    cx,
                );
                if let Some(error) = sync_error {
                    this.notices.report(NoticeSource::Sync, error);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn finish_form_save(
        &mut self,
        commit: FormCommit,
        changing_lock: bool,
        action: LeaveAction,
        previous: Option<WeakFocusHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let queued = self.config_writer.finish();
        let credential_commit::SaveOutcome {
            config: candidate,
            result,
            unused_credentials,
        } = commit.saved;
        let committed = result
            .as_ref()
            .map_or_else(|error| error.was_committed(), |_| true);
        if changing_lock && committed {
            self.apply_lock_settings(candidate.app_lock.clone(), cx);
            if let Some(Modal::Settings(form)) = &self.primary.ui.dialog.modal {
                form.update(cx, |form, cx| {
                    form.accept_lock_config(&candidate.app_lock, cx)
                });
            }
        }
        if committed {
            if let Err(error) = self.adopt_config_write(
                queued.then_some(&commit.original),
                candidate,
                result.is_ok(),
                cx,
            ) {
                let message = self.record_save_failure(Message::from_error(error));
                self.primary.ui.dialog.error = Some(message);
                self.resume_editor(previous, window, cx);
                return;
            }
            if result.is_ok() {
                self.note_git_config_saved();
            }
        }
        self.credential_cleanup.extend(unused_credentials);
        match result {
            Ok(()) => {
                if matches!(action, LeaveAction::CloseModal)
                    && let Some(item) = self.modal_in(window).and_then(|form| form.library_item(cx))
                {
                    self.reveal_library_item(item);
                }
                self.clear_save_failure();
                self.cleanup_credentials(cx);
                self.save_confirmation = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(Duration::from_secs(3)).await;
                    let _ = this.update(cx, |this, cx| {
                        this.save_confirmation = None;
                        cx.notify();
                    });
                }));
                self.finish_leaving_modal(action, DraftOutcome::Saved, window, cx);
            }
            Err(error) => {
                let message = if matches!(&error, credential_commit::SaveError::Configuration(_)) {
                    self.record_save_failure(Message::from_error(error))
                } else {
                    if queued {
                        self.save(cx);
                    }
                    Message::from_error(error)
                };
                self.primary.ui.dialog.error = Some(message);
                self.cleanup_credentials(cx);
                if committed
                    && let Some(Modal::Profile { form, .. }) = &self.primary.ui.dialog.modal
                    && form.read(cx).editing_vpn()
                {
                    form.update(cx, |form, cx| {
                        form.resume_vpn_after_commit(&self.config, window, cx)
                    });
                } else {
                    self.resume_editor(previous, window, cx);
                }
            }
        }
    }
}

/// A gateway identity change changes the destination behind a remote address such
/// as localhost. Clear dependent secrets in the same durable config transaction.
fn apply_profile(config: &mut AppConfig, profile: Profile) {
    let id = profile.id;
    let Some(existing) = config.profiles.iter_mut().find(|p| p.id == id) else {
        config.profiles.push(profile);
        return;
    };
    let changed_route = matches!(
        (&existing.connection, &profile.connection),
        (Connection::Ssh(before), Connection::Ssh(after)) if existing.vpn_profile != profile.vpn_profile || !before.same_auth_identity(after)
    );
    *existing = profile;
    if changed_route {
        for dependent in &mut config.profiles {
            if dependent.connection.ssh_profile() == Some(id) {
                dependent.clear_destination_trust();
            }
        }
    }
}

impl Workspace {
    pub(super) fn review_tunnel_users(
        &mut self,
        id: Uuid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_palette(super::palette::PaletteScope::TunnelUsers(id), window, cx);
    }

    pub(super) fn delete_profile(&mut self, id: Uuid, window: &mut Window, cx: &mut Context<Self>) {
        if self.config.uses_ssh_profile(id) {
            self.review_tunnel_users(id, window, cx);
            return;
        }
        let Some(profile) = self.config.profiles.iter().find(|p| p.id == id).cloned() else {
            return;
        };
        let Some(permit) = self.host_state(window).prompts.acquire() else {
            return;
        };
        let response = window.prompt(
            PromptLevel::Warning,
            &rustterm::trf!(i18n_key::WORKSPACE_DELETE_PROFILE_NAME, name = profile.name),
            Some(tr(if matches!(profile.connection, Connection::Ssh(_)) {
                i18n_key::WORKSPACE_DELETE_SSH_PROFILE_DETAIL
            } else {
                i18n_key::WORKSPACE_RUNNING_SESSIONS_ARE_UNAFFECTED_YOU_CAN_ALSO_REMOVE_CREDENTIALS_THAT
            })),
            &[tr(i18n_key::COMMON_CANCEL), tr(i18n_key::WORKSPACE_DELETE_PROFILE_ONLY), tr(i18n_key::WORKSPACE_DELETE_PROFILE_AND_CREDENTIALS)],
            cx,
        );
        cx.spawn(async move |this, cx| {
            let answer = response.await.unwrap_or(0);
            if answer == 0 {
                return;
            }
            let _ = this.update(cx, |this, cx| {
                let valid = permit.is_valid();
                drop(permit);
                if !valid {
                    return;
                }
                let selection = this.selection_after_deleting(LibraryItem::Profile(id));
                let removed = match this.config.remove_profile(id) {
                    Ok(removed) => removed,
                    Err(error) => {
                        this.notices.report(
                            NoticeSource::Workspace,
                            rustterm::i18n::Message::from_error(error),
                        );
                        cx.notify();
                        return;
                    }
                };
                this.select_visible_library_item(selection);
                this.pane_profiles.refresh(&this.config.profiles);
                this.regroup_tabs();
                this.refresh_pve_links(cx);
                this.pending_credential_writes.remove(&id);
                this.notices.resolve(NoticeSource::Profile(id));
                if answer == 2 {
                    this.credential_cleanup
                        .extend(removed.iter().flat_map(Profile::credential_references));
                }
                this.local.recent.forget(id);
                this.mark_workspace_dirty(cx);
                this.save(cx);
                cx.notify();
            });
        })
        .detach();
    }
    pub(super) fn delete_group(&mut self, id: Uuid, window: &mut Window, cx: &mut Context<Self>) {
        let Some(permit) = self.host_state(window).prompts.acquire() else {
            return;
        };
        let response = window.prompt(
            PromptLevel::Warning,
            tr(i18n_key::WORKSPACE_DELETE_GROUP_CONFIRMATION),
            Some(tr(i18n_key::WORKSPACE_DELETE_GROUP_KEEP_CHILDREN)),
            &[tr(i18n_key::COMMON_CANCEL), tr(i18n_key::COMMON_DELETE)],
            cx,
        );
        cx.spawn(async move |this, cx| {
            let confirmed = response.await == Ok(1);
            if confirmed {
                let _ = this.update(cx, |this, cx| {
                    let valid = permit.is_valid();
                    drop(permit);
                    if !valid {
                        return;
                    }
                    let selection = this.selection_after_deleting(LibraryItem::Group(Some(id)));
                    this.config.remove_group(id);
                    this.library_folds.forget(id);
                    this.select_visible_library_item(selection);
                    this.save(cx);
                    cx.notify();
                });
            }
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustterm::config::CredentialRef;
    use rustterm::config::{RedisConfig, SqlConfig, SshConfig};

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn form_commit_keeps_desktop_changes_made_during_the_write(app: &mut gpui::TestAppContext) {
        use crate::app::pane::PaneEvent;
        use rustterm::config::{RdpConfig, RdpViewState};

        let desktop = Profile::rdp(
            "Lab",
            RdpConfig {
                host: "lab.example.test".into(),
                username: "operator".into(),
                ..Default::default()
            },
        );
        let config = AppConfig {
            profiles: vec![desktop.clone()],
            ..Default::default()
        };
        let (_dir, owner, ref mut cx) = super::super::test_support::workspace(app, config);
        let index = owner.update_in(cx, |ws, window, cx| {
            window.activate_window();
            ws.open_test_desktop(&desktop, None, window, cx);
            ws.edit_group(None, None, window, cx);
            ws.primary.focused()
        });
        cx.run_until_parked();
        cx.simulate_input("Operations");
        let view = RdpViewState {
            pan: (320, 450),
            ..Default::default()
        };
        let paths = owner.update_in(cx, |ws, window, cx| {
            // Deliver a window event between writing the candidate and handling completion.
            let config = ws.edited_config(cx).unwrap();
            let original = ws.config_writer.begin(&ws.config).unwrap();
            ws.paths.save_config(&config).unwrap();
            ws.pane_event(&PaneEvent::RdpViewChanged { index, view }, window, cx);
            let saved = credential_commit::SaveOutcome {
                config,
                result: Ok(()),
                unused_credentials: Vec::new(),
            };
            ws.finish_form_save(
                FormCommit { original, saved },
                false,
                LeaveAction::CloseModal,
                None,
                window,
                cx,
            );
            ws.paths.clone()
        });
        cx.run_until_parked();
        let disk = paths.load_config().unwrap();
        assert_eq!(disk.groups[0].name, "Operations");
        assert_eq!(disk.rdp_views.get(&desktop.id), Some(&view));
        owner.read_with(cx, |ws, _| {
            assert_eq!(ws.config.rdp_views.get(&desktop.id), Some(&view))
        });
    }

    #[gpui::test]
    fn retrying_an_uncertain_group_save_keeps_one_group(app: &mut gpui::TestAppContext) {
        let (_dir, owner, ref mut cx) =
            super::super::test_support::workspace(app, AppConfig::default());
        owner.update_in(cx, |ws, window, cx| {
            window.activate_window();
            ws.edit_group(None, None, window, cx);
        });
        cx.run_until_parked();
        cx.simulate_input("Operations");
        let (id, line_numbers) = owner.update_in(cx, |ws, window, cx| {
            let saved =
                credential_commit::SaveOutcome {
                    config: ws.edited_config(cx).unwrap(),
                    result: Err(rustterm::config::ConfigError::CommitUncertain(
                        std::io::Error::other("directory sync"),
                    )
                    .into()),
                    unused_credentials: Vec::new(),
                };
            let id = saved.config.groups[0].id;
            let original = ws.config_writer.begin(&ws.config).unwrap();
            let line_numbers = !ws.config.settings.line_numbers;
            ws.config.settings.line_numbers = line_numbers;
            ws.save(cx);
            ws.finish_form_save(
                FormCommit { original, saved },
                false,
                LeaveAction::CloseModal,
                None,
                window,
                cx,
            );
            assert!(ws.primary.ui.dialog.error.is_some());
            assert!(
                !ws.config_writer.saving(),
                "do not overwrite an uncertain commit before review"
            );
            ws.save_modal(window, cx);
            (id, line_numbers)
        });
        cx.run_until_parked();
        owner.read_with(cx, |ws, _| {
            assert!(
                ws.primary.ui.dialog.modal.is_none(),
                "retry should close the editor"
            );
            assert_eq!(ws.config.groups.len(), 1);
            assert_eq!(ws.config.groups[0].id, id);
            let disk = ws.paths.load_config().unwrap();
            assert_eq!(disk.settings.line_numbers, line_numbers);
            assert_eq!(disk.groups[0].id, id);
        });
    }

    #[gpui::test]
    fn retrying_an_uncertain_gateway_save_uses_the_installed_revision(
        app: &mut gpui::TestAppContext,
    ) {
        use super::super::test_support::{routed_desktops, workspace};
        use rustterm::config::ConfigError;
        let mut config = routed_desktops();
        config.vpn_gateways[0]
            .gateway
            .set_credential(Some(CredentialRef::new()));
        config.resolve_vpn_profiles().unwrap();
        let profile = config.profiles[0].clone();
        let (_dir, owner, ref mut cx) = workspace(app, config);
        owner.update_in(cx, |ws, window, cx| {
            ws.edit_profile(profile.into(), window, cx);
            let Some(Modal::Profile { form, .. }) = ws.modal_in(window) else {
                panic!("missing editor");
            };
            form.update(cx, |form, cx| form.review_vpn(window, cx));
            form.read(cx).inputs(cx)[0].update(cx, |name, cx| name.set_value("Branch", cx));
            let saved = credential_commit::SaveOutcome {
                config: ws.edited_config(cx).unwrap(),
                result: Err(
                    ConfigError::CommitUncertain(std::io::Error::other("directory sync")).into(),
                ),
                unused_credentials: Vec::new(),
            };
            let original = ws.config_writer.begin(&ws.config).unwrap();
            ws.finish_form_save(
                FormCommit { original, saved },
                false,
                LeaveAction::CloseModal,
                None,
                window,
                cx,
            );
            assert_eq!(ws.config.vpn_gateways[0].name, "Branch");
            assert!(ws.config_writer.failed() && ws.primary.ui.dialog.error.is_some());
            ws.save_modal(window, cx);
            assert!(ws.modal_saving, "retry was rejected as a stale edit");
        });
        cx.run_until_parked();
        owner.read_with(cx, |ws, _| {
            assert!(!ws.config_writer.failed() && ws.primary.ui.dialog.modal.is_none());
            assert_eq!(ws.config.vpn_gateways.len(), 2);
            assert_eq!(ws.config.vpn_gateways[0].name, "Branch");
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn renaming_a_live_desktop_updates_the_switcher_until_the_target_changes(
        app: &mut gpui::TestAppContext,
    ) {
        let profile = Profile::rdp("Lab", rustterm::config::RdpConfig::default());
        let config = AppConfig {
            profiles: vec![profile.clone()],
            ..Default::default()
        };
        let (_dir, owner, ref mut cx) = super::super::test_support::workspace(app, config);
        let desktop = owner.update_in(cx, |ws, window, cx| {
            window.activate_window();
            let view = ws.open_test_desktop(&profile, None, window, cx);
            view.update(cx, |view, _| view.simulate_desktop())(1, 255);
            window.toggle_fullscreen();
            cx.notify();
            view
        });
        cx.run_until_parked();
        desktop.read_with(cx, |view, _| {
            assert_eq!(view.desktop_titles(), ("Lab", vec!["Lab"]))
        });
        for (name, replace) in [("Work", false), ("Other", true)] {
            owner.update_in(cx, |ws, _, cx| {
                let mut config = ws.config.clone();
                let saved = &mut config.profiles[0];
                saved.name = name.into();
                if replace && let Connection::Rdp(config) = &mut saved.connection {
                    config.host = "other.example.org".into();
                }
                ws.adopt_committed_config(config, true, cx);
                cx.notify();
            });
            cx.run_until_parked();
            desktop.read_with(cx, |view, _| {
                assert_eq!(view.diagnostic_state(), "connected");
                assert_eq!(view.desktop_titles(), ("Work", vec!["Work"]));
            });
        }
    }

    #[gpui::test]
    fn editing_a_target_cannot_redirect_a_previously_saved_session(app: &mut gpui::TestAppContext) {
        let mut profile = Profile::ssh(
            "lab",
            SshConfig {
                host: "one.example.org".into(),
                username: "user".into(),
                ..Default::default()
            },
        );
        let config = AppConfig {
            profiles: vec![profile.clone()],
            ..Default::default()
        };
        let (_dir, owner, ref mut cx) = super::super::test_support::workspace(app, config);
        owner.update_in(cx, |ws, window, cx| {
            let pane = ws.primary.focused();
            ws.pane_profiles
                .bind(pane, profile.clone(), &ws.config.profiles);
            ws.persist_workspace(cx);
            assert_eq!(ws.local.snapshot.panes.len(), 1);
            profile.name = "new name".into();
            ws.edit_profile(profile.clone().into(), window, cx);
            let renamed = ws.edited_config(cx).unwrap();
            assert_eq!(
                ws.workspace_for_profiles(&renamed.profiles, cx).panes.len(),
                1
            );
            ws.dismiss_modal(cx);
            let Connection::Ssh(ssh) = &mut profile.connection else {
                panic!("expected SSH")
            };
            ssh.host = "two.example.org".into();
            ws.edit_profile(profile.into(), window, cx);
            let candidate = ws.edited_config(cx).unwrap();
            assert!(
                ws.workspace_for_profiles(&candidate.profiles, cx)
                    .panes
                    .is_empty()
            );
            let previous = &ws.local.snapshot.panes[0];
            assert!(
                super::super::recovery::profile_at_position(previous, &renamed.profiles).is_some()
            );
            assert!(
                super::super::recovery::profile_at_position(previous, &candidate.profiles)
                    .is_none()
            );
            assert_eq!(ws.local.snapshot.panes.len(), 1);
            assert!(ws.panes.contains_key(&pane));
        });
    }

    #[test]
    fn switching_an_ssh_hop_to_another_vpn_invalidates_downstream_passwords() {
        let mut hop = Profile::ssh("Hop", SshConfig::default());
        hop.vpn_profile = Some(Uuid::new_v4());
        let redis = Profile::redis(
            "Cache",
            RedisConfig {
                ssh_profile: Some(hop.id),
                credential: Some(CredentialRef::new()),
                ..Default::default()
            },
        );
        let mut config = AppConfig {
            profiles: vec![hop.clone(), redis],
            ..Default::default()
        };
        hop.vpn_profile = Some(Uuid::new_v4());
        apply_profile(&mut config, hop);
        assert!(config.profiles[1].connection.credential_ref().is_none());
    }

    #[test]
    fn changing_gateway_identity_invalidates_only_dependent_credentials_and_trust() {
        let mut gateway = Profile::ssh("Gateway", SshConfig::default());
        let reference = CredentialRef::new();
        let redis = Profile::redis(
            "Private Redis",
            RedisConfig {
                ssh_profile: Some(gateway.id),
                credential: Some(reference),
                ..Default::default()
            },
        );
        let direct = Profile::redis(
            "Direct Redis",
            RedisConfig {
                credential: Some(reference),
                ..Default::default()
            },
        );
        let mysql = SqlConfig {
            credential: Some(reference),
            ..SqlConfig::mysql()
        };
        let postgres = SqlConfig {
            credential: Some(reference),
            ..SqlConfig::postgres()
        };
        let mut config = AppConfig {
            profiles: vec![
                gateway.clone(),
                redis,
                Profile::mysql(
                    "Private MySQL",
                    SqlConfig {
                        ssh_profile: Some(gateway.id),
                        ..mysql.clone()
                    },
                ),
                Profile::postgres(
                    "Private PostgreSQL",
                    SqlConfig {
                        ssh_profile: Some(gateway.id),
                        ..postgres.clone()
                    },
                ),
                direct,
                Profile::mysql("Direct MySQL", mysql),
                Profile::postgres("Direct PostgreSQL", postgres),
            ],
            ..Default::default()
        };
        let desktop = rustterm::config::RdpConfig {
            credential: Some(reference),
            certificate_sha256: Some("ab".repeat(32)),
            ..Default::default()
        };
        config.profiles.extend([
            Profile::rdp("Direct desktop", desktop.clone()),
            Profile::rdp(
                "Private desktop",
                rustterm::config::RdpConfig {
                    ssh_profile: Some(gateway.id),
                    ..desktop
                },
            ),
        ]);
        let mut pve = rustterm::config::PveConfig {
            certificate_sha256: Some("ab".repeat(32)),
            auth: rustterm::config::PveAuth::ApiToken("operator@pve!desktop".into()),
            ssh_profile: Some(gateway.id),
            credential: Some(reference),
            ..Default::default()
        };
        pve.set_vm_connection(101, Some(config.profiles[7].id));
        config.profiles.push(Profile::pve("Private cluster", pve));
        gateway.name = "Renamed gateway".into();
        apply_profile(&mut config, gateway.clone());
        for profile in &config.profiles[1..] {
            assert_eq!(profile_reference(profile), Some(reference));
        }
        let Connection::Ssh(ssh) = &mut gateway.connection else {
            unreachable!()
        };
        ssh.host = "other.example".into();
        apply_profile(&mut config, gateway);
        for profile in &config.profiles[1..4] {
            assert_eq!(profile_reference(profile), None);
        }
        for profile in &config.profiles[4..8] {
            assert_eq!(profile_reference(profile), Some(reference));
        }
        let Connection::Rdp(direct) = &config.profiles[7].connection else {
            unreachable!()
        };
        assert!(direct.certificate_sha256.is_some());
        let Connection::Rdp(tunneled) = &config.profiles[8].connection else {
            unreachable!()
        };
        assert_eq!(tunneled.credential, None);
        assert_eq!(tunneled.certificate_sha256, None);
        let Connection::Pve(tunneled) = &config.profiles[9].connection else {
            unreachable!()
        };
        assert!(tunneled.credential.is_none());
        assert!(tunneled.vm_connections.is_empty());
        assert!(tunneled.certificate_sha256.is_none());
    }
}
