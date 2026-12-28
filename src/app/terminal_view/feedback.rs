use rustterm::{
    i18n::{Message, messages as key, tr},
    terminal::Snapshot,
};

const INSERT_BLOCKED: &str = key::TERMINAL_INSERT_REQUIRES_A_SINGLE_LINE_COMMAND_AND_AN_IDLE_SHELL;
const COMMAND_UNAVAILABLE: &str =
    key::TERMINAL_NO_RETAINED_COMMAND_LOCATION_IS_AVAILABLE_CAPTURED_OUTPUT_CAN_STILL;
const VIEWPORT_EVICTED: &str =
    key::TERMINAL_THE_VIEW_POSITION_WAS_EVICTED_SHOWING_THE_EARLIEST_RETAINED_CONTENT;
const SELECTION_INVALIDATED: &str =
    key::TERMINAL_THE_SELECTED_CONTENT_CHANGED_SELECTION_WAS_CANCELLED;

#[derive(PartialEq, Eq)]
pub(super) struct Warning {
    pub(super) key: &'static str,
    revision: u64,
}

// An error is a discrete operation. Snapshot warnings persist across frames
// until their condition clears, independently of other messages in the header.
#[derive(Default)]
pub(super) struct Notices {
    pub(super) revision: u64,
    error: Option<Message>,
    error_dismissed: bool,
    dismissed_warnings: Vec<Warning>,
}

impl Notices {
    pub(super) fn new(error: Option<Message>) -> Self {
        Self {
            error,
            ..Self::default()
        }
    }

    pub(super) fn error(&self) -> Option<&Message> {
        self.error.as_ref()
    }

    pub(super) fn active_error(&self) -> Option<&Message> {
        self.error().filter(|_| !self.error_dismissed)
    }

    fn changed(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }

    pub(super) fn report(&mut self, error: Message) {
        self.changed();
        self.error = Some(error);
        self.error_dismissed = false;
    }

    pub(super) fn clear_error(&mut self) -> bool {
        let cleared = self.error.take().is_some();
        if cleared {
            self.changed();
        }
        cleared
    }

    pub(super) fn dismiss(&mut self, snapshot: Option<&Snapshot>) {
        self.error_dismissed = self.error.is_some();
        self.dismissed_warnings = warnings(snapshot).collect();
    }

    pub(super) fn update_warnings(
        &mut self,
        previous: Option<&Snapshot>,
        snapshot: Option<&Snapshot>,
    ) {
        // An ordinary output frame must not cancel a press on the same warning.
        if snapshot.is_some() && warnings(previous).eq(warnings(snapshot)) {
            return;
        }
        self.changed();
        self.dismissed_warnings
            .retain(|old| warnings(snapshot).any(|active| &active == old));
    }

    pub(super) fn header(&self, snapshot: Option<&Snapshot>, show_error: bool) -> Option<String> {
        let mut notes = Vec::new();
        if show_error && let Some(error) = self.active_error() {
            notes.push(error.render());
        }
        notes.extend(
            warnings(snapshot)
                .filter(|warning| !self.dismissed_warnings.contains(warning))
                .map(|warning| tr(warning.key).to_owned()),
        );
        (!notes.is_empty()).then(|| notes.join(" · "))
    }
}

pub(super) fn warnings(snapshot: Option<&Snapshot>) -> impl Iterator<Item = Warning> {
    snapshot
        .into_iter()
        .flat_map(|s| {
            [
                (s.shell.command_insert_blocked, INSERT_BLOCKED),
                (s.shell.command_unavailable, COMMAND_UNAVAILABLE),
                (s.viewport_evicted.then_some(0), VIEWPORT_EVICTED),
                (s.selection_invalidated.then_some(0), SELECTION_INVALIDATED),
            ]
        })
        .filter_map(|(revision, key)| revision.map(|revision| Warning { key, revision }))
}
