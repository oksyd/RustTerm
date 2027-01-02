//! Workspace lifecycle shared by terminal, database and remote desktop panes. Data operations
//! remain on their concrete views rather than pretending every connection is a PTY.
mod commands;
mod pending;
pub(super) use commands::{LayoutActions, PaneCommand};
pub(super) use pending::{PendingSession, PendingState};

use super::{
    database_view::DatabaseView, elasticsearch_view::ElasticsearchView, layout::Axis,
    pve_console::PveConsoleView, pve_view::PveView, rdp_view::RdpView, redis_view::RedisView,
    terminal_view::TerminalView,
};
use gpui::{AnyElement, App, Entity, FocusHandle, IntoElement};
use rustterm::config::{Connection, Settings};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionTool {
    Files,
    Commands,
    Resources,
    Ports,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RetryProgress {
    Waiting { attempt: u32, seconds: u64 },
    Queued,
    LoadingCredentials,
    Connecting { attempt: u32 },
    Stopped,
    TargetChanged,
}

impl RetryProgress {
    pub(super) fn in_flight(self) -> bool {
        matches!(self, Self::LoadingCredentials | Self::Connecting { .. })
    }

    pub(super) fn can_stop(self) -> bool {
        !matches!(self, Self::Stopped | Self::TargetChanged)
    }

    pub(super) fn label(self) -> String {
        use rustterm::i18n::{messages as i18n_key, tr};
        match self {
            RetryProgress::Waiting { attempt, seconds } => rustterm::trf!(
                i18n_key::WORKSPACE_RETRY_COUNTDOWN,
                attempt = attempt,
                seconds = seconds
            ),
            RetryProgress::Queued => tr(i18n_key::WORKSPACE_RETRY_QUEUED).into(),
            RetryProgress::LoadingCredentials => tr(i18n_key::WORKSPACE_RETRY_CREDENTIALS).into(),
            RetryProgress::Connecting { attempt } => {
                rustterm::trf!(i18n_key::WORKSPACE_RETRY_CONNECTING, attempt = attempt)
            }
            RetryProgress::Stopped => tr(i18n_key::WORKSPACE_RETRY_STOPPED).into(),
            RetryProgress::TargetChanged => tr(i18n_key::WORKSPACE_PREVIOUS_TARGET).into(),
        }
    }
}

/// A link into a live session, without keeping command text or output alive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CommandCompletion {
    pub pane: usize,
    pub run: rustterm::config::Uuid,
    pub command: u64,
    pub seconds: u64,
    pub exit_status: Option<i32>,
}

#[derive(Clone, Debug)]
pub enum PaneEvent {
    Focused(usize),
    DisconnectTerminal(usize),
    Reconnect(usize),
    ReviewConnection(usize),
    StopReconnect(usize),
    DismissReconnect(usize),
    ReconnectPlainShell {
        index: usize,
        run: rustterm::config::Uuid,
    },
    Close(usize),
    NewTab,
    Split(Axis),
    NextPane,
    Tool(SessionTool),
    Zoom,
    MinimizeWindow,
    SwitchDesktop {
        from: gpui::EntityId,
        to: gpui::EntityId,
        lock_epoch: u64,
    },
    Activity,
    /// The shell, service client or first desktop frame is available to the user.
    ConnectionReady,
    TransferChanged,
    CommandFinished(CommandCompletion),
    DirectoryChanged(usize),
    RevealRemotePath {
        index: usize,
        run: rustterm::config::Uuid,
        path: String,
    },
    RdpViewChanged {
        index: usize,
        view: rustterm::config::RdpViewState,
    },
    RdpToolbarMoved,
    RdpCertificateTrusted {
        index: usize,
        fingerprint: String,
    },
    PveCertificateTrusted {
        index: usize,
        fingerprint: String,
    },
    PveConsole {
        index: usize,
        vm_id: u32,
    },
    PveLink {
        index: usize,
        vm_id: u32,
        profile: Option<rustterm::config::Uuid>,
    },
    PveOpenLinked {
        index: usize,
        vm_id: u32,
    },
    DatabaseChanged {
        index: usize,
        database: String,
    },
}

impl PaneEvent {
    pub(super) fn connection_result(ready: bool) -> Self {
        if ready {
            Self::ConnectionReady
        } else {
            Self::Activity
        }
    }
}

pub enum Pane {
    Pending(Entity<PendingSession>),
    Pve(Entity<PveView>),
    PveConsole(Entity<PveConsoleView>),
    Terminal(Entity<TerminalView>),
    Redis(Entity<RedisView>),
    Elasticsearch(Entity<ElasticsearchView>),
    Database(Entity<DatabaseView>),
    Rdp(Entity<RdpView>),
}

pub(super) fn header(id: usize, split: bool) -> gpui::Div {
    use gpui::prelude::*;
    super::ui::panel_header().when(split, |bar| bar.child(super::workspace::pane_grip(id)))
}

impl Pane {
    pub(in crate::app) fn leave_window(&self, window: &mut gpui::Window, cx: &mut App) {
        match self {
            Self::PveConsole(view) => view.update(cx, |view, _| view.leave_window(window)),
            Self::Rdp(view) => view.update(cx, |view, cx| view.leave_window(window, cx)),
            Self::Terminal(view) => view.update(cx, |view, _| view.leave_window()),
            _ => {}
        }
    }

    pub(in crate::app) fn rehost(
        &self,
        state: &super::interaction::WindowState,
        window: &mut gpui::Window,
        cx: &mut App,
    ) {
        match self {
            Self::Pending(_) => {}
            Self::Pve(view) => view.update(cx, |view, cx| view.rehost(state, window, cx)),
            Self::PveConsole(view) => view.update(cx, |view, cx| view.rehost(state, window, cx)),
            Self::Terminal(view) => view.update(cx, |view, cx| view.rehost(state, window, cx)),
            Self::Redis(view) => view.update(cx, |view, cx| view.rehost(state, window, cx)),
            Self::Elasticsearch(view) => view.update(cx, |view, cx| view.rehost(state, window, cx)),
            Self::Database(view) => view.update(cx, |view, cx| view.rehost(state, window, cx)),
            Self::Rdp(view) => view.update(cx, |view, cx| view.rehost(state, window, cx)),
        }
    }

    pub fn set_split_chrome(&self, visible: bool, cx: &mut App) {
        match self {
            Self::Pve(view) => view.update(cx, |view, cx| view.set_pane_close_visible(visible, cx)),
            Self::Pending(view) => view.update(cx, |view, cx| {
                if view.split != visible {
                    view.split = visible;
                    cx.notify();
                }
            }),
            Self::PveConsole(view) => view.update(cx, |view, cx| {
                if view.split != visible {
                    view.split = visible;
                    cx.notify();
                }
            }),
            Self::Terminal(_) => {}
            Self::Redis(view) => {
                view.update(cx, |view, cx| view.set_pane_close_visible(visible, cx));
            }
            Self::Elasticsearch(view) => {
                view.update(cx, |view, cx| view.set_pane_close_visible(visible, cx));
            }
            Self::Database(view) => {
                view.update(cx, |view, cx| view.set_pane_close_visible(visible, cx));
            }
            Self::Rdp(view) => {
                view.update(cx, |view, cx| view.set_pane_close_visible(visible, cx));
            }
        }
    }

    pub fn element(&self, size: (f32, f32), failure_card: bool, cx: &mut App) -> AnyElement {
        match self {
            Self::Pending(view) => view.clone().into_any_element(),
            Self::Pve(view) => {
                view.update(cx, |view, cx| {
                    view.failure_card_visible = failure_card;
                    view.set_layout_width(size.0, cx);
                });
                view.clone().into_any_element()
            }
            Self::PveConsole(view) => view.clone().into_any_element(),
            Self::Terminal(view) => {
                if view.read(cx).failure_card_visible != failure_card {
                    view.update(cx, |view, cx| {
                        view.failure_card_visible = failure_card;
                        cx.notify();
                    });
                }
                view.clone().into_any_element()
            }
            Self::Rdp(view) => {
                view.update(cx, |view, cx| view.set_layout_size(size, cx));
                view.clone().into_any_element()
            }
            Self::Redis(view) => {
                view.update(cx, |view, cx| {
                    view.failure_card_visible = failure_card;
                    view.set_layout_size(size, cx);
                });
                view.clone().into_any_element()
            }
            Self::Elasticsearch(view) => {
                view.update(cx, |view, cx| {
                    view.failure_card_visible = failure_card;
                    view.set_layout_size(size, cx);
                });
                view.clone().into_any_element()
            }
            Self::Database(view) => {
                view.update(cx, |view, cx| {
                    view.failure_card_visible = failure_card;
                    view.set_layout_size(size, cx);
                });
                view.clone().into_any_element()
            }
        }
    }

    pub fn focus_handle<'a>(&'a self, cx: &'a App) -> &'a FocusHandle {
        match self {
            Self::Pending(view) => &view.read(cx).focus,
            Self::Pve(view) => view.read(cx).focus_handle(),
            Self::PveConsole(view) => view.read(cx).focus_handle(),
            Self::Terminal(view) => view.read(cx).focus_handle(),
            Self::Redis(view) => view.read(cx).focus_handle(),
            Self::Elasticsearch(view) => view.read(cx).focus_handle(),
            Self::Database(view) => view.read(cx).focus_handle(),
            Self::Rdp(view) => view.read(cx).focus_handle(),
        }
    }

    pub fn can_search(&self) -> bool {
        !matches!(self, Self::Pending(_) | Self::Rdp(_) | Self::PveConsole(_))
    }

    pub fn open_search(&self, window: &mut gpui::Window, cx: &mut App) {
        match self {
            Self::Terminal(pane) => pane.update(cx, |p, cx| p.open_search(window, cx)),
            Self::Pve(pane) => pane.update(cx, |p, cx| p.focus_filter(window, cx)),
            Self::Elasticsearch(pane) => pane.update(cx, |p, cx| p.focus_filter(window, cx)),
            Self::Redis(pane) => pane.update(cx, |p, cx| p.open_search(window, cx)),
            Self::Database(pane) => pane.update(cx, |p, cx| p.open_search(window, cx)),
            Self::Pending(_) | Self::Rdp(_) | Self::PveConsole(_) => {}
        }
    }

    pub(super) fn connection_failed(&self, cx: &App) -> bool {
        match self {
            Self::Pending(_) | Self::PveConsole(_) => false,
            Self::Terminal(view) => view.read(cx).connection_failed(),
            Self::Redis(view) => view.read(cx).connection_failed(),
            Self::Database(view) => view.read(cx).connection_failed(),
            Self::Elasticsearch(view) => view.read(cx).connection_failed(),
            Self::Pve(view) => view.read(cx).connection_failed(),
            Self::Rdp(view) => view.read(cx).connection_failed(),
        }
    }

    pub(super) fn is_connecting(&self, cx: &App) -> bool {
        match self {
            Self::Pending(view) => view.read(cx).scheduled(),
            Self::Terminal(view) => view.read(cx).is_connecting(),
            Self::Redis(view) => view.read(cx).is_connecting(),
            Self::Database(view) => view.read(cx).is_connecting(),
            Self::Elasticsearch(view) => view.read(cx).is_connecting(),
            Self::Pve(view) => view.read(cx).is_connecting(),
            Self::Rdp(view) => view.read(cx).is_connecting(),
            Self::PveConsole(_) => false,
        }
    }

    pub fn is_running(&self, cx: &App) -> bool {
        match self {
            Self::Pending(_) => false,
            Self::Pve(view) => view.read(cx).is_running(),
            Self::PveConsole(view) => view.read(cx).is_running(),
            Self::Terminal(view) => view.read(cx).is_running(),
            Self::Redis(view) => view.read(cx).is_running(),
            Self::Elasticsearch(view) => view.read(cx).is_running(),
            Self::Database(view) => view.read(cx).is_running(),
            Self::Rdp(view) => view.read(cx).is_running(),
        }
    }

    pub fn has_unread(&self, cx: &App) -> bool {
        match self {
            Self::Pending(_) | Self::Pve(_) | Self::PveConsole(_) => false,
            Self::Terminal(view) => view.read(cx).has_unread(),
            Self::Redis(view) => view.read(cx).has_unread(),
            Self::Elasticsearch(view) => view.read(cx).has_unread(),
            Self::Database(view) => view.read(cx).has_unread(),
            Self::Rdp(view) => view.read(cx).has_unread(),
        }
    }

    pub fn has_unsaved_changes(&self, cx: &App) -> bool {
        match self {
            Self::Redis(view) => view.read(cx).has_unsaved_changes(),
            Self::Elasticsearch(view) => view.read(cx).has_unsaved_changes(cx),
            Self::Database(view) => view.read(cx).has_unsaved_changes(),
            _ => false,
        }
    }

    pub fn status_text(&self, cx: &App) -> String {
        match self {
            Self::Pending(view) => view.read(cx).label().to_owned(),
            Self::Pve(view) => view.read(cx).status_text(),
            Self::PveConsole(view) => view.read(cx).status_text(),
            Self::Terminal(view) => view.read(cx).status_text(),
            Self::Redis(view) => view.read(cx).status_text(),
            Self::Elasticsearch(view) => view.read(cx).status_text(),
            Self::Database(view) => view.read(cx).status_text(),
            Self::Rdp(view) => view.read(cx).status_text(),
        }
    }

    /// Connection lists describe the endpoint, independent of the visible terminal buffer.
    pub fn connection_status_text(&self, cx: &App) -> String {
        match self {
            Self::Terminal(view) => view.read(cx).connection_status_text(),
            _ => self.status_text(cx),
        }
    }

    pub fn status_color(&self, cx: &App) -> u32 {
        match self {
            Self::Pending(_) => super::ui::colors().muted,
            Self::Pve(_) | Self::PveConsole(_) => {
                if self.is_running(cx) {
                    super::ui::colors().success
                } else {
                    super::ui::colors().muted
                }
            }
            Self::Terminal(view) => view.read(cx).status_color(),
            Self::Redis(view) => view.read(cx).status_color(),
            Self::Elasticsearch(view) => view.read(cx).status_color(),
            Self::Database(view) => view.read(cx).status_color(),
            Self::Rdp(view) => view.read(cx).status_color(),
        }
    }

    pub fn status_details(&self, cx: &App) -> String {
        match self {
            Self::Pending(_) | Self::Pve(_) | Self::PveConsole(_) => self.status_text(cx),
            Self::Terminal(view) => view.read(cx).status_details(),
            Self::Redis(view) => view.read(cx).status_details(),
            Self::Elasticsearch(view) => view.read(cx).status_details(),
            Self::Database(view) => view.read(cx).status_details(),
            Self::Rdp(view) => view.read(cx).status_details(),
        }
    }

    pub fn diagnostic_state(&self, cx: &App) -> &'static str {
        match self {
            Self::Pending(_) => "pending",
            Self::Pve(_) | Self::PveConsole(_) => {
                if self.is_running(cx) {
                    "connected"
                } else {
                    "inactive"
                }
            }
            Self::Terminal(view) => view.read(cx).diagnostic_state(),
            Self::Redis(view) => view.read(cx).diagnostic_state(),
            Self::Elasticsearch(view) => view.read(cx).diagnostic_state(),
            Self::Database(view) => view.read(cx).diagnostic_state(),
            Self::Rdp(view) => view.read(cx).diagnostic_state(),
        }
    }

    pub fn input_composing(&self, cx: &App) -> bool {
        match self {
            Self::Pve(view) => view.read(cx).input_composing(cx),
            Self::Pending(_) | Self::PveConsole(_) => false,
            Self::Terminal(view) => view.read(cx).input_composing(cx),
            Self::Redis(view) => view.read(cx).input_composing(cx),
            Self::Elasticsearch(view) => view.read(cx).input_composing(cx),
            Self::Database(view) => view.read(cx).input_composing(cx),
            Self::Rdp(view) => view.read(cx).input_composing(cx),
        }
    }

    const PVE_MINIMUM_SIZE: (f32, f32) = (400., 240.);

    pub(super) fn initial_minimum_size(connection: &Connection, settings: &Settings) -> (f32, f32) {
        match connection {
            Connection::Ssh(_) => TerminalView::initial_minimum_size(true, settings),
            Connection::Local(_) | Connection::Telnet(_) => {
                TerminalView::initial_minimum_size(false, settings)
            }
            Connection::Redis(_) => RedisView::MINIMUM_SIZE,
            Connection::Elasticsearch(_) => ElasticsearchView::MINIMUM_SIZE,
            Connection::Pve(_) => Self::PVE_MINIMUM_SIZE,
            Connection::Mysql(_)
            | Connection::ClickHouse(_)
            | Connection::Postgres(_)
            | Connection::Sqlite(_) => DatabaseView::MINIMUM_SIZE,
            Connection::Rdp(_) => RdpView::MINIMUM_SIZE,
        }
    }

    pub fn minimum_size(&self, cx: &App) -> (f32, f32) {
        match self {
            Self::Pending(_) => (200., 120.),
            Self::Pve(_) | Self::PveConsole(_) => Self::PVE_MINIMUM_SIZE,
            Self::Terminal(view) => view.read(cx).minimum_size(),
            Self::Redis(_) => RedisView::MINIMUM_SIZE,
            Self::Elasticsearch(_) => ElasticsearchView::MINIMUM_SIZE,
            Self::Database(_) => DatabaseView::MINIMUM_SIZE,
            Self::Rdp(_) => RdpView::MINIMUM_SIZE,
        }
    }

    /// Reserve enough width to show the database browser before spending space
    /// on the global connection library. A narrower pane remains usable.
    pub fn preferred_size(&self, cx: &App) -> (f32, f32) {
        let minimum = self.minimum_size(cx);
        match self {
            Self::Pve(_) | Self::PveConsole(_) => (720., minimum.1),
            Self::Redis(_) => (super::redis_view::BROWSER_MIN_WIDTH, minimum.1),
            Self::Elasticsearch(_) => (760., minimum.1),
            Self::Database(_) => (super::database_view::BROWSER_MIN_WIDTH, minimum.1),
            Self::Pending(_) | Self::Terminal(_) | Self::Rdp(_) => minimum,
        }
    }

    pub fn set_visible(&self, visible: bool, cx: &mut App) {
        match self {
            Self::Pending(_) => {}
            Self::Pve(view) => view.update(cx, |view, cx| view.set_visible(visible, cx)),
            Self::PveConsole(view) => view.update(cx, |view, cx| view.set_visible(visible, cx)),
            Self::Terminal(view) => view.update(cx, |view, cx| view.set_visible(visible, cx)),
            Self::Redis(view) => view.update(cx, |view, cx| view.set_visible(visible, cx)),
            Self::Elasticsearch(view) => view.update(cx, |view, cx| view.set_visible(visible, cx)),
            Self::Database(view) => view.update(cx, |view, cx| view.set_visible(visible, cx)),
            Self::Rdp(view) => view.update(cx, |view, cx| view.set_visible(visible, cx)),
        }
    }

    pub fn set_locked(&self, locked: bool, cx: &mut App) {
        if let Self::PveConsole(view) = self {
            view.update(cx, |view, cx| view.set_locked(locked, cx));
        }
        if let Self::Rdp(view) = self {
            view.update(cx, |view, cx| view.set_locked(locked, cx));
        }
    }

    pub fn apply_settings(&self, settings: &Settings, cx: &mut App) {
        match self {
            Self::Pending(_) | Self::Pve(_) | Self::PveConsole(_) => {}
            Self::Terminal(view) => view.update(cx, |view, cx| view.apply_settings(settings, cx)),
            Self::Redis(view) => view.update(cx, |view, cx| view.apply_settings(settings, cx)),
            Self::Elasticsearch(view) => {
                view.update(cx, |view, cx| view.apply_settings(settings, cx))
            }
            Self::Database(view) => view.update(cx, |view, cx| view.apply_settings(settings, cx)),
            Self::Rdp(view) => view.update(cx, |view, cx| view.apply_settings(settings, cx)),
        }
    }

    pub fn close(&self, cx: &mut App) {
        match self {
            Self::Pending(view) => PendingSession::transition(view, PendingState::Stopped, cx),
            Self::Pve(view) => view.update(cx, |view, cx| view.close(cx)),
            Self::PveConsole(view) => view.update(cx, |view, cx| view.close(cx)),
            Self::Terminal(view) => view.update(cx, |view, cx| view.close(cx)),
            Self::Redis(view) => view.update(cx, |view, cx| view.close(cx)),
            Self::Elasticsearch(view) => view.update(cx, |view, cx| view.close(cx)),
            Self::Database(view) => view.update(cx, |view, cx| view.close(cx)),
            Self::Rdp(view) => view.update(cx, |view, cx| view.close(cx)),
        }
    }
}
