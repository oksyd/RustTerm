use super::{TerminalKind, TerminalView};
use crate::app::pane::PaneEvent;
use gpui::{Context, Window};
use rustterm::{config::Uuid, session::Command, terminal::ShellCommand};
use std::time::Duration;

pub(super) const LONG_COMMAND_DURATION: Duration = Duration::from_secs(10);

fn background_completion(
    kind: TerminalKind,
    index: usize,
    run: Uuid,
    command: ShellCommand,
) -> Option<PaneEvent> {
    if command.duration < LONG_COMMAND_DURATION {
        return None;
    }
    if kind == TerminalKind::Ssh && matches!(command.exit_status, Some(0) | None) {
        return Some(PaneEvent::Activity);
    }
    Some(PaneEvent::CommandFinished {
        index,
        run,
        command,
    })
}

impl TerminalView {
    pub(super) fn watch_command_completions(&mut self, cx: &mut Context<Self>) {
        self.command_task = None;
        let Some(session) = self.runs.last() else {
            return;
        };
        let run = session.id();
        let mut completions = session.subscribe_command_completions();
        completions.borrow_and_update();
        self.command_task = Some(cx.spawn(async move |this, cx| {
            while completions.changed().await.is_ok() {
                let command = completions.borrow_and_update().clone();
                let current = this.update(cx, |this, cx| {
                    if this.runs.last().is_none_or(|session| session.id() != run) {
                        return false;
                    }
                    let Some(command) = command else {
                        return true;
                    };
                    cx.notify();
                    let background = !this.visible
                        || !this.window_state.visibility.is_visible()
                        || this.viewed_run + 1 != this.runs.len();
                    if background
                        && !this.window_state.is_locked()
                        && let Some(event) =
                            background_completion(this.kind, this.index, run, command)
                    {
                        this.unread = true;
                        cx.emit(event);
                    }
                    true
                });
                if !matches!(current, Ok(true)) {
                    break;
                }
            }
        }));
    }

    pub fn reveal_completed_command(
        &mut self,
        run: Uuid,
        command: u64,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(index) = self.runs.iter().position(|session| session.id() == run) {
            if index != self.viewed_run {
                self.choose_run(index, window, cx);
            }
            self.send(Command::RevealCommand { id: command }, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustterm::terminal::Terminal;

    #[test]
    fn background_ssh_marks_long_commands_unread_and_only_shows_known_failures() {
        let mut terminal = Terminal::new(80, 24, 100);
        let run = Uuid::new_v4();
        for (marker, exit_status) in [("D;0", Some(0)), ("D", None), ("D;42", Some(42))] {
            terminal.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07build\r\n\x1b]133;C\x07");
            terminal.feed(format!("\x1b]133;{marker}\x07").as_bytes());
            let mut command = terminal.command_history().last().unwrap().clone();
            assert_eq!(command.exit_status, exit_status);
            command.duration = LONG_COMMAND_DURATION - Duration::from_millis(1);
            assert!(background_completion(TerminalKind::Ssh, 7, run, command.clone()).is_none());
            command.duration = LONG_COMMAND_DURATION;
            let id = command.id;
            let event = background_completion(TerminalKind::Ssh, 7, run, command.clone());
            if exit_status == Some(42) {
                assert!(
                    matches!(event, Some(PaneEvent::CommandFinished { index: 7, run: target, command })
                    if target == run && command.id == id)
                );
            } else {
                assert!(
                    matches!(event, Some(PaneEvent::Activity)),
                    "exit status {exit_status:?}"
                );
            }
            assert!(matches!(
                background_completion(TerminalKind::Local, 7, run, command),
                Some(PaneEvent::CommandFinished { .. })
            ));
        }
    }
}
