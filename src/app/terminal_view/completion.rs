use super::TerminalView;
use crate::app::pane::{CommandCompletion, PaneEvent};
use gpui::{Context, Window};
use rustterm::{config::Uuid, session::Command, terminal::ShellCommand};
use std::time::Duration;

pub(super) const LONG_COMMAND_DURATION: Duration = Duration::from_secs(10);

fn background_completion(pane: usize, run: Uuid, command: &ShellCommand) -> Option<PaneEvent> {
    (command.duration >= LONG_COMMAND_DURATION).then_some(PaneEvent::CommandFinished(
        CommandCompletion {
            pane,
            run,
            command: command.id,
            seconds: command.duration.as_secs(),
            exit_status: command.exit_status,
        },
    ))
}

impl TerminalView {
    pub(super) fn watch_command_completions(&mut self, cx: &mut Context<Self>) {
        self.command_task = None;
        let Some(session) = self.current_run() else {
            return;
        };
        let run = session.id();
        let pane = self.index;
        let mut completions = session.subscribe_command_completions();
        completions.borrow_and_update();
        self.command_task = Some(cx.spawn(async move |this, cx| {
            while completions.changed().await.is_ok() {
                let event = completions
                    .borrow_and_update()
                    .as_ref()
                    .and_then(|command| background_completion(pane, run, command));
                let current = this.update(cx, |this, cx| {
                    if this.current_run().is_none_or(|session| session.id() != run) {
                        return false;
                    }
                    cx.notify();
                    let background = !this.visible
                        || !this.window_state.visibility.is_visible()
                        || this.viewed_run + 1 != this.runs.len();
                    if background
                        && !this.window_state.is_locked()
                        && let Some(event) = event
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
            if let Some(reason) = self.command_location_unavailable() {
                self.notices.report(reason.into());
                cx.notify();
                return;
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
    fn all_long_background_commands_carry_their_output_target() {
        let mut terminal = Terminal::new(80, 24, 100);
        let run = Uuid::new_v4();
        for (marker, exit_status) in [("D;0", Some(0)), ("D", None), ("D;42", Some(42))] {
            terminal.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07build\r\n\x1b]133;C\x07");
            terminal.feed(format!("\x1b]133;{marker}\x07").as_bytes());
            let mut command = terminal.command_history().last().unwrap().clone();
            assert_eq!(command.exit_status, exit_status);
            command.duration = LONG_COMMAND_DURATION - Duration::from_millis(1);
            assert!(background_completion(7, run, &command).is_none());
            command.duration = LONG_COMMAND_DURATION;
            let id = command.id;
            let event = background_completion(7, run, &command);
            assert!(
                matches!(event, Some(PaneEvent::CommandFinished(completion))
                    if completion.run == run && completion.command == id
                        && completion.pane == 7 && completion.exit_status == exit_status),
                "exit status {exit_status:?}"
            );
        }
    }
}
