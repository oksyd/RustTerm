use super::TerminalView;
use gpui::{ClipboardItem, Context, PromptLevel, Window};
use rustterm::i18n::messages as i18n_key;
use rustterm::i18n::tr;
use rustterm::session::Command;
use std::sync::Arc;

impl TerminalView {
    fn send_shell_action(
        &mut self,
        action: rustterm::session::ShellAction,
        cx: &mut Context<Self>,
    ) {
        if self.window_state.is_locked()
            || self.show_final_alternate
            || self.viewed_run + 1 != self.runs.len()
        {
            return;
        }
        if let Some(run) = self.runs.get(self.viewed_run)
            && let Err(error) = run.send_shell_action(action)
        {
            self.notices
                .report(rustterm::i18n::Message::from_error(error));
            cx.notify();
        }
    }

    pub fn history_run(&self) -> Option<rustterm::config::Uuid> {
        self.runs.get(self.viewed_run).map(|session| session.id())
    }

    pub fn history_actions_allowed(&self, cx: &gpui::App) -> bool {
        !self.chrome_blocked(cx)
    }

    pub(in crate::app) fn command_location_unavailable(&self) -> Option<&'static str> {
        if self.show_final_alternate {
            return Some(i18n_key::TERMINAL_FINAL_ALTERNATE_SCREEN_SNAPSHOT_READ_ONLY);
        }
        self.runs
            .get(self.viewed_run)
            .is_some_and(|session| session.alternate_screen())
            .then_some(i18n_key::TERMINAL_LOCATE_MAIN_SCREEN_ONLY)
    }

    fn focus_for_insertion(
        &self,
        run: rustterm::config::Uuid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.chrome_blocked(cx) || !self.can_insert_history_command(run) {
            return false;
        }
        self.focus.focus(window, cx);
        true
    }

    pub fn insert_saved_command(
        &mut self,
        run: rustterm::config::Uuid,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.focus_for_insertion(run, window, cx) {
            self.paste_text(text, window, cx);
        }
    }

    pub fn insert_history_command(
        &mut self,
        run: rustterm::config::Uuid,
        id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.focus_for_insertion(run, window, cx) {
            self.send(Command::InsertCommandDraft { id }, cx);
        }
    }

    pub fn can_insert_history_command(&self, run: rustterm::config::Uuid) -> bool {
        self.history_run() == Some(run)
            && self.viewed_run + 1 == self.runs.len()
            && self
                .current_run()
                .is_some_and(|session| session.can_insert_command())
            && !self.show_final_alternate
    }

    pub fn history_integration_enabled(&self) -> bool {
        self.snapshot
            .as_ref()
            .is_some_and(|snapshot| snapshot.shell.shell.is_some())
    }
    pub(super) fn navigate_command(
        &mut self,
        previous: bool,
        failed_only: bool,
        cx: &mut Context<Self>,
    ) {
        if !self.chrome_blocked(cx) && !self.show_final_alternate {
            self.send(
                Command::NavigateCommand {
                    previous,
                    failed_only,
                },
                cx,
            );
        }
    }

    pub(super) fn select_command_output(&mut self, cx: &mut Context<Self>) {
        self.select(Command::SelectCommandOutput { id: None }, cx);
    }

    pub fn offer_restore_directory(&mut self, path: Option<String>, cx: &mut Context<Self>) {
        self.previous_directory = path
            .filter(|_| !self.production_protected() && !self.configured_production)
            .filter(|path| self.latest_directory().as_ref() != Some(path))
            .filter(|path| {
                path.starts_with('/') && path.len() <= 4096 && !path.chars().any(char::is_control)
            });
        cx.notify();
    }

    pub(super) fn can_restore_directory(&self) -> bool {
        self.previous_directory.is_some()
            && !self.production_protected()
            && !self.configured_production
            && self.viewed_run + 1 == self.runs.len()
            && !self.show_final_alternate
            && self.current_run().is_some_and(|run| {
                run.state() == rustterm::session::SessionState::Connected && !run.is_read_only()
            })
            && self.snapshot.as_ref().is_none_or(|snapshot| {
                !snapshot.alternate_screen
                    && (snapshot.shell.shell.is_none() || snapshot.shell.at_prompt)
                    && snapshot.shell.interaction
                        != rustterm::terminal::ShellInteraction::HistorySearch
            })
    }

    pub(super) fn restore_previous_directory(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_restore_directory() || self.chrome_blocked(cx) {
            return;
        }
        let Some(path) = self.previous_directory.clone() else {
            return;
        };
        let Some(permit) = self.window_state.prompts.acquire() else {
            return;
        };
        let generation = self.generation;
        let known = self
            .snapshot
            .as_ref()
            .filter(|snapshot| snapshot.shell.at_prompt && !snapshot.alternate_screen)
            .and_then(|snapshot| snapshot.shell.shell);
        let buttons: Vec<&str> = if known.is_some() {
            vec![
                tr(i18n_key::COMMON_CANCEL),
                tr(i18n_key::TERMINAL_CHANGE_DIRECTORY),
            ]
        } else {
            vec![tr(i18n_key::COMMON_CANCEL), "Bash", "Zsh", "Fish"]
        };
        let detail = rustterm::trf!(
            i18n_key::TERMINAL_DIRECTORY_PATH_RUN_THIS_ONLY_AT_A_SHELL_PROMPT_CHOOSE,
            path = path
        );
        let response = window.prompt(
            PromptLevel::Info,
            tr(i18n_key::TERMINAL_RESTORE_DIRECTORY_CONFIRMATION),
            Some(&self.operation_detail(&detail)),
            &buttons,
            cx,
        );
        cx.spawn(async move |this, cx| {
            let choice = response.await.ok();
            let _ = this.update(cx, |this, cx| {
                let valid = permit.is_valid()
                    && this.generation == generation
                    && this.previous_directory.as_ref() == Some(&path)
                    && this.can_restore_directory();
                drop(permit);
                if !valid {
                    return;
                }
                this.previous_directory = None;
                cx.notify();
                let shell = match (known, choice) {
                    (Some(shell), Some(1)) => shell,
                    (None, Some(1)) => "bash",
                    (None, Some(2)) => "zsh",
                    (None, Some(3)) => "fish",
                    _ => return,
                };
                this.send_shell_action(
                    rustterm::session::ShellAction::RestoreDirectory {
                        shell,
                        directory: path,
                    },
                    cx,
                );
            });
        })
        .detach();
    }

    fn sftp_directory(&self) -> Result<Option<&str>, &'static str> {
        let disconnected = i18n_key::CONNECTIONS_THE_SSH_CONNECTION_IS_DISCONNECTED;
        let session = self.current_run().ok_or(disconnected)?;
        if self.kind != super::TerminalKind::Ssh || session.sftp().is_none() {
            return Err(disconnected);
        }
        if !session.protection().allows_enhancements() {
            return Err(i18n_key::CONNECTIONS_PRODUCTION_BLOCKED);
        }
        Ok(self
            .observed_directory
            .as_ref()
            .filter(|(run_id, _)| *run_id == session.id())
            .map(|(_, path)| path.as_str()))
    }

    pub fn sftp_follow(&self) -> SftpFollow<'_> {
        SftpFollow::new(
            self.sftp_directory(),
            self.settings.sftp_follow_directory,
            self.sftp_follow_override,
        )
    }

    pub fn set_sftp_follow(&mut self, enable: bool) {
        self.sftp_follow_override = Some(enable);
    }

    /// Label only the live SSH connection, never the run being read in history.
    pub(in crate::app) fn live_ssh_directory(&self) -> Option<String> {
        if self.kind != super::TerminalKind::Ssh {
            return None;
        }
        let session = self.current_run()?;
        if !session.protection().allows_enhancements()
            || session.state() != rustterm::session::SessionState::Connected
        {
            return None;
        }
        session.current_directory().filter(|s| !s.is_empty())
    }

    // On reconnect, the previous run can remain visible until the next poll.
    fn latest_directory(&self) -> Option<String> {
        self.current_run()
            .and_then(|session| session.current_directory())
    }

    pub fn reconnect_directory(&self) -> Option<String> {
        // Failed attempts have no shell metadata. Keep the original target
        // until a successful connection reports its own directory.
        self.latest_directory()
            .or_else(|| self.previous_directory.clone())
    }

    pub fn command_records(&self) -> Arc<[rustterm::terminal::ShellCommand]> {
        self.runs
            .get(self.viewed_run)
            .map(|session| session.command_history())
            .unwrap_or_default()
    }

    pub fn copy_command_output(&mut self, id: u64, cx: &mut Context<Self>) {
        self.copy_task.take();
        if self.window_state.is_locked() {
            return;
        }
        let records = self.command_records();
        let command = records.iter().find(|command| command.id == id);
        if let Some(output) = command.and_then(|command| command.output.as_deref()) {
            crate::app::clipboard::write(cx, ClipboardItem::new_string(output.to_string()));
        } else {
            self.notices.report(
                if command.is_some_and(|command| command.output_cache_disabled) {
                    i18n_key::TERMINAL_COMMAND_OUTPUT_CACHE_WAS_DISABLED
                } else {
                    i18n_key::TERMINAL_COMMAND_OUTPUT_IS_NO_LONGER_RETAINED_OR_EXCEEDS_64_KIB
                }
                .into(),
            );
            cx.notify();
        }
    }

    pub fn can_enable_shell_integration(&self, cx: &gpui::App) -> bool {
        !self.production_protected()
            && !self.chrome_blocked(cx)
            && !self.window_state.is_locked()
            && self.is_running()
            && self.viewed_run + 1 == self.runs.len()
            && !self
                .snapshot
                .as_ref()
                .is_some_and(|snapshot| snapshot.alternate_screen)
    }

    pub fn enable_shell_integration(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_enable_shell_integration(cx) {
            return;
        }
        let Some(permit) = self.window_state.prompts.acquire() else {
            return;
        };
        let generation = self.generation;
        let response = window.prompt(
            PromptLevel::Info,
            tr(i18n_key::TERMINAL_ENABLE_INTEGRATION_IN_THE_CURRENT_SHELL),
            Some(&self.operation_detail(tr(
                i18n_key::TERMINAL_RUN_THIS_ONLY_AT_A_SHELL_PROMPT_CHOOSE_THE_SHELL,
            ))),
            &[tr(i18n_key::COMMON_CANCEL), "Bash", "Zsh", "Fish"],
            cx,
        );
        cx.spawn(async move |this, cx| {
            let choice = response.await.ok();
            let _ = this.update(cx, |this, cx| {
                let valid = permit.is_valid() && this.generation == generation;
                drop(permit);
                cx.notify();
                if !valid {
                    return;
                }
                let shell = match choice {
                    Some(1) => "bash",
                    Some(2) => "zsh",
                    Some(3) => "fish",
                    _ => return,
                };
                this.send_shell_action(
                    rustterm::session::ShellAction::EnableIntegration { shell },
                    cx,
                );
            });
        })
        .detach();
    }
}

pub(crate) struct SftpFollow<'a> {
    pub enabled: bool,
    directory: Result<Option<&'a str>, &'static str>,
}

impl<'a> SftpFollow<'a> {
    fn new(
        directory: Result<Option<&'a str>, &'static str>,
        default: bool,
        session_override: Option<bool>,
    ) -> Self {
        Self {
            enabled: session_override.unwrap_or(default),
            directory,
        }
    }

    pub fn target(&self) -> Option<&'a str> {
        self.directory.ok().flatten().filter(|_| self.enabled)
    }

    pub fn next_choice(&self) -> Result<bool, &'static str> {
        self.directory.map(|_| !self.enabled)
    }

    pub fn toggle_hint(&self) -> &'static str {
        match self.directory {
            Err(reason) => reason,
            Ok(None) if self.enabled => i18n_key::SFTP_WAITING_FOR_DIRECTORY,
            Ok(_) if self.enabled => i18n_key::WORKSPACE_STOP_FOLLOWING_TERMINAL_DIRECTORY,
            Ok(_) => i18n_key::WORKSPACE_FOLLOW_TERMINAL_DIRECTORY_IN_SFTP,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn reconnect_offers_the_old_directory_only_on_the_new_shell(app: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let (_server, config, [first, second]) = crate::app::test_ssh::with_session_outputs(
            dir.path(),
            [("/srv/build", "Ready"), ("/home/test", "Ready")],
            |_| {},
        );
        let previous = first.current_directory().unwrap();
        let current = second.current_directory().unwrap();
        assert_ne!(previous, current);
        let (pane, ref mut cx) = super::super::test_support::terminal(app, first, &dir);
        pane.update_in(cx, |view, window, cx| {
            view.set_profile(&rustterm::config::Profile::ssh("Build", config), cx);
            let directory = view.reconnect_directory();
            view.reconnect(second, cx);
            view.offer_restore_directory(directory, cx);
            view.choose_run(1, window, cx);
            assert!(
                view.can_restore_directory(),
                "the old shell still displayed during reconnect must not suppress the offer"
            );
            view.restore_previous_directory(window, cx);
        });
        let (_, detail) = cx
            .cx
            .pending_prompt()
            .expect("ask before changing directories");
        assert!(detail.contains(&previous));
        cx.cx.simulate_prompt_answer(tr(i18n_key::COMMON_CANCEL));
        cx.run_until_parked();
        pane.update_in(cx, |view, window, cx| {
            view.choose_run(0, window, cx);
            assert!(!view.can_restore_directory());
            assert_eq!(
                view.reconnect_directory(),
                Some(current),
                "workspace restore must not use an archived shell's directory"
            );
            view.close(cx);
        });
    }

    #[test]
    fn sftp_follows_reported_directory_using_the_session_choice_before_the_default() {
        let cwd = Ok(Some("/srv/app"));
        assert_eq!(SftpFollow::new(cwd, true, None).target(), Some("/srv/app"));
        assert_eq!(SftpFollow::new(cwd, false, None).target(), None);
        assert_eq!(SftpFollow::new(cwd, true, Some(false)).target(), None);
        assert_eq!(
            SftpFollow::new(cwd, false, Some(true)).target(),
            Some("/srv/app")
        );
        for reason in [
            i18n_key::CONNECTIONS_PRODUCTION_BLOCKED,
            i18n_key::CONNECTIONS_THE_SSH_CONNECTION_IS_DISCONNECTED,
        ] {
            let blocked = SftpFollow::new(Err(reason), true, None);
            assert_eq!(blocked.target(), None);
            assert_eq!(blocked.toggle_hint(), reason);
            assert_eq!(blocked.next_choice(), Err(reason));
        }
    }

    #[test]
    fn follow_switch_keeps_the_session_choice_while_waiting_for_the_directory() {
        for (default, session_override, enabled) in [
            (true, None, true),
            (false, None, false),
            (false, Some(true), true),
            (true, Some(false), false),
        ] {
            let waiting = SftpFollow::new(Ok(None), default, session_override);
            assert_eq!(waiting.enabled, enabled);
            assert_eq!(waiting.target(), None);
            let next = waiting
                .next_choice()
                .expect("waiting must allow either follow choice");
            assert_eq!(next, !enabled);
            assert_eq!(
                waiting.toggle_hint(),
                if enabled {
                    i18n_key::SFTP_WAITING_FOR_DIRECTORY
                } else {
                    i18n_key::WORKSPACE_FOLLOW_TERMINAL_DIRECTORY_IN_SFTP
                }
            );
            let reported = SftpFollow::new(Ok(Some("/work")), default, session_override);
            assert_eq!(reported.enabled, enabled);
            assert_eq!(reported.target(), enabled.then_some("/work"));
            let after_toggle = SftpFollow::new(Ok(Some("/work")), default, Some(next));
            assert_eq!(after_toggle.target(), next.then_some("/work"));
            assert_eq!(
                reported.toggle_hint(),
                if enabled {
                    i18n_key::WORKSPACE_STOP_FOLLOWING_TERMINAL_DIRECTORY
                } else {
                    i18n_key::WORKSPACE_FOLLOW_TERMINAL_DIRECTORY_IN_SFTP
                }
            );
        }
    }
}
