use crate::session::state::LifecycleEvent;

use crate::i18n::messages as i18n_key;

use super::{
    ActorCommand, COMMAND_CAPACITY, Command, FailureKind, SessionState, budget,
    state::Shared,
    transport::{Output, SHUTDOWN_TIMEOUT, Transport, WriteCommand},
    zmodem,
};
use crate::terminal::{MouseEvent, Terminal};
use std::{
    sync::{Arc, atomic::Ordering},
    time::{Duration, SystemTime},
};
use tokio::sync::mpsc;

mod outbox;
mod output;
use outbox::Outbox;
#[cfg(test)]
mod backpressure_tests;
#[cfg(test)]
mod performance_tests;

const POLL_INTERVAL: Duration = Duration::from_millis(10);
const EXIT_DRAIN_TIMEOUT: Duration = Duration::from_secs(2);

pub(super) async fn run(
    mut terminal: Terminal,
    mut commands: mpsc::Receiver<ActorCommand>,
    shared: Arc<Shared>,
    transport: Option<Transport>,
) {
    terminal.set_history_budget(
        shared
            .allocated_budget
            .load(Ordering::Acquire)
            .saturating_sub(shared.retained_base.load(Ordering::Acquire)),
    );
    if let Some(mut transport) = transport {
        let mut transfer = zmodem::Transfer::new(shared.clone(), transport.input.clone());
        let mut deferred_input = std::collections::VecDeque::new();
        let mut deferred_resize = None;
        let mut outbox = Outbox::default();
        let mut output_buffer = output::OutputBuffer::default();
        let mut read_eof = false;
        let mut exit_received = false;
        let mut exit_code = None;
        let mut drain_deadline = None;
        let mut next_search_step = tokio::time::Instant::now();
        let mut scheduled_query = 0;
        let mut foreground_streak = 0usize;
        loop {
            if shared.io_stop.is_cancelled() || (read_eof && exit_received && !transfer.active()) {
                break;
            }
            // Even tiny, immediately ready messages yield to other sessions.
            tokio::task::yield_now().await;
            if transfer.active() {
                outbox.quarantine(&mut deferred_resize);
            }
            if transfer.take_discard_deferred() {
                discard_pending_writes(&mut transfer, &mut outbox, &mut deferred_input, &shared);
            }
            let write_pending =
                !transfer.active() && (deferred_resize.is_some() || !outbox.is_empty());
            let searching = update_search(
                &terminal,
                &shared,
                &mut scheduled_query,
                &mut next_search_step,
            );
            let drain =
                drain_deadline.unwrap_or_else(|| tokio::time::Instant::now() + EXIT_DRAIN_TIMEOUT);
            let selection_deadline = transfer.deadline();
            let prefix_deadline = transfer.prefix_deadline();
            let transfer_active = transfer.active();
            let output_waiting = output_buffer.pending() || !transport.output.is_empty();
            // Prioritize interaction and writes, but admit output after a bounded
            // foreground burst so scrolling/search cannot starve the remote stream.
            let foreground_ready = foreground_streak < 8 || !output_waiting;
            tokio::select! {
                biased;
                _ = shared.io_stop.cancelled() => break,
                permit = transport.input.reserve(), if write_pending => {
                    let Ok(permit) = permit else {
                        // A cancelled writer can close the channel before the
                        // select's cancellation branch gets scheduled.
                        if !shared.io_stop.is_cancelled() {
                            shared.transition(LifecycleEvent::failed(FailureKind::Write, crate::i18n::tr(i18n_key::CONNECTIONS_INPUT_COULD_NOT_BE_DELIVERED_AND_THE_CONNECTION_HAS_STOPPED)));
                        }
                        break;
                    };
                    let write = deferred_resize.take().or_else(|| outbox.pop()).expect("pending terminal write");
                    permit.send(write);
                },
                _ = tokio::time::sleep_until(prefix_deadline.unwrap_or_else(|| tokio::time::Instant::now() + Duration::from_secs(3600))), if prefix_deadline.is_some() && !output_buffer.pending() => {
                    let bytes = transfer.flush_prefix();
                    if let Err(kind) = feed_output(&bytes, &mut terminal, &shared, &mut outbox) {
                        shared.transition(LifecycleEvent::failed(kind, crate::i18n::tr(i18n_key::CONNECTIONS_CANNOT_DELIVER_THE_TERMINAL_PROTOCOL_RESPONSE)));
                        break;
                    }
                },
                _ = tokio::time::sleep_until(selection_deadline.unwrap_or_else(|| tokio::time::Instant::now() + Duration::from_secs(3600))), if selection_deadline.is_some() => {
                    if let Err(kind) = transfer.expire().await {
                        shared.transition(LifecycleEvent::failed(kind, crate::i18n::tr(i18n_key::CONNECTIONS_FAILED_TO_CANCEL_FILE_TRANSFER)));
                        break;
                    }
                },
                Some(event) = transfer.events.recv() => {
                    match transfer.event(event).await {
                        Ok(bytes) => {
                            if transfer.take_discard_deferred() {
                                discard_pending_writes(&mut transfer, &mut outbox, &mut deferred_input, &shared);
                            }
                            if let Err(kind) = feed_transfer_output(&mut transfer, &bytes, &mut terminal, &shared, &mut outbox) {
                                shared.transition(LifecycleEvent::failed(kind, crate::i18n::tr(i18n_key::CONNECTIONS_CANNOT_DELIVER_THE_TERMINAL_PROTOCOL_RESPONSE)));
                                break;
                            }
                        },
                        Err(kind) => { shared.transition(LifecycleEvent::failed(kind, crate::i18n::tr(i18n_key::CONNECTIONS_CANNOT_DELIVER_FILE_TRANSFER_DATA))); break; }
                    }
                },
                _ = tokio::time::sleep_until(drain), if drain_deadline.is_some() => {
                    if !(read_eof && exit_received) {
                        shared.transition(LifecycleEvent::failed(FailureKind::Timeout, crate::i18n::tr(i18n_key::CONNECTIONS_PROCESS_EXIT_AND_END_OF_OUTPUT_WERE_NOT_BOTH_CONFIRMED)));
                    }
                    break;
                },
                _ = shared.budget_notify.notified() => apply_budget(&mut terminal, &shared),
                _ = shared.snapshot_notify.notified(), if foreground_ready => {
                    foreground_streak = foreground_streak.saturating_add(1);
                    publish_snapshot(&mut terminal, &shared);
                },
                _ = tokio::time::sleep_until(next_search_step), if searching => {
                    let progress = terminal.search_step_budgeted(128, Duration::from_millis(1));
                    next_search_step = tokio::time::Instant::now() + if progress.complete { Duration::from_millis(250) } else { POLL_INTERVAL };
                    shared.changed();
                },
                result = &mut transport.exit, if !exit_received => {
                    exit_received = true;
                    drain_deadline.get_or_insert(tokio::time::Instant::now() + if transfer.active() { SHUTDOWN_TIMEOUT } else { EXIT_DRAIN_TIMEOUT });
                    shared.transition(LifecycleEvent::Closing);
                    match result { Ok(Ok(code)) => exit_code = code, Ok(Err(message)) => { shared.transition(LifecycleEvent::failed(FailureKind::Process, message)); break; }, Err(_) => { shared.transition(LifecycleEvent::failed(FailureKind::Process, crate::i18n::tr(i18n_key::CONNECTIONS_THE_TRANSPORT_TASK_ENDED_UNEXPECTEDLY))); break; } }
                }
                command = async {
                    if !transfer_active && let Some(command) = deferred_input.pop_front() {
                        return Some(command);
                    }
                    commands.recv().await
                }, if foreground_ready && (transfer_active || outbox.can_accept_command()) => {
                    foreground_streak = foreground_streak.saturating_add(1);
                    let Some(command) = command else { break; };
                    match command {
                        ActorCommand::ZmodemStart { id, selection } => {
                            if let Err(kind) = transfer.start(id, selection).await {
                                shared.transition(LifecycleEvent::failed(kind, crate::i18n::tr(i18n_key::CONNECTIONS_FILE_TRANSFER_COULD_NOT_START_AND_THE_REMOTE_TRANSFER_COULD)));
                                break;
                            }
                            continue;
                        }
                        ActorCommand::ZmodemCancel { id } => {
                            if let Err(kind) = transfer.cancel(id).await {
                                shared.transition(LifecycleEvent::failed(kind, crate::i18n::tr(i18n_key::CONNECTIONS_CANNOT_DELIVER_THE_FILE_TRANSFER_CANCELLATION_MESSAGE)));
                                break;
                            }
                            continue;
                        }
                        _ if transfer.active() && command.tracks_input() => {
                            // These bytes were admitted before the handshake was seen.
                            // Hold them once, without sending them into the binary protocol.
                            if deferred_input.len() >= COMMAND_CAPACITY {
                                shared.transition(LifecycleEvent::failed(FailureKind::Backpressure, crate::i18n::tr(i18n_key::CONNECTIONS_PENDING_INPUT_EXCEEDED_THE_LIMIT_DURING_FILE_TRANSFER_THE_CONNECTION)));
                                break;
                            }
                            deferred_input.push_back(command);
                            continue;
                        }
                        ActorCommand::User(Command::Mouse { .. } | Command::Focus(_)) if transfer.active() => continue,
                        _ => {}
                    }
                    let ephemeral = matches!(&command, ActorCommand::User(Command::Mouse { .. } | Command::Focus(_)));
                    if let Some(write) = command_effect(command, &mut terminal, &shared, !exit_received && !read_eof)
                    {
                        if transfer.active() && matches!(write, WriteCommand::Resize(..)) {
                            deferred_resize = Some(write);
                        } else if let Err(kind) = outbox.push(write, ephemeral) {
                            if !shared.io_stop.is_cancelled() { shared.transition(LifecycleEvent::failed(kind, crate::i18n::tr(i18n_key::CONNECTIONS_INPUT_COULD_NOT_BE_DELIVERED_AND_THE_CONNECTION_HAS_STOPPED))); }
                            break;
                        }
                    }
                },
                output = output_buffer.next(&mut transport.output), if !read_eof => match output {
                    Some(Output::Data(bytes)) => {
                        foreground_streak = 0;
                        let started = std::time::Instant::now();
                        let count = bytes.len();
                        match transfer.receive(bytes).await {
                            Ok(bytes) => {
                                if let Some(forwarding) = shared.forwarding.lock().unwrap_or_else(|e| e.into_inner()).clone() {
                                    forwarding.observe_output(&bytes);
                                }
                                if transfer.take_discard_deferred() {
                                    discard_pending_writes(&mut transfer, &mut outbox, &mut deferred_input, &shared);
                                }
                                if let Err(kind) = feed_transfer_output(&mut transfer, &bytes, &mut terminal, &shared, &mut outbox) {
                                    if !shared.io_stop.is_cancelled() { shared.transition(LifecycleEvent::failed(kind, crate::i18n::tr(i18n_key::CONNECTIONS_CANNOT_DELIVER_THE_PROTOCOL_RESPONSE_THE_CONNECTION_HAS_STOPPED))); }
                                    break;
                                }
                            },
                            Err(kind) => { shared.transition(LifecycleEvent::failed(kind, crate::i18n::tr(i18n_key::CONNECTIONS_CANNOT_DELIVER_THE_FILE_TRANSFER_PROTOCOL_RESPONSE))); break; }
                        }
                        output_buffer.parsed(count, started);
                    }
                    Some(Output::Eof) | None => {
                        read_eof = true;
                        drain_deadline.get_or_insert(tokio::time::Instant::now() + if transfer.active() { SHUTDOWN_TIMEOUT } else { EXIT_DRAIN_TIMEOUT });
                        shared.transition(LifecycleEvent::Closing);
                    },
                    Some(Output::Error(kind,message)) => {
                        // Transport cancellation also wakes pending reads/writes
                        // with errors. An intentional disconnect is not a failure.
                        if !shared.io_stop.is_cancelled() { shared.transition(LifecycleEvent::failed(kind,message)); }
                        break;
                    },
                },

            }
        }
        let discard_protocol = transfer.active();
        let tail = transfer.shutdown().await;
        if !tail.is_empty() {
            terminal.feed(&tail);
            publish_shell_state(&terminal, &shared);
            shared.output_received(&tail);
        }
        drop(transfer);
        match transport
            .shutdown_filtered(&shared, exit_received, &mut terminal, discard_protocol)
            .await
        {
            Ok(Some(code)) => exit_code = Some(code),
            Ok(None) => {}
            Err((kind, message)) => {
                shared.transition(LifecycleEvent::failed(kind, message));
            }
        }
        if !matches!(shared.current_state(), SessionState::Failed { .. }) {
            if let Some((kind, message)) = shared
                .remote_failure
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take()
            {
                shared.transition(LifecycleEvent::failed(kind, message));
            } else {
                shared.transition(LifecycleEvent::Disconnected { exit_code });
            }
        }
    }
    publish_shell_state(&terminal, &shared);
    shared.io_stop.cancel();
    if shared.unacknowledged_inputs.load(Ordering::Acquire) > 0 {
        shared.report_input_loss();
    }
    terminal.freeze();
    *shared.ended_at.lock().unwrap_or_else(|e| e.into_inner()) = Some(SystemTime::now());
    *shared
        .final_alternate
        .write()
        .unwrap_or_else(|e| e.into_inner()) = terminal.final_alt_snapshot();
    shared
        .retained_base
        .store(terminal.retained_base_bytes(), Ordering::Release);
    shared.read_only.store(true, Ordering::Release);
    budget::rebalance();
    apply_budget(&mut terminal, &shared);
    shared.changed();
    // Frozen instances keep one authoritative grid. Reconnect creates a new
    // Session; archives cannot receive bytes or emit any transport messages.
    let mut next_search_step = tokio::time::Instant::now();
    let mut scheduled_query = 0;
    loop {
        if shared.actor_stop.is_cancelled() {
            break;
        }
        let searching = update_search(
            &terminal,
            &shared,
            &mut scheduled_query,
            &mut next_search_step,
        );
        tokio::select! {
            _ = shared.actor_stop.cancelled() => break,
            _ = shared.budget_notify.notified() => apply_budget(&mut terminal, &shared),
            _ = shared.snapshot_notify.notified() => publish_snapshot(&mut terminal, &shared),
            _ = tokio::time::sleep_until(next_search_step), if searching => {
                    let progress = terminal.search_step_budgeted(128, Duration::from_millis(1));
                    next_search_step = tokio::time::Instant::now() + if progress.complete { Duration::from_millis(250) } else { POLL_INTERVAL };
                    shared.changed();
                },
            command = commands.recv() => {
                let Some(command) = command else { break; };
                command_effect(command, &mut terminal, &shared, false);
            }
        }
    }
    shared.snapshot_pending.store(false, Ordering::Release);
}
fn update_search(
    terminal: &Terminal,
    shared: &Shared,
    scheduled: &mut u64,
    next_step: &mut tokio::time::Instant,
) -> bool {
    let status = terminal.search_status();
    let active = !status.query.is_empty();
    let changed = status.query_id != *scheduled;
    if changed {
        *scheduled = status.query_id;
        *next_step = tokio::time::Instant::now();
    }
    let searching = active && !status.complete && !status.paused;
    if active || changed {
        let mut current = shared.search.lock().unwrap_or_else(|e| e.into_inner());
        if current.as_deref() != Some(&status) && !shared.evicted.load(Ordering::Acquire) {
            *current = active.then(|| Arc::new(status));
        }
    }
    searching
}

fn discard_pending_writes(
    transfer: &mut zmodem::Transfer,
    outbox: &mut Outbox,
    deferred_input: &mut std::collections::VecDeque<ActorCommand>,
    shared: &Shared,
) {
    let count = deferred_input.len() + outbox.discard_input();
    deferred_input.clear();
    for _ in 0..count {
        shared.input_completed();
    }
    transfer.note_discarded_input(count);
}

fn feed_transfer_output(
    transfer: &mut zmodem::Transfer,
    bytes: &[u8],
    terminal: &mut Terminal,
    shared: &Shared,
    outbox: &mut Outbox,
) -> std::result::Result<(), FailureKind> {
    feed_output(bytes, terminal, shared, outbox)?;
    if transfer.take_upload_started() {
        terminal.mark_rz_upload();
    }
    Ok(())
}

fn feed_output(
    bytes: &[u8],
    terminal: &mut Terminal,
    shared: &Shared,
    outbox: &mut Outbox,
) -> std::result::Result<(), FailureKind> {
    if bytes.is_empty() {
        return Ok(());
    }
    let replies = terminal.feed(bytes);
    publish_shell_state(terminal, shared);
    shared.output_received(bytes);
    for reply in replies {
        outbox.reply(reply)?;
    }
    Ok(())
}
fn publish_shell_state(terminal: &Terminal, shared: &Shared) {
    {
        let mut shell = shared
            .shell_state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if shared.actor_stop.is_cancelled() || shared.evicted.load(Ordering::Acquire) {
            return;
        }
        if shell.current_directory.as_deref() != terminal.current_directory() {
            shell.current_directory = terminal.current_directory().map(str::to_owned);
        }
        shell.can_insert_command = terminal.can_insert_command();
        shell.alternate_screen = terminal.is_alternate();
    }
    if shared.actor_stop.is_cancelled()
        || shared.io_stop.is_cancelled()
        || shared.read_only.load(Ordering::Acquire)
    {
        return;
    }
    let Some(command) = terminal.last_completed_command() else {
        return;
    };
    let previous_id = shared
        .command_completion
        .borrow()
        .as_ref()
        .map(|command| command.id);
    if previous_id != Some(command.id) {
        let mut history = shared
            .command_history
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if shared.evicted.load(Ordering::Acquire) || shared.actor_stop.is_cancelled() {
            return;
        }
        *history = terminal.command_history();
        shared
            .command_completion
            .send_replace(Some(command.clone()));
    }
}
fn apply_budget(terminal: &mut Terminal, shared: &Shared) {
    terminal.set_history_budget(
        shared
            .allocated_budget
            .load(Ordering::Acquire)
            .saturating_sub(shared.retained_base.load(Ordering::Acquire)),
    );
    shared.changed();
}
fn publish_snapshot(terminal: &mut Terminal, shared: &Shared) {
    let snapshot = Arc::new(terminal.snapshot());
    shared.snapshot.send_if_modified(|cached| {
        // Clear admission before waking the view. Keep the eviction check
        // under the cache lock so a late frame cannot restore it.
        shared.snapshot_pending.store(false, Ordering::Release);
        if shared.evicted.load(Ordering::Acquire) || shared.actor_stop.is_cancelled() {
            return false;
        }
        *cached = snapshot;
        shared.snapshot_count.fetch_add(1, Ordering::Release);
        true
    });
}
fn command_effect(
    command: ActorCommand,
    terminal: &mut Terminal,
    shared: &Shared,
    connected: bool,
) -> Option<WriteCommand> {
    if let ActorCommand::User(command) = &command
        && (command.selects_text() || command.navigates_commands())
    {
        terminal.cancel_search_navigation();
    }
    let follows_input = command.tracks_input();
    let mut write = match command {
        ActorCommand::User(Command::Text(text)) | ActorCommand::Shell(text) if connected => {
            Some(WriteCommand::UserInput(text.into_bytes()))
        }
        ActorCommand::User(Command::MetaText(text)) if connected => {
            Some(WriteCommand::UserInput(terminal.encode_meta_text(&text)))
        }
        ActorCommand::User(Command::Key {
            key,
            ctrl,
            alt,
            shift,
        }) if connected => Some(WriteCommand::UserInput(
            terminal.encode_key(&key, ctrl, alt, shift),
        )),
        ActorCommand::User(Command::Paste(text) | Command::ReviewedPaste { text, .. })
            if connected =>
        {
            Some(WriteCommand::UserInput(terminal.encode_paste(&text)))
        }
        ActorCommand::User(Command::InsertCommandDraft { id }) if connected => {
            Some(WriteCommand::UserInput(terminal.command_draft(id)))
        }
        ActorCommand::User(Command::Mouse {
            button,
            column,
            row,
            pressed,
            motion,
            shift,
            alt,
            ctrl,
        }) if connected => Some(WriteCommand::Data(terminal.encode_mouse(MouseEvent {
            button,
            column,
            row,
            pressed,
            motion,
            shift,
            alt,
            ctrl,
        }))),
        ActorCommand::User(Command::Focus(focused))
            if connected && terminal.modes().focus_reporting =>
        {
            Some(WriteCommand::Data(
                if focused { b"\x1b[I" } else { b"\x1b[O" }.to_vec(),
            ))
        }
        ActorCommand::Resize {
            columns,
            rows,
            receipt,
        } => {
            terminal.resize(columns, rows);
            if shared.read_only.load(Ordering::Acquire) {
                shared
                    .retained_base
                    .store(terminal.retained_base_bytes(), Ordering::Release);
                budget::rebalance();
                apply_budget(terminal, shared);
            }
            receipt.0.store(true, Ordering::Release);
            shared.changed();
            return connected.then_some(WriteCommand::Resize(columns, rows));
        }
        ActorCommand::User(Command::Scroll(lines)) => {
            terminal.scroll(lines);
            None
        }
        ActorCommand::User(Command::ScrollFractional(lines)) => {
            terminal.scroll_fractional(lines);
            None
        }
        ActorCommand::User(Command::AlternateScroll(lines)) if connected => Some(
            WriteCommand::UserInput(terminal.encode_alternate_scroll(lines)),
        ),
        ActorCommand::User(Command::ScrollTo(offset)) => {
            terminal.scroll_to(offset);
            None
        }
        ActorCommand::User(Command::ScrollToBottom) => {
            terminal.scroll_to_bottom();
            None
        }
        ActorCommand::User(Command::NavigateCommand {
            previous,
            failed_only,
        }) => {
            terminal.navigate_command(previous, failed_only);
            None
        }
        ActorCommand::User(Command::SelectCommandOutput { id }) => {
            terminal.select_command_output(id);
            None
        }
        ActorCommand::User(Command::RevealCommand { id }) => {
            terminal.reveal_command(id);
            None
        }
        ActorCommand::User(Command::ToggleCommandFold { id }) => {
            terminal.toggle_command_fold(id);
            None
        }
        ActorCommand::User(Command::RevealCommandBlock { id }) => {
            terminal.reveal_command_block(id);
            None
        }
        ActorCommand::User(Command::SearchScoped {
            query,
            case_sensitive,
            scope,
        }) => {
            let previous = terminal.search_status();
            if previous.query != query
                || previous.case_sensitive != case_sensitive
                || previous.scope != scope
            {
                terminal.start_scoped_search(query, case_sensitive, scope);
            }
            None
        }
        ActorCommand::User(Command::SelectCommandBlock { id }) => {
            terminal.select_command_block(id);
            None
        }
        ActorCommand::User(Command::BeginSelection { column, row, kind }) => {
            terminal.begin_selection(column, row, kind);
            None
        }
        ActorCommand::User(Command::BeginSelectionAt {
            position,
            kind,
            extend,
        }) => {
            terminal.begin_selection_at(position, kind, extend);
            None
        }
        ActorCommand::User(Command::DragSelection(pointer)) => {
            terminal.drag_selection(pointer);
            None
        }
        ActorCommand::User(Command::UpdateSelectionAt(position)) => {
            terminal.update_selection_at(position);
            None
        }
        ActorCommand::User(Command::UpdateSelection { column, row }) => {
            terminal.update_selection(column, row);
            None
        }
        ActorCommand::User(Command::ClearSelection) => {
            terminal.clear_selection();
            None
        }
        ActorCommand::User(Command::SelectAll) => {
            terminal.select_all();
            None
        }
        ActorCommand::CopyCommandBlock { id, part, reply } => {
            if !reply.is_closed()
                && !shared.evicted.load(Ordering::Acquire)
                && !shared.actor_stop.is_cancelled()
            {
                let _ = reply.send(terminal.copy_command_block(id, part));
            }
            return None;
        }
        ActorCommand::CopySelection { read, reply } => {
            if !reply.is_closed()
                && !shared.evicted.load(Ordering::Acquire)
                && !shared.actor_stop.is_cancelled()
            {
                let _ = reply.send(read(terminal));
            }
            return None;
        }
        ActorCommand::User(Command::Search {
            query,
            case_sensitive,
        }) => {
            terminal.start_search(query, case_sensitive);
            None
        }
        ActorCommand::User(Command::BeginSearchNavigation) => {
            terminal.begin_search_navigation();
            None
        }
        ActorCommand::User(Command::FinishSearchNavigation { restore_position }) => {
            terminal.finish_search_navigation(restore_position);
            None
        }
        ActorCommand::User(Command::CancelSearch) => {
            terminal.cancel_search();
            None
        }
        ActorCommand::User(Command::NextMatch { backwards }) => {
            terminal.search_next(backwards);
            None
        }
        ActorCommand::User(Command::SelectSearchMatch { query_id, index }) => {
            terminal.select_search_match(query_id, index);
            None
        }
        ActorCommand::User(Command::SelectSearchMarker { query_id, line_id }) => {
            terminal.select_search_marker(query_id, line_id);
            None
        }
        ActorCommand::User(Command::SetTheme(theme)) => {
            terminal.set_theme(theme);
            None
        }
        ActorCommand::User(Command::SetHighlight(enabled)) => {
            terminal.set_highlight(enabled);
            None
        }
        ActorCommand::User(Command::SetWordDelimiters(delimiters)) => {
            terminal.set_word_delimiters(&delimiters);
            None
        }
        ActorCommand::User(Command::SetSelectionHighlight(enabled)) => {
            terminal.set_selection_highlight(enabled);
            None
        }
        ActorCommand::User(Command::SetHistoryBudget { lines, bytes }) => {
            shared.requested_budget.store(bytes, Ordering::Release);
            budget::rebalance();
            terminal.set_history_limits(
                lines,
                shared
                    .allocated_budget
                    .load(Ordering::Acquire)
                    .saturating_sub(shared.retained_base.load(Ordering::Acquire)),
            );
            None
        }
        ActorCommand::User(_)
        | ActorCommand::Shell(_)
        | ActorCommand::ZmodemStart { .. }
        | ActorCommand::ZmodemCancel { .. } => None,
    };
    if matches!(&write, Some(WriteCommand::UserInput(bytes)) if bytes.is_empty()) {
        if follows_input {
            shared.input_completed();
        }
        write = None;
    } else if follows_input {
        if connected {
            terminal.clear_selection();
            terminal.scroll_to_bottom();
            if shared.local_echo.load(Ordering::Acquire)
                && let Some(WriteCommand::UserInput(bytes)) = &write
            {
                terminal.feed(&super::telnet::local_echo(bytes));
            }
        } else {
            shared.input_completed();
            shared.report_input_loss();
        }
    }
    shared.changed();
    write
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::{SelectionKind, SendError, Session};
    use tokio::sync::oneshot;

    #[tokio::test]
    async fn zmodem_actor_isolates_input_resize_and_terminal_replies() {
        let (session, terminal, commands) = Session::create(80, 24, 0).unwrap();
        session.shared.transition(LifecycleEvent::Connected);
        let (output, receive) = mpsc::channel(8);
        let (input, mut writes) = mpsc::channel(8);
        let (exit, exited) = oneshot::channel();
        let shared = session.shared.clone();
        let task = tokio::spawn(run(
            terminal,
            commands,
            shared.clone(),
            Some(Transport {
                output: receive,
                input,
                exit: exited,
                tasks: vec![],
                reaper: None,
            }),
        ));
        output
            .send(Output::Data(
                b"\x1b[6n**\x18B00000000000000\r\n\x11".to_vec(),
            ))
            .await
            .unwrap();
        let status = tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                if let Some(status) = session.zmodem_status() {
                    break status;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(
            session.send(Command::Paste("not protocol data".into())),
            Err(SendError::TransferBusy)
        );
        let resize = session.resize(90, 26).unwrap();
        tokio::time::timeout(Duration::from_secs(1), async {
            while !resize.is_complete() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert!(
            writes.try_recv().is_err(),
            "DSR replies and resize must wait for the transfer"
        );
        session.cancel_zmodem(status.id).unwrap();
        let cancellation = tokio::time::timeout(Duration::from_secs(1), writes.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(
            matches!(cancellation, WriteCommand::Data(bytes) if bytes.starts_with(b"\x18\x18\x18\x18"))
        );
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(1), writes.recv())
                .await
                .unwrap(),
            Some(WriteCommand::Resize(90, 26))
        ));
        assert!(
            writes.try_recv().is_err(),
            "stale DSR reply must not corrupt the cancelled protocol"
        );
        session.send(Command::Text("after".into())).unwrap();
        assert!(
            matches!(tokio::time::timeout(Duration::from_secs(1), writes.recv()).await.unwrap(), Some(WriteCommand::UserInput(bytes)) if bytes == b"after")
        );
        shared.input_completed();
        output.send(Output::Eof).await.unwrap();
        exit.send(Ok(Some(0))).unwrap();
        session.close();
        tokio::time::timeout(Duration::from_secs(1), task)
            .await
            .unwrap()
            .unwrap();
    }

    #[test]
    fn resize_receipts_confirm_only_their_processed_command() {
        let mut terminal = Terminal::new(80, 24, 0);
        let shared = Shared::new(&terminal);
        let (commands, mut receiver) = mpsc::channel(4);
        let session = Session {
            commands,
            shared,
            protection: Default::default(),
        };
        let first = session.resize(81, 25).unwrap();
        // Identical dimensions must still have independent completion receipts.
        let second = session.resize(81, 25).unwrap();
        assert!(!first.is_complete());
        assert!(!second.is_complete());

        let write = command_effect(
            receiver.try_recv().unwrap(),
            &mut terminal,
            &session.shared,
            true,
        );
        assert!(matches!(write, Some(WriteCommand::Resize(81, 25))));
        assert_eq!(terminal.dimensions(), (81, 25));
        assert!(first.is_complete());
        assert!(!second.is_complete());
        // No snapshot was requested or published to acknowledge the resize.
        assert_eq!(session.snapshot().columns, 80);

        command_effect(
            receiver.try_recv().unwrap(),
            &mut terminal,
            &session.shared,
            false,
        );
        assert!(first.is_complete());
        assert!(second.is_complete());
    }

    #[test]
    fn production_preserves_typed_unicode_meta_shortcuts_and_enter_in_order() {
        let (session, mut terminal, mut commands) = Session::create_with_protection(
            80,
            24,
            10,
            crate::session::SessionProtection::Production,
        )
        .unwrap();
        session.shared.transition(LifecycleEvent::Connected);
        let mut received = Vec::new();
        for command in [
            Command::Text("中文".into()),
            Command::MetaText("ç".into()),
            Command::Key {
                key: "r".into(),
                ctrl: true,
                alt: false,
                shift: false,
            },
            Command::Key {
                key: "enter".into(),
                ctrl: false,
                alt: false,
                shift: false,
            },
        ] {
            session.send(command).unwrap();
            let command = commands.try_recv().unwrap();
            let Some(WriteCommand::UserInput(bytes)) =
                command_effect(command, &mut terminal, &session.shared, true)
            else {
                panic!("missing terminal input")
            };
            received.extend(bytes);
        }
        assert_eq!(received, "中文\x1bç\x12\r".as_bytes());
    }

    #[test]
    fn production_never_caches_remote_command_output_even_after_settings_reload() {
        let (session, mut terminal, _commands) = Session::create_with_protection(
            80,
            24,
            10,
            crate::session::SessionProtection::Production,
        )
        .unwrap();
        let mut outbox = Outbox::default();
        for id in 1..=2 {
            if id == 2 {
                session.set_command_output_cache(true);
            }
            feed_output(
                b"\x1b]133;B\x07printf test\r\n\x1b]133;C\x07test\r\n\x1b]133;D;0\x07",
                &mut terminal,
                &session.shared,
                &mut outbox,
            )
            .unwrap();
            let history = session.command_history();
            assert_eq!(history.len(), id);
            assert!(history[id - 1].output.is_none());
            assert!(history[id - 1].output_cache_disabled);
        }
    }

    #[test]
    fn disabling_command_cache_works_even_when_the_input_queue_is_full() {
        let (session, mut terminal, _commands) = Session::create(80, 24, 10).unwrap();
        for _ in 0..COMMAND_CAPACITY {
            session.send(Command::Scroll(1)).unwrap();
        }
        assert_eq!(
            session.send(Command::Scroll(1)),
            Err(crate::session::SendError::Busy)
        );
        session.set_command_output_cache(false);
        feed_output(
            b"\x1b]133;B\x07printf test\r\n\x1b]133;C\x07test\r\n\x1b]133;D;0\x07",
            &mut terminal,
            &session.shared,
            &mut Outbox::default(),
        )
        .unwrap();
        assert!(
            session
                .command_history()
                .last()
                .unwrap()
                .output_cache_disabled
        );
    }

    #[test]
    fn output_cache_setting_reaches_actor_and_preserves_completion_events() {
        let (session, mut terminal, _commands) = Session::create(80, 24, 10).unwrap();
        let mut completions = session.subscribe_command_completions();
        let mut outbox = Outbox::default();
        for (enabled, id) in [(false, 1), (true, 2)] {
            session.set_command_output_cache(enabled);
            feed_output(
                b"\x1b]133;B\x07printf test\r\n\x1b]133;C\x07test\r\n\x1b]133;D;0\x07",
                &mut terminal,
                &session.shared,
                &mut outbox,
            )
            .unwrap();
            assert!(completions.has_changed().unwrap());
            let completion = completions.borrow_and_update().clone().unwrap();
            assert_eq!(completion.id, id);
            assert_eq!(completion.exit_status, Some(0));
            assert_eq!(completion.output.is_some(), enabled);
            assert_eq!(completion.output_cache_disabled, !enabled);
            assert_eq!(session.command_history().len(), id as usize);
        }
    }

    #[tokio::test]
    async fn archived_search_reports_progress_without_materializing_hidden_frames() {
        let (session, mut terminal, commands) = Session::create(80, 24, 100).unwrap();
        session.set_visible(false);
        terminal.feed(b"hit\r\nhit");
        let actor = tokio::spawn(run(terminal, commands, session.shared.clone(), None));
        let frames = session.snapshot_count();
        let search = || Command::SearchScoped {
            query: "hit".into(),
            case_sensitive: true,
            scope: crate::terminal::SearchScope::Session,
        };
        session.send(search()).unwrap();
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if let Some(status) = session.search_status()
                    && status.complete
                {
                    assert_eq!(status.matches, 2);
                    session
                        .send(Command::SelectSearchMatch {
                            query_id: status.query_id,
                            index: 1,
                        })
                        .unwrap();
                    session.send(search()).unwrap();
                    break;
                }
                tokio::task::yield_now().await;
            }
            while session
                .search_status()
                .is_none_or(|status| status.current != Some(1))
            {
                tokio::task::yield_now().await;
            }
            session.send(Command::CancelSearch).unwrap();
            while session.search_status().is_some() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(session.snapshot_count(), frames);
        session.close();
        actor.await.unwrap();
    }

    #[test]
    fn hidden_command_completions_publish_once_without_snapshots_and_stop_on_disconnect() {
        let (session, mut terminal, _commands) = Session::create(80, 24, 10).unwrap();
        session.set_visible(false);
        let mut completions = session.subscribe_command_completions();
        let frames = session.subscribe_snapshots();
        assert!(completions.borrow_and_update().is_none());
        let mut outbox = Outbox::default();
        feed_output(
            b"\x1b]133;B\x07printf first\r\n\x1b]133;C\x07first\r\n\x1b]133;D;0\x07",
            &mut terminal,
            &session.shared,
            &mut outbox,
        )
        .unwrap();
        assert!(completions.has_changed().unwrap());
        let first = completions.borrow_and_update().as_ref().unwrap().id;
        assert_eq!(session.command_history().len(), 1);
        assert_eq!(session.command_history()[0].id, first);
        assert_eq!(session.snapshot_count(), 1);
        assert!(!frames.has_changed().unwrap());
        feed_output(
            b"unrelated output",
            &mut terminal,
            &session.shared,
            &mut outbox,
        )
        .unwrap();
        assert!(!completions.has_changed().unwrap());
        feed_output(
            b"\r\n\x1b]133;B\x07false\r\n\x1b]133;C\x07\x1b]133;D;1\x07",
            &mut terminal,
            &session.shared,
            &mut outbox,
        )
        .unwrap();
        let last = completions.borrow_and_update().clone().unwrap();
        assert_ne!(last.id, first);
        assert_eq!(last.exit_status, Some(1));
        let history = session.command_history();
        assert_eq!(history.len(), 2);
        assert_eq!(history[0].id, first);
        assert_eq!(history[1].id, last.id);
        session.disconnect();
        feed_output(
            b"\r\n\x1b]133;B\x07late\r\n\x1b]133;C\x07\x1b]133;D;0\x07",
            &mut terminal,
            &session.shared,
            &mut outbox,
        )
        .unwrap();
        assert!(!completions.has_changed().unwrap());
        assert_eq!(completions.borrow().as_ref().unwrap().id, last.id);
        assert!(Arc::ptr_eq(&history, &session.command_history()));
        assert_eq!(session.snapshot_count(), 1);
    }

    #[test]
    fn hidden_shell_state_tracks_prompt_and_directory_without_grid_snapshots() {
        let (session, mut terminal, _commands) = Session::create(80, 24, 10).unwrap();
        session.shared.transition(LifecycleEvent::Connected);
        session.set_visible(false);
        let mut outbox = Outbox::default();
        feed_output(
            b"\x1b]7;file://host/old\x07\x1b]133;B\x07\x1b[?2004h",
            &mut terminal,
            &session.shared,
            &mut outbox,
        )
        .unwrap();
        assert_eq!(session.current_directory().as_deref(), Some("/old"));
        assert!(session.can_insert_command());
        feed_output(
            b"cd /new\r\n\x1b]133;C\x07",
            &mut terminal,
            &session.shared,
            &mut outbox,
        )
        .unwrap();
        assert!(!session.can_insert_command());
        feed_output(
            b"\x1b]133;D;0\x07\x1b]7;file://host/new\x07\x1b]133;B\x07",
            &mut terminal,
            &session.shared,
            &mut outbox,
        )
        .unwrap();
        assert_eq!(session.command_history()[0].cwd.as_deref(), Some("/old"));
        assert_eq!(session.current_directory().as_deref(), Some("/new"));
        assert!(session.can_insert_command());
        assert_eq!(session.snapshot_count(), 1);
        assert!(session.snapshot().shell.cwd.is_none());

        for (sequence, alternate) in [(b"\x1b[?1049h", true), (b"\x1b[?1049l", false)] {
            feed_output(sequence, &mut terminal, &session.shared, &mut outbox).unwrap();
            assert_eq!(session.alternate_screen(), alternate);
            assert_eq!(session.snapshot_count(), 1);
        }

        session.disconnect();
        assert!(!session.can_insert_command());
        // The shutdown drain may still contain the final OSC directory update.
        terminal.feed(b"\x1b]7;file://host/final\x07");
        publish_shell_state(&terminal, &session.shared);
        assert_eq!(session.current_directory().as_deref(), Some("/final"));

        session.shared.evicted.store(true, Ordering::Release);
        *session.shared.shell_state.lock().unwrap() = super::super::state::ShellState::default();
        publish_shell_state(&terminal, &session.shared);
        assert!(session.current_directory().is_none());
    }

    #[test]
    fn focus_and_view_commands_do_not_count_as_terminal_output() {
        let (session, mut terminal, mut commands) = Session::create(80, 24, 10).unwrap();
        let mut outbox = Outbox::default();
        assert_eq!(session.output_revision(), 0);
        feed_output(b"ready", &mut terminal, &session.shared, &mut outbox).unwrap();
        assert_eq!(session.output_revision(), 1);
        let revision = session.revision();

        for focus_reporting in [false, true] {
            if focus_reporting {
                terminal.feed(b"\x1b[?1004h");
            }
            for focused in [false, true] {
                let write = command_effect(
                    ActorCommand::User(Command::Focus(focused)),
                    &mut terminal,
                    &session.shared,
                    true,
                );
                assert_eq!(write.is_some(), focus_reporting);
                assert_eq!(session.output_revision(), 1);
            }
        }
        for command in [
            Command::ClearSelection,
            Command::Scroll(1),
            Command::SetHighlight(false),
            Command::SetSelectionHighlight(false),
            Command::SetWordDelimiters("-".into()),
            Command::SetTheme(crate::config::Theme::default()),
            Command::Search {
                query: "ready".into(),
                case_sensitive: false,
            },
            Command::CancelSearch,
        ] {
            command_effect(
                ActorCommand::User(command),
                &mut terminal,
                &session.shared,
                true,
            );
            assert_eq!(session.output_revision(), 1);
        }
        session.resize(90, 26).unwrap();
        command_effect(
            commands.try_recv().unwrap(),
            &mut terminal,
            &session.shared,
            true,
        );
        apply_budget(&mut terminal, &session.shared);
        session.shared.transition(LifecycleEvent::Connected);
        publish_snapshot(&mut terminal, &session.shared);
        feed_output(b"", &mut terminal, &session.shared, &mut outbox).unwrap();
        assert_eq!(session.output_revision(), 1);
        assert_ne!(
            session.revision(),
            revision,
            "view and state updates must still wake the UI"
        );

        feed_output(
            b"\r\nnew output",
            &mut terminal,
            &session.shared,
            &mut outbox,
        )
        .unwrap();
        assert_eq!(session.output_revision(), 2);
    }

    #[test]
    fn snapshot_publication_wakes_subscribers_without_changing_data_revision() {
        let (session, mut terminal, mut commands) = Session::create(80, 24, 10).unwrap();
        let mut frames = session.subscribe_snapshots();
        let initial = frames.borrow_and_update().clone();
        terminal.feed(b"ready");
        let revision = session.revision();
        assert!(session.request_snapshot());
        assert!(!session.request_snapshot());
        assert!(commands.try_recv().is_err());
        publish_snapshot(&mut terminal, &session.shared);
        assert!(frames.has_changed().unwrap());
        assert!(!Arc::ptr_eq(&initial, &frames.borrow_and_update()));
        assert_eq!(session.revision(), revision);
        assert!(session.request_snapshot());
    }

    #[test]
    fn evicted_actor_cannot_republish_snapshot_or_clipboard() {
        let mut terminal = Terminal::new(80, 24, 10);
        let shared = Shared::new(&terminal);
        terminal.feed(b"retained old output");
        terminal.begin_selection(0, 0, SelectionKind::Line);
        shared.evicted.store(true, Ordering::Release);
        publish_snapshot(&mut terminal, &shared);
        let (reply, mut receipt) = tokio::sync::oneshot::channel();
        command_effect(
            ActorCommand::CopySelection {
                read: Terminal::selected_text,
                reply,
            },
            &mut terminal,
            &shared,
            false,
        );
        assert_eq!(shared.snapshot_count.load(Ordering::Acquire), 1);
        assert_eq!(shared.snapshot.borrow().version, 0);
        assert_eq!(
            receipt.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Closed)
        );
    }
    #[test]
    fn selection_copy_receipts_preserve_command_order_without_retaining_cancelled_results() {
        let (session, mut terminal, mut commands) =
            super::super::Session::create(10, 2, 0).unwrap();
        terminal.feed(b"first last");
        session
            .send(Command::BeginSelection {
                column: 0,
                row: 0,
                kind: SelectionKind::Word,
            })
            .unwrap();
        let mut first = session.copy_selection().unwrap();
        let mut search = session.selection_search_query().unwrap();
        session
            .send(Command::BeginSelection {
                column: 6,
                row: 0,
                kind: SelectionKind::Word,
            })
            .unwrap();
        let cancelled = session.copy_selection().unwrap();
        let mut last = session.copy_selection().unwrap();
        // Changing tabs only stops snapshots; explicit requests still complete.
        session.set_visible(false);
        drop(cancelled);
        while let Ok(command) = commands.try_recv() {
            command_effect(command, &mut terminal, &session.shared, false);
        }
        assert_eq!(first.try_recv().unwrap().as_deref(), Some("first"));
        assert_eq!(search.try_recv().unwrap().as_deref(), Some("first"));
        assert_eq!(last.try_recv().unwrap().as_deref(), Some("last"));
        assert!(matches!(
            commands.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
    }

    fn find_then_act(action: impl FnOnce(&mut Terminal) -> Command) -> Terminal {
        let (session, mut terminal, mut commands) = Session::create(24, 4, 40).unwrap();
        terminal.feed(b"hit\r\n\x1b]133;A\x07$ \x1b]133;B\x07build\r\n\x1b]133;C\x07");
        terminal.feed("line\r\n".repeat(12).as_bytes());
        terminal.feed(b"\x1b]133;D;0\x07");
        let action = action(&mut terminal);
        terminal.start_search("hit".into(), true);
        assert_eq!(terminal.search_step(1).matches, 1);
        session
            .send(Command::NextMatch { backwards: false })
            .unwrap();
        session.send(action).unwrap();
        while let Ok(command) = commands.try_recv() {
            command_effect(command, &mut terminal, &session.shared, true);
        }
        terminal
    }

    #[test]
    fn selecting_text_supersedes_a_queued_find_without_clearing_the_matches() {
        let mut terminal = find_then_act(|_| Command::BeginSelection {
            column: 0,
            row: 0,
            kind: SelectionKind::Word,
        });
        let search = terminal.search_step(100);
        assert!(search.complete);
        assert_eq!(terminal.snapshot().display_offset, 0);
        assert_eq!(terminal.selected_text().as_deref(), Some("line"));
        assert!(terminal.search_next(false));
        assert_eq!(terminal.search_status().current, Some(0));
    }

    #[test]
    fn returning_to_a_command_takes_priority_over_an_unfinished_find() {
        let mut terminal = find_then_act(|terminal| Command::RevealCommandBlock {
            id: terminal.snapshot().sticky_command.unwrap().id,
        });
        let offset = terminal.snapshot().display_offset;
        assert!(offset > 0);
        assert!(terminal.search_step(100).complete);
        assert_eq!(terminal.snapshot().display_offset, offset);
        assert!(terminal.search_next(false));
        assert!(terminal.snapshot().display_offset > offset);
    }

    #[test]
    fn only_effective_user_input_clears_the_selection_for_copy_and_find() {
        let (session, mut terminal, mut commands) = Session::create(20, 3, 0).unwrap();
        session.shared.transition(LifecycleEvent::Connected);
        terminal.feed(b"alpha beta\r\n");
        terminal.begin_selection(7, 0, SelectionKind::Word);
        terminal.feed(b"$ ");

        // A wheel event queued by a full-screen program no longer produces input.
        session.send(Command::AlternateScroll(-1)).unwrap();
        let mut before = session.copy_selection().unwrap();
        session.send(Command::Text("x".into())).unwrap();
        let mut after = session.copy_selection().unwrap();
        let mut query = session.selection_search_query().unwrap();

        let writes: Vec<_> = std::iter::from_fn(|| commands.try_recv().ok())
            .filter_map(|command| command_effect(command, &mut terminal, &session.shared, true))
            .collect();
        assert!(matches!(writes.as_slice(), [WriteCommand::UserInput(bytes)] if bytes == b"x"));
        assert_eq!(before.try_recv().unwrap().as_deref(), Some("beta"));
        assert_eq!(after.try_recv().unwrap(), None);
        assert_eq!(query.try_recv().unwrap(), None);
    }

    #[test]
    fn whole_history_paste_respects_the_byte_limit_without_truncating_explicit_copy() {
        let (session, mut terminal, mut commands) = Session::create(500, 200, 0).unwrap();
        let mut text = "x".repeat(crate::session::MAX_INPUT_BYTES - "好".len());
        text.push('好');
        terminal.feed(text.as_bytes());
        for oversized in [false, true] {
            if oversized {
                terminal.feed(b"x");
                text.push('x');
            }
            session.send(Command::SelectAll).unwrap();
            let mut paste = session.selection_for_paste().unwrap();
            let mut explicit = session.copy_selection().unwrap();
            while let Ok(command) = commands.try_recv() {
                command_effect(command, &mut terminal, &session.shared, false);
            }
            assert_eq!(
                paste.try_recv().unwrap().as_deref(),
                (!oversized).then_some(text.as_str())
            );
            assert_eq!(explicit.try_recv().unwrap().as_deref(), Some(text.as_str()));
        }
    }

    #[test]
    fn enclosed_selection_copies_without_writing_to_the_connected_shell() {
        let (session, mut terminal, mut commands) = Session::create_with_protection(
            40,
            3,
            16,
            crate::session::SessionProtection::Production,
        )
        .unwrap();
        session.shared.transition(LifecycleEvent::Connected);
        terminal.feed(b"\x1b[?1003h\x1b[?1006h[alpha beta] ()");
        session
            .send(Command::BeginSelection {
                column: 3,
                row: 0,
                kind: SelectionKind::Enclosed,
            })
            .unwrap();
        session
            .send(Command::UpdateSelection { column: 3, row: 0 })
            .unwrap();
        let mut selected = session.copy_selection().unwrap();
        session
            .send(Command::BeginSelection {
                column: 13,
                row: 0,
                kind: SelectionKind::Enclosed,
            })
            .unwrap();
        let mut empty = session.copy_selection().unwrap();
        while let Ok(command) = commands.try_recv() {
            assert!(command_effect(command, &mut terminal, &session.shared, true).is_none());
        }
        assert_eq!(selected.try_recv().unwrap().as_deref(), Some("alpha beta"));
        assert_eq!(empty.try_recv().unwrap(), None);
    }

    #[test]
    fn pointer_selection_and_shift_extension_are_ordered_local_actions_in_a_production_session() {
        use crate::terminal::{
            SelectionPoint as P,
            SelectionSide::{Left, Right},
        };
        let (session, mut terminal, mut commands) = Session::create_with_protection(
            24,
            4,
            16,
            crate::session::SessionProtection::Production,
        )
        .unwrap();
        session.shared.transition(LifecycleEvent::Connected);
        terminal.feed(b"\x1b[?1003h\x1b[?1006halpha beta");
        session
            .send(Command::BeginSelectionAt {
                position: P::new(0, 0, Left),
                kind: SelectionKind::Character,
                extend: false,
            })
            .unwrap();
        session
            .send(Command::UpdateSelectionAt(P::new(4, 0, Left)))
            .unwrap();
        let mut partial = session.copy_selection().unwrap();
        session
            .send(Command::BeginSelectionAt {
                position: P::new(9, 0, Right),
                kind: SelectionKind::Character,
                extend: true,
            })
            .unwrap();
        let mut extended = session.copy_selection().unwrap();
        session.send(Command::ClearSelection).unwrap();
        while let Ok(command) = commands.try_recv() {
            assert!(command_effect(command, &mut terminal, &session.shared, true).is_none());
        }
        assert_eq!(partial.try_recv().unwrap().as_deref(), Some("alph"));
        assert_eq!(extended.try_recv().unwrap().as_deref(), Some("alpha beta"));
        assert!(!terminal.snapshot().has_selection);
    }

    #[test]
    fn stale_alternate_scroll_is_acknowledged_without_writing_or_following_output() {
        let mut terminal = Terminal::new(20, 3, 20);
        terminal.feed(b"one\r\ntwo\r\nthree\r\nfour\r\nfive\r\n");
        terminal.feed(b"\x1b[?1049h");
        let command = ActorCommand::User(Command::AlternateScroll(-2));
        terminal.feed(b"\x1b[?1049l");
        terminal.scroll(2);
        let shared = Shared::new(&terminal);
        shared.transition(LifecycleEvent::Connected);
        shared.unacknowledged_inputs.store(1, Ordering::Release);

        assert!(command_effect(command, &mut terminal, &shared, true).is_none());
        assert_eq!(terminal.snapshot().display_offset, 2);
        assert_eq!(shared.unacknowledged_inputs.load(Ordering::Acquire), 0);
        assert_eq!(shared.current_state(), SessionState::Connected);
    }

    #[test]
    fn queued_input_after_disconnect_is_reported_without_replay_or_secret_text() {
        let mut terminal = Terminal::new(80, 24, 10);
        let shared = Shared::new(&terminal);
        shared.unacknowledged_inputs.store(1, Ordering::Release);
        let write = command_effect(
            ActorCommand::User(Command::Text("private-command-marker".into())),
            &mut terminal,
            &shared,
            false,
        );
        assert!(write.is_none());
        assert_eq!(shared.unacknowledged_inputs.load(Ordering::Acquire), 0);
        // A delayed EOF/exit notification must not clear the input-loss failure.
        shared.transition(LifecycleEvent::Closing);
        let SessionState::Failed { kind, message } = shared.current_state() else {
            panic!("input loss was hidden");
        };
        assert_eq!(kind, FailureKind::Write);
        assert!(message.contains(shared.input_loss_notice()));
        assert!(!message.contains("private-command-marker"));
        // A later reaper error still reports that the accepted input was not confirmed.
        shared.transition(LifecycleEvent::failed(
            FailureKind::Process,
            "process cleanup failed",
        ));
        shared.transition(LifecycleEvent::Closing);
        let SessionState::Failed { kind, message } = shared.current_state() else {
            panic!("cleanup hid input loss");
        };
        assert_eq!(kind, FailureKind::Process);
        assert_eq!(message.matches(shared.input_loss_notice()).count(), 1);
    }
    #[test]
    fn input_loss_reuses_its_first_notice_without_global_language_changes() {
        let terminal = Terminal::new(80, 24, 10);
        let shared = Shared::new(&terminal);
        // Model a notice captured in an earlier locale without mutating global language.
        let first_notice = "input loss in the first locale";
        shared.input_loss_message.set(first_notice).unwrap();
        shared.transition(LifecycleEvent::failed(FailureKind::Write, first_notice));
        shared.report_input_loss();
        let SessionState::Failed { message, .. } = shared.current_state() else {
            panic!("input loss was hidden");
        };
        assert_eq!(message, first_notice);
        shared.transition(LifecycleEvent::failed(FailureKind::Process, message));
        let SessionState::Failed { message, .. } = shared.current_state() else {
            panic!("input loss was hidden");
        };
        assert_eq!(message, first_notice);
    }
}
