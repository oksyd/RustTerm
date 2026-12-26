//! Dedicated terminal canvas: GPUI entities are panes, never individual cells.
//! The actor supplies an immutable visible snapshot; paint never locks the grid.

mod activity;
mod chrome;
mod clipboard;
mod colors;
mod completion;
mod context_menu;
pub(super) use context_menu::Action as TerminalAction;
mod feedback;
mod folding;
mod input;
mod lifecycle;
mod links;
mod paint;
mod paste_preview;
mod render;
mod search;
mod shell;
mod snapshot;
#[cfg(test)]
mod test_support;
#[cfg(test)]
pub(super) use test_support::ready_terminal_pair;
mod transfer;
pub use render::TerminalHeader;
#[cfg(test)]
pub(crate) use transfer::interaction_tests::upload_request;

use crate::app::{
    interaction::WindowState,
    pane::{PaneEvent, SessionTool},
    resize::ResizeScheduler,
    text_input::TextInput,
};
use gpui::{
    App, Bounds, Context, Entity, EventEmitter, FocusHandle, Font, Pixels, Point, ScrollHandle,
    Subscription, Task,
};
use rustterm::config::{Connection, Profile, Settings};
use rustterm::session::{ResizeReceipt, Session, ZmodemStatus};
use rustterm::terminal::Snapshot;
use std::{ops::Range, sync::Arc};

const PADDING: f32 = 8.;
const MAX_RETAINED_RUNS: usize = 8;

#[derive(Clone, Copy, PartialEq, Eq)]
enum TerminalKind {
    Local,
    Ssh,
    Telnet,
}

// Retain just the connection outcome once the history budget reclaims its grid.
struct EvictedConnection {
    id: rustterm::config::Uuid,
    state: rustterm::session::SessionState,
    production: bool,
}

pub struct TerminalView {
    runs: Vec<Session>,
    evicted_connection: Option<Box<EvictedConnection>>,
    viewed_run: usize,
    awaiting_reconnect: bool,
    retry_progress: Option<crate::app::pane::RetryProgress>,
    generation: usize,
    settings: Settings,
    unread: bool,
    output_activity: activity::OutputActivity,
    observed_view_revision: u64,
    observed_insert_ready: bool,
    observed_alternate_screen: bool,
    observed_directory: Option<(rustterm::config::Uuid, String)>,
    sftp_follow_override: Option<bool>,
    trust_prompt: Option<rustterm::config::Uuid>,
    zmodem_prompt: Option<(rustterm::config::Uuid, u64)>,
    zmodem: Option<(rustterm::config::Uuid, ZmodemStatus)>,
    transfer_feedback: transfer::TransferFeedback,
    window_state: WindowState,
    selection_drag: Option<input::SelectionDrag>,
    selection_pointer: Option<Point<Pixels>>,
    search_input: Entity<TextInput>,
    search_seed: search::Seed,
    search_origin: Option<search::Origin>,
    search_case: bool,
    search_scope: search::Scope,
    show_final_alternate: bool,
    _search_subscription: Subscription,
    snapshot: Option<Arc<Snapshot>>,
    snapshot_task: Option<Task<()>>,
    gutter_cache: paint::GutterCache<gpui::ShapedLine>,
    row_cache: paint::cache::RowCache<paint::cache::PaintedRow>,
    command_task: Option<Task<()>>,
    focus: FocusHandle,
    menu_focus: FocusHandle,
    menu: Option<chrome::TerminalMenu>,
    local_keys_down: std::collections::BTreeSet<String>,
    selected_pane_action: chrome::PaneMenuAction,
    layout_actions: crate::app::pane::LayoutActions,
    context_menu_index: usize,
    menu_scroll: ScrollHandle,
    index: usize,
    shell: String,
    display_name: String,
    configured_production: bool,
    target: Option<String>,
    local_shell: Option<String>,
    kind: TerminalKind,
    active_tool: Option<SessionTool>,
    header_external: bool,
    compact_header: bool,
    external_header: Option<Entity<TerminalHeader>>,
    manually_disconnected: bool,
    previous_directory: Option<String>,
    font: Font,
    metrics_font_size: Option<f32>,
    font_size: f32,
    cell_width: Pixels,
    line_height: Pixels,
    bounds: Option<Bounds<Pixels>>,
    header_bounds: Option<Bounds<Pixels>>,
    menu_button: Option<gpui::Bounds<gpui::Pixels>>,
    resize: ResizeScheduler,
    resize_receipt: Option<ResizeReceipt>,
    requested_revision: u64,
    state: String,
    notices: feedback::Notices,
    visible: bool,
    surface_visible: bool,
    preedit: String,
    preedit_selection: Range<usize>,
    hovered_link: Option<rustterm::terminal::TerminalLink>,
    link_press: Option<links::LinkPress>,
    paste_preview: Option<paste_preview::PastePreview>,
    pending_paste: Option<Task<()>>,
    copy_task: Option<Task<()>>,
    primary_copy_task: Option<Task<()>>,
    mouse_button: Option<u8>,
    last_mouse: (u16, u16),
    wheel: input::WheelState,
    frame_motion: input::FrameMotion,
    poll_wake: Arc<tokio::sync::Notify>,
    host: lifecycle::WindowBindings,
}

impl TerminalView {
    /// An older archive can remain visible after the newest run has been evicted.
    fn current_run(&self) -> Option<&Session> {
        self.runs
            .last()
            .filter(|_| self.evicted_connection.is_none())
    }

    pub fn production_protected(&self) -> bool {
        if let Some(connection) = &self.evicted_connection {
            return connection.production;
        }
        self.current_run()
            .is_some_and(|run| run.protection().is_production())
    }

    pub fn protection_pending(&self) -> bool {
        self.kind == TerminalKind::Ssh
            && (self.evicted_connection.is_some() || !self.runs.is_empty())
            && self.production_protected() != self.configured_production
    }

    pub fn set_configured_production(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.configured_production != enabled {
            self.configured_production = enabled;
            cx.notify();
        }
    }

    pub(super) fn is_ssh(&self) -> bool {
        self.kind == TerminalKind::Ssh
    }

    pub(super) fn set_retry_progress(
        &mut self,
        progress: Option<crate::app::pane::RetryProgress>,
        cx: &mut Context<Self>,
    ) {
        if self.retry_progress != progress {
            self.retry_progress = progress;
            cx.notify();
        }
    }

    pub fn set_active_tool(&mut self, tool: Option<SessionTool>, cx: &mut Context<Self>) {
        if self.active_tool != tool {
            self.active_tool = tool;
            cx.notify();
        }
    }

    pub(super) fn set_layout_actions(
        &mut self,
        actions: crate::app::pane::LayoutActions,
        cx: &mut Context<Self>,
    ) {
        if self.layout_actions != actions {
            self.layout_actions = actions;
            if self.menu.is_some() {
                cx.notify();
            }
        }
    }

    pub fn set_header_external(&mut self, external: bool, cx: &mut Context<Self>) {
        if self.header_external != external {
            self.header_external = external;
            cx.notify();
        }
    }

    pub fn focus_handle(&self) -> &FocusHandle {
        &self.focus
    }

    pub fn display_name(&self) -> &str {
        &self.display_name
    }

    pub(super) fn endpoint(&self) -> &str {
        self.target.as_deref().unwrap_or(&self.display_name)
    }

    /// Use the live pane's identity, including its instance name and the endpoint it opened.
    pub(super) fn operation_target(&self) -> String {
        let name = crate::app::ui::display_name(&self.display_name);
        match &self.target {
            Some(address) => format!("{name} · {}", crate::app::ui::escaped_name(address)),
            None => name,
        }
    }

    pub(super) fn operation_detail(&self, detail: &str) -> String {
        format!("{}\n\n{detail}", self.operation_target())
    }

    pub fn resource_session(&self) -> Option<&Session> {
        (self.kind == TerminalKind::Ssh && self.viewed_run + 1 == self.runs.len())
            .then(|| self.current_run())
            .flatten()
    }

    pub fn has_unread(&self) -> bool {
        self.unread
    }

    pub fn set_title(&mut self, title: String, cx: &mut Context<Self>) {
        if self.shell != title {
            self.shell = title.clone();
            self.display_name = title;
            cx.notify();
        }
    }

    /// Connection metadata belongs to the pane chrome, never to terminal output.
    pub fn set_profile(&mut self, profile: &Profile, cx: &mut Context<Self>) {
        self.display_name = profile.name.clone();
        match &profile.connection {
            Connection::Ssh(ssh) => {
                self.configured_production = ssh.production_protection;
                self.kind = TerminalKind::Ssh;
                let host = if ssh.host.contains(':') && !ssh.host.starts_with('[') {
                    format!("[{}]", ssh.host)
                } else {
                    ssh.host.clone()
                };
                self.target = Some(if ssh.port == 22 {
                    format!("{}@{host}", ssh.username)
                } else {
                    format!("{}@{host}:{}", ssh.username, ssh.port)
                });
                self.local_shell = None;
                self.shell = format!(
                    "{} · {}@{}:{}",
                    profile.name, ssh.username, ssh.host, ssh.port
                );
            }
            Connection::Telnet(telnet) => {
                self.kind = TerminalKind::Telnet;
                let host = if telnet.host.contains(':') && !telnet.host.starts_with('[') {
                    format!("[{}]", telnet.host)
                } else {
                    telnet.host.clone()
                };
                self.target = Some(format!("{host}:{}", telnet.port));
                self.local_shell = None;
                self.shell = format!("{} · {host}:{}", profile.name, telnet.port);
            }
            Connection::Local(local) => {
                self.kind = TerminalKind::Local;
                self.target = local.cwd.as_ref().map(|path| path.display().to_string());
                self.local_shell = Some(local.shell.clone());
                self.shell = profile.name.clone();
            }
            Connection::Pve(_)
            | Connection::Elasticsearch(_)
            | Connection::Redis(_)
            | Connection::Rdp(_)
            | Connection::Mysql(_)
            | Connection::Postgres(_)
            | Connection::ClickHouse(_)
            | Connection::Sqlite(_) => return,
        }
        cx.notify();
    }

    pub fn composing(&self) -> bool {
        !self.preedit.is_empty()
    }

    pub fn input_composing(&self, cx: &App) -> bool {
        self.composing()
            || self.search_input.read(cx).is_composing()
            || self
                .paste_preview
                .as_ref()
                .is_some_and(|preview| preview.input.read(cx).is_composing())
    }

    pub fn metrics(&self) -> (usize, u64) {
        (
            self.runs.len(),
            self.runs.iter().map(Session::snapshot_count).sum(),
        )
    }
}

impl EventEmitter<PaneEvent> for TerminalView {}
