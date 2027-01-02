//! Native Redis workspace. Network requests are explicit, bounded and asynchronous;
//! the view never polls a database while idle or hands Redis traffic to a PTY.

mod browser;
mod chrome;
mod collection;
mod connection;
mod console;
mod database;
mod detail;
mod dock;
mod editing;
mod editor;
mod interaction;
mod json;
mod layout;
mod lookup;
mod operations;
mod render;
mod tabs;
mod value;

use layout::Layout;
use rustterm::i18n::messages as i18n_key;

use crate::app::{
    interaction::WindowState,
    pane::PaneEvent,
    text_input::{InputEvent, TextInput},
    ui,
};
use gpui::{
    App, AppContext, Bounds, ClipboardItem, Context, Entity, EventEmitter, FocusHandle, Focusable,
    KeyDownEvent, Pixels, PromptLevel, ScrollStrategy, Subscription, Task, UniformListScrollHandle,
    Window,
};
use rustterm::{
    config::{RedisConfig, Secret, Settings},
    i18n::{Message, tr},
    redis::{
        CommandEffect, KeyData, KeyInfo, KeyPage, KeyType, PageRequest, RedisClient, RedisError,
        RedisValue,
    },
    session::SshOptions,
};
use std::{future::Future, time::Duration};

pub const BROWSER_MIN_WIDTH: f32 = 680.;

#[derive(Clone, Copy, PartialEq, Eq)]
enum ConnectionState {
    Connecting,
    WaitingHostKey,
    Connected,
    Disconnected,
    Failed,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DataKind {
    String,
    Hash,
    List,
    Set,
    ZSet,
    Stream,
}

impl DataKind {
    const ALL: [Self; 6] = [
        Self::String,
        Self::Hash,
        Self::List,
        Self::Set,
        Self::ZSet,
        Self::Stream,
    ];

    fn name(self) -> &'static str {
        match self {
            Self::String => "String",
            Self::Hash => "Hash",
            Self::List => "List",
            Self::Set => "Set",
            Self::ZSet => "ZSet",
            Self::Stream => "Stream",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RedisMenu {
    Type,
    Pane,
    Key,
    Database,
    Entry,
}

enum EditAction {
    Create(DataKind),
    Rename,
    Ttl(i64),
    String,
    Hash(Option<(Vec<u8>, Vec<u8>)>),
    List(Option<(u64, Vec<u8>)>),
    Set,
    ZSet(Option<(Vec<u8>, Vec<u8>)>),
    Stream,
}

struct Editor {
    action: EditAction,
    encoding: value::EditEncoding,
    name: Entity<TextInput>,
    value: Entity<TextInput>,
    extra: Entity<TextInput>,
    _subscriptions: Vec<Subscription>,
}

#[derive(Clone, Copy)]
enum Navigation {
    Keys,
    Values,
}

#[derive(Clone, Copy)]
enum ScanIntent {
    Filter(Option<KeyType>),
    Refresh,
    Append,
    Database(u32),
}

enum Completion {
    Scan {
        page: Result<KeyPage, RedisError>,
        pattern: Vec<u8>,
        intent: ScanIntent,
    },
    Inspect {
        info: Result<KeyInfo, RedisError>,
        key: Vec<u8>,
        page: PageRequest,
        history: Vec<PageRequest>,
    },
    Review(KeyInfo),
    Mutation {
        key: Option<Vec<u8>>,
        accepted: bool,
        rejection: &'static str,
    },
    Reload {
        page: KeyPage,
        detail: Option<(Vec<u8>, KeyInfo)>,
        detail_page: PageRequest,
    },
    Console {
        result: Result<(RedisValue, CommandEffect), RedisError>,
        revision: usize,
    },
}

#[derive(Clone, Copy)]
enum ExpectedReply {
    Any,
    Nonzero,
    Present,
}

/// Resolved connection settings and short-lived credentials. The workspace owns
/// profile lookup and credential collection; this view owns the connection.
pub struct RedisLaunch {
    pub config: RedisConfig,
    pub secret: Option<Secret>,
    pub sentinel_secret: Option<Secret>,
    pub ssh: Option<SshOptions>,
}

enum ViewError {
    Message(&'static str),
    DatabaseRejected(u32),
    Backend(RedisError),
}

impl ViewError {
    fn render(&self) -> String {
        match self {
            Self::Message(message) => tr(message).to_owned(),
            Self::Backend(error) => error.to_string(),
            Self::DatabaseRejected(database) => rustterm::trf!(
                i18n_key::REDIS_DATABASE_REJECTED,
                database = database.to_string()
            ),
        }
    }
}

impl From<&'static str> for ViewError {
    fn from(message: &'static str) -> Self {
        Self::Message(message)
    }
}

pub struct RedisView {
    ops: operations::Operations,
    index: usize,
    title: String,
    pane_close_visible: bool,
    config: RedisConfig,
    ssh_route: Option<String>,
    client: Option<RedisClient>,
    state: ConnectionState,
    manual_disconnect: bool,
    retryable_failure: bool,
    window_state: WindowState,
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
    database_input: Entity<TextInput>,
    lookup: lookup::KeyLookup,
    console: console::Console,
    database: u32,
    recent_databases: Vec<u32>,
    scan: browser::Scan,
    doc: tabs::Document,
    tabs: tabs::Tabs,
    // One value request at a time. This is the newest selection, which can
    // change while the read is in flight without growing the network queue.
    reading: Option<Vec<u8>>,
    workspace: layout::Workspace,
    tool_focus: FocusHandle,
    key_focus: FocusHandle,
    ttl_tick: Option<Task<()>>,
    menu: Option<RedisMenu>,
    menu_position: Option<gpui::Point<Pixels>>,
    menu_buttons: [Option<Bounds<Pixels>>; RedisMenu::Entry as usize + 1],
    menu_index: usize,
    menu_scroll: gpui::ScrollHandle,
    menu_return_focus: Option<FocusHandle>,
    error: Option<ViewError>,
    pub(super) failure_card_visible: bool,
    notice: Option<Message>,
    success_notice: Option<Message>,
    success_task: Option<Task<()>>,
    busy: Option<&'static str>,
    native_pending: bool,
    generation: usize,
    task: Option<Task<()>>,
    connection_watch: Option<Task<()>>,
    trust_task: Option<Task<()>>,
    bounds: Option<Bounds<Pixels>>,
    visible: bool,
    unread: bool,
    closed: bool,
}

impl EventEmitter<PaneEvent> for RedisView {}

impl Focusable for RedisView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl RedisView {
    pub(in crate::app) fn rehost(
        &mut self,
        state: &WindowState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.window_state = state.clone();
        self.bind_window(window, cx);
        cx.notify();
    }

    fn bind_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self._subscriptions = vec![
            cx.on_focus_in(&self.key_focus, window, |this, _, _| {
                this.workspace.prefer_key()
            }),
            cx.on_focus_in(&self.tool_focus, window, |this, _, _| {
                this.workspace.prefer_tool()
            }),
            cx.subscribe_in(
                &self.database_input,
                window,
                |this, input, event, window, cx| match event {
                    InputEvent::Submit => this.change_database(window, cx),
                    InputEvent::Changed => cx.notify(),
                    InputEvent::Rejected(message) => {
                        input.update(cx, |input, cx| {
                            input.set_validation_error((*message).into(), cx)
                        });
                        cx.notify();
                    }
                },
            ),
            cx.subscribe_in(
                &self.lookup.input,
                window,
                |this, _, event, window, cx| match event {
                    InputEvent::Submit => this.search(window, cx),
                    InputEvent::Changed => cx.notify(),
                    InputEvent::Rejected(message) => {
                        this.error = Some((*message).into());
                        cx.notify();
                    }
                },
            ),
            cx.subscribe_in(
                &self.console.input,
                window,
                |this, _, event, _, cx| match event {
                    InputEvent::Changed => {
                        this.console.revision = this.console.revision.wrapping_add(1);
                    }
                    InputEvent::Submit => this.execute(cx),
                    InputEvent::Rejected(message) => {
                        this.error = Some((*message).into());
                        cx.notify();
                    }
                },
            ),
            cx.on_focus_in(&self.focus, window, |this, _, cx| {
                this.unread = false;
                cx.emit(PaneEvent::Focused(this.index));
                cx.notify();
            }),
        ];
    }

    pub fn new(
        index: usize,
        title: String,
        launch: RedisLaunch,
        window_state: WindowState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let RedisLaunch {
            config,
            secret,
            sentinel_secret,
            ssh,
        } = launch;
        let ssh_route = ssh.as_ref().map(|ssh| format!("{}:{}", ssh.host, ssh.port));
        let database_input = input(
            i18n_key::REDIS_DATABASE_NUMBER,
            &config.database.to_string(),
            cx,
        );
        let focus = cx.focus_handle();
        let mut view = Self {
            ops: operations::Operations::new(cx),
            index,
            title,
            pane_close_visible: false,
            database: config.database,
            doc: tabs::Document::new(0, config.database),
            tabs: tabs::Tabs::default(),
            recent_databases: Vec::new(),
            config,
            ssh_route,
            client: None,
            state: ConnectionState::Connecting,
            manual_disconnect: false,
            retryable_failure: true,
            window_state,
            focus,
            _subscriptions: Vec::new(),
            database_input,
            lookup: lookup::KeyLookup::new(cx),
            console: console::Console::new(cx),
            scan: browser::Scan::default(),
            reading: None,
            workspace: layout::Workspace::default(),
            tool_focus: cx.focus_handle(),
            key_focus: cx.focus_handle(),
            ttl_tick: None,
            menu: None,
            menu_position: None,
            menu_buttons: [None; RedisMenu::Entry as usize + 1],
            menu_index: 0,
            menu_scroll: gpui::ScrollHandle::new(),
            menu_return_focus: None,
            error: None,
            failure_card_visible: false,
            notice: None,
            success_notice: None,
            success_task: None,
            busy: None,
            native_pending: false,
            generation: 0,
            task: None,
            connection_watch: None,
            trust_task: None,
            bounds: None,
            visible: true,
            unread: false,
            closed: false,
        };
        view.bind_window(window, cx);
        view.connect(secret, sentinel_secret, ssh, cx);
        view
    }

    pub fn focus_handle(&self) -> &FocusHandle {
        &self.focus
    }

    pub(in crate::app) fn connection_failed(&self) -> bool {
        matches!(self.state, ConnectionState::Failed)
    }

    pub(in crate::app) fn connection_error(&self) -> Option<String> {
        self.error.as_ref().map(ViewError::render)
    }

    pub(in crate::app) fn is_connecting(&self) -> bool {
        matches!(self.state, ConnectionState::Connecting)
    }

    pub fn is_running(&self) -> bool {
        matches!(
            self.state,
            ConnectionState::Connecting
                | ConnectionState::WaitingHostKey
                | ConnectionState::Connected
        )
    }

    pub fn has_unread(&self) -> bool {
        self.unread
    }

    pub fn has_unsaved_changes(&self) -> bool {
        self.tabs
            .documents(&self.doc)
            .any(|doc| doc.editor.is_some())
    }

    pub fn status_text(&self) -> String {
        let label = match self.state {
            ConnectionState::Connecting => i18n_key::COMMON_CONNECTING_PROGRESS,
            ConnectionState::WaitingHostKey => i18n_key::TERMINAL_WAITING_FOR_HOST_CONFIRMATION,
            ConnectionState::Connected => {
                let mut status =
                    format!("{} · DB {}", tr(i18n_key::COMMON_CONNECTED), self.database);
                if let Some(version) = &self.ops.server_version {
                    status.push_str(" · v");
                    status.push_str(version);
                }
                return status;
            }
            ConnectionState::Disconnected => i18n_key::COMMON_DISCONNECTED,
            ConnectionState::Failed => i18n_key::REDIS_CONNECTION_FAILED,
        };
        tr(label).to_owned()
    }

    pub fn status_color(&self) -> u32 {
        match self.state {
            ConnectionState::Connecting | ConnectionState::WaitingHostKey => ui::colors().warning,
            ConnectionState::Connected => ui::colors().success,
            ConnectionState::Disconnected => ui::colors().muted,
            ConnectionState::Failed => ui::colors().danger,
        }
    }

    pub fn status_details(&self) -> String {
        let mut details = format!(
            "{}:{} · DB {} · {}",
            self.config.host,
            self.config.port,
            self.database,
            if self.config.tls { "TLS" } else { "TCP" }
        );
        if let Some(vpn) = &self.config.vpn {
            details.push_str(" · ");
            details.push_str(vpn.protocol_name());
        } else if let Some(host) = &self.ssh_route {
            details.push_str(" · ");
            details.push_str(&rustterm::trf!(i18n_key::REDIS_VIA_SSH_HOST, host = host));
        }
        details
    }

    pub fn diagnostic_state(&self) -> &'static str {
        match self.state {
            ConnectionState::Connecting => "connecting",
            ConnectionState::WaitingHostKey => "waiting_host_key",
            ConnectionState::Connected => "connected",
            ConnectionState::Disconnected => "disconnected",
            ConnectionState::Failed => "failed",
        }
    }

    pub fn set_pane_close_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if self.pane_close_visible != visible {
            self.pane_close_visible = visible;
            cx.notify();
        }
    }

    pub(in crate::app) const MINIMUM_SIZE: (f32, f32) = (360., dock::HEADER + dock::STRIP + 190.);

    /// Workspace supplies the size before this entity renders. Prepaint bounds
    /// are reserved for pointer coordinates and must not drive responsive state.
    pub fn set_layout_size(&mut self, size: (f32, f32), cx: &mut Context<Self>) {
        let size = (size.0.max(0.), size.1.max(0.));
        if self.workspace.size != size {
            self.workspace.size = size;
            self.reveal_tab();
            cx.notify();
        }
    }

    pub fn input_composing(&self, cx: &App) -> bool {
        self.active_report_filter()
            .is_some_and(|filter| filter.read(cx).is_composing())
            || self.ops.pattern.read(cx).is_composing()
            || self.ops.channel.read(cx).is_composing()
            || self.ops.payload.read(cx).is_composing()
            || self.database_input.read(cx).is_composing()
            || self.lookup.input.read(cx).is_composing()
            || self
                .doc
                .entry_filter
                .as_ref()
                .is_some_and(|filter| filter.input.read(cx).is_composing())
            || self.console.input.read(cx).is_composing()
            || self.console.find_composing(cx)
            || self.doc.editor.as_ref().is_some_and(|editor| {
                editor.name.read(cx).is_composing()
                    || editor.value.read(cx).is_composing()
                    || editor.extra.read(cx).is_composing()
            })
    }

    pub fn apply_settings(&mut self, _: &Settings, cx: &mut Context<Self>) {
        for input in [
            &self.ops.pattern,
            &self.ops.channel,
            &self.ops.payload,
            &self.database_input,
            &self.lookup.input,
            &self.console.input,
        ] {
            input.update(cx, |_, cx| cx.notify());
        }
        for doc in self.tabs.documents(&self.doc) {
            if let Some(filter) = &doc.entry_filter {
                filter.input.update(cx, |_, cx| cx.notify());
            }
            if let Some(editor) = &doc.editor {
                for input in [&editor.name, &editor.value, &editor.extra] {
                    input.update(cx, |_, cx| cx.notify());
                }
            }
        }
        cx.notify();
    }

    pub fn set_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if visible != self.visible {
            self.visible = visible;
            if !visible {
                self.clear_success();
            }
            if visible {
                self.unread = false;
            }
            cx.notify();
        }
    }

    pub fn database(&self) -> u32 {
        self.database
    }

    pub fn save_position(&self, position: &mut rustterm::config::PanePosition) {
        position.database = Some(self.database);
        position.key_pattern = String::from_utf8(self.scan.pattern.clone())
            .ok()
            .filter(|p| p.len() <= 4096);
        position.selected_key = self
            .pending_key()
            .or(self.doc.selected_key.as_deref())
            .filter(|key| key.len() <= 4096)
            .map(<[u8]>::to_vec);
    }
    pub fn restore_position(
        &mut self,
        position: &rustterm::config::PanePosition,
        cx: &mut Context<Self>,
    ) {
        self.database = position.redis_database(&self.config);
        self.database_input.update(cx, |input, cx| {
            input.set_value(self.database.to_string(), cx)
        });
        if let Some(pattern) = &position.key_pattern {
            self.restore_filter(pattern, cx);
        }
        self.doc.database = self.database;
        self.doc.selected_key = position.selected_key.clone();
        if self.state == ConnectionState::Connected {
            self.reload(self.doc.selected_key.clone(), cx);
        }
        cx.notify();
    }
    pub fn may_auto_reconnect(&self) -> bool {
        !self.closed
            && !self.manual_disconnect
            && self.retryable_failure
            && matches!(
                self.state,
                ConnectionState::Failed | ConnectionState::Disconnected
            )
    }
    pub fn close(&mut self, cx: &mut Context<Self>) {
        self.closed = true;
        self.clear_success();
        self.disconnect(cx);
    }

    /// Replace the transport without losing the editor, filter, selected DB
    /// or command input. Only an explicit submit may execute a draft.
    pub(in crate::app) fn reconnect(
        &mut self,
        title: String,
        launch: RedisLaunch,
        cx: &mut Context<Self>,
    ) {
        self.disconnect(cx);
        self.title = title;
        self.ssh_route = launch
            .ssh
            .as_ref()
            .map(|ssh| format!("{}:{}", ssh.host, ssh.port));
        self.config = launch.config;
        self.manual_disconnect = false;
        self.retryable_failure = true;
        self.state = ConnectionState::Connecting;
        self.error = None;
        self.connect(launch.secret, launch.sentinel_secret, launch.ssh, cx);
        cx.notify();
    }

    pub fn disconnect_or_reconnect(&mut self, cx: &mut Context<Self>) {
        if self.is_running() && self.has_unsaved_changes() {
            self.error =
                Some(i18n_key::REDIS_SAVE_OR_CANCEL_THE_CURRENT_EDIT_BEFORE_NAVIGATING.into());
            cx.notify();
            return;
        }
        if self.is_running() {
            self.disconnect(cx);
        } else {
            cx.emit(PaneEvent::Reconnect(self.index));
        }
    }

    pub(in crate::app) fn disconnect(&mut self, cx: &mut Context<Self>) {
        self.clear_success();
        self.manual_disconnect = true;
        self.ops.disconnect();
        self.generation = self.generation.wrapping_add(1);
        if let Some(client) = self.client.take() {
            client.close();
        }
        self.task = None;
        self.connection_watch = None;
        self.trust_task = None;
        self.busy = None;
        if self.reading.take().is_some() && self.doc.info.is_none() && !self.doc.pinned {
            self.clear_detail();
        }
        self.tabs.clear_switch();
        self.tabs.invalidate(&mut self.doc, |_| true);
        self.set_editor_read_only(false, cx);
        self.state = ConnectionState::Disconnected;
        cx.emit(PaneEvent::Activity);
        cx.notify();
    }

    fn watch_connection(&mut self, client: RedisClient, cx: &mut Context<Self>) {
        let generation = self.generation;
        let task = cx
            .background_executor()
            .spawn(async move { client.closed().await });
        self.connection_watch = Some(cx.spawn(async move |this, cx| {
            task.await;
            let _ = this.update(cx, |this, cx| {
                if this.closed || generation != this.generation {
                    return;
                }
                if this.state == ConnectionState::Connected {
                    this.state = ConnectionState::Disconnected;
                    this.clear_success();
                    this.notice =
                        Some(i18n_key::REDIS_REDIS_CONNECTION_CLOSED_RECONNECT_TO_CONTINUE.into());
                    if !this.visible {
                        this.unread = true;
                    }
                    cx.emit(PaneEvent::Activity);
                    cx.notify();
                }
            });
        }));
    }

    fn request_blocker(&self) -> Option<&'static str> {
        if self.busy.is_some() {
            Some(i18n_key::COMMON_WAIT_FOR_THE_CURRENT_REDIS_REQUEST_TO_FINISH)
        } else {
            self.connection_blocker()
        }
    }

    fn connection_blocker(&self) -> Option<&'static str> {
        if self.native_pending {
            Some(i18n_key::COMMON_CLOSE_THE_CURRENT_DIALOG_TO_CONTINUE)
        } else if self.state != ConnectionState::Connected || self.closed {
            Some(i18n_key::COMMON_CONNECT_TO_REDIS_TO_USE_THIS_ACTION)
        } else {
            None
        }
    }

    fn disabled_reason(&self) -> Option<&'static str> {
        self.refresh_blocker().or_else(|| {
            (self.doc.stale && self.doc.info.is_some())
                .then_some(i18n_key::REDIS_RELOAD_KEY_BEFORE_EDIT)
        })
    }

    fn refresh_blocker(&self) -> Option<&'static str> {
        self.request_blocker().or(self
            .doc
            .editor
            .as_ref()
            .map(|_| i18n_key::REDIS_SAVE_OR_CANCEL_THE_CURRENT_EDIT_BEFORE_NAVIGATING))
    }

    fn available(&mut self, cx: &mut Context<Self>) -> bool {
        if self.doc.editor.is_some() && self.request_blocker().is_none() {
            self.error =
                Some(i18n_key::REDIS_SAVE_OR_CANCEL_THE_CURRENT_EDIT_BEFORE_NAVIGATING.into());
            cx.notify();
        }
        self.disabled_reason().is_none() && !self.window_state.is_locked()
    }

    fn start(
        &mut self,
        label: &'static str,
        request: impl Future<Output = Result<Completion, RedisError>> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        self.busy = Some(label);
        self.error = None;
        self.notice = None;
        self.clear_success();
        let generation = self.generation;
        let task = cx.background_executor().spawn(request);
        self.task = Some(cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.closed || generation != this.generation {
                    return;
                }
                this.busy = None;
                this.set_editor_read_only(false, cx);
                match result {
                    Ok(result) => this.complete(result, cx),
                    Err(error) => this.fail(error, cx),
                }
                if !this.visible {
                    this.unread = true;
                }
                cx.emit(PaneEvent::Activity);
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn clear_success(&mut self) {
        self.success_task = None;
        self.success_notice = None;
    }

    fn show_success(&mut self, message: impl Into<Message>, cx: &mut Context<Self>) {
        self.clear_success();
        if self.closed || !self.visible || self.window_state.is_locked() {
            return;
        }
        self.success_notice = Some(message.into());
        self.success_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(3)).await;
            let _ = this.update(cx, |this, cx| {
                this.success_notice = None;
                this.success_task = None;
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn fail(&mut self, error: RedisError, cx: &mut Context<Self>) {
        self.clear_success();
        self.retryable_failure = matches!(
            error,
            RedisError::Connection
                | RedisError::Vpn(_)
                | RedisError::Disconnected
                | RedisError::Timeout
                | RedisError::SshConnection
                | RedisError::SshTimeout
                | RedisError::Topology
        );
        self.window_state
            .record(error.diagnostic_code(), self.index);
        self.error = Some(ViewError::Backend(error));
        if self.client.as_ref().is_some_and(RedisClient::is_closed) {
            self.state = ConnectionState::Failed;
        }
        cx.notify();
    }

    fn complete(&mut self, result: Completion, cx: &mut Context<Self>) {
        match result {
            Completion::Scan {
                page,
                pattern,
                intent,
            } => {
                self.finish_scan(page, pattern, intent, cx);
                self.tabs.clear_switch();
            }
            Completion::Inspect {
                info,
                key,
                page,
                history,
            } => {
                self.finish_inspect(info, key, page, history, cx);
            }
            Completion::Review(info) => self.finish_review(info),
            Completion::Mutation {
                key,
                accepted,
                rejection,
            } => {
                if !accepted {
                    self.error = Some(rejection.into());
                    return;
                }
                self.finish_mutation(key, cx);
                self.show_success(i18n_key::REDIS_CHANGES_SAVED, cx);
            }
            Completion::Reload {
                page,
                detail,
                detail_page,
            } => {
                self.scan.replace(page);
                if let Some((key, info)) = detail {
                    let history = if self.doc.selected_key.as_ref() == Some(&key) {
                        self.doc.detail_history.clone()
                    } else {
                        self.workspace.show_content();
                        Vec::new()
                    };
                    self.update_detail(key, info, detail_page, history);
                } else if self.doc.editor.is_none() {
                    self.clear_detail();
                }
            }
            Completion::Console { result, revision } => {
                let (result, effect) = match result {
                    Ok(result) => result,
                    Err(error) => {
                        self.console.append(&error.to_string());
                        self.fail(error, cx);
                        return;
                    }
                };
                self.console.append(&console::format_reply(&result));
                // Retyping the same command is still a new draft.
                if self.console.revision == revision {
                    self.console.input.update(cx, |input, cx| {
                        if !input.is_composing() {
                            input.clear(cx);
                        }
                    });
                }
                self.apply_console_changes(effect, cx);
            }
        }
    }

    fn cache_preview(&mut self) {
        self.doc.details = value::Details::new(
            self.doc.selected_key.as_deref(),
            self.doc.info.as_ref(),
            &self.doc.detail_page,
        );
    }

    fn clear_detail(&mut self) {
        self.doc = tabs::Document::new(self.doc.id, self.database);
    }

    fn update_detail(
        &mut self,
        key: Vec<u8>,
        info: KeyInfo,
        page: PageRequest,
        history: Vec<PageRequest>,
    ) {
        let same_key = self.doc.database == self.database
            && self.doc.selected_key.as_ref() == Some(&key)
            && self
                .doc
                .info
                .as_ref()
                .is_some_and(|old| old.kind == info.kind);
        let same_page = same_key && self.doc.detail_page == page;
        // A new TTL alone does not invalidate folded JSON or change any value actions.
        let same_preview = same_page
            && self.doc.info.as_ref().is_some_and(|old| {
                old.length == info.length && old.next == info.next && old.data == info.data
            });
        self.doc.selected_row = if same_page {
            self.doc
                .info
                .as_ref()
                .and_then(|old| retained_row(&old.data, &info.data, self.doc.selected_row?))
        } else {
            None
        };
        self.doc.database = self.database;
        self.doc.stale = false;
        self.scan.record_type(&key, info.kind);
        self.doc.selected_key = Some(key);
        self.doc.ttl_read_at = std::time::Instant::now();
        self.doc.info = Some(info);
        self.doc.detail_page = page;
        self.doc.detail_history = history;
        if !same_preview {
            self.cache_preview();
        }
        self.refresh_entry_filter(same_key);
        if !same_page {
            self.doc.raw_scroll = UniformListScrollHandle::default();
            self.doc.json_scroll = UniformListScrollHandle::default();
            self.doc.row_scroll.scroll_to_item(0, ScrollStrategy::Top);
        }
    }

    fn reload(&mut self, key: Option<Vec<u8>>, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let database = self.database;
        let key = key.filter(|_| self.doc.editor.is_none());
        let pattern = self.scan.pattern.clone();
        let kind = self.scan.kind;
        let detail_page = if key.as_ref() == self.doc.selected_key.as_ref() {
            self.doc.detail_page.clone()
        } else {
            PageRequest::default()
        };
        self.start(
            i18n_key::REDIS_REFRESHING_REDIS_DATA,
            async move {
                let page = client.scan_with_type(database, 0, &pattern, kind).await?;
                let detail = if let Some(key) = key {
                    let info = client.inspect(database, &key, detail_page.clone()).await?;
                    Some((key, info))
                } else {
                    None
                };
                Ok(Completion::Reload {
                    page,
                    detail,
                    detail_page,
                })
            },
            cx,
        );
    }

    fn pending_key(&self) -> Option<&[u8]> {
        self.reading.as_ref()?;
        self.doc.selected_key.as_deref()
    }

    fn inspect(
        &mut self,
        key: Vec<u8>,
        page: PageRequest,
        history: Vec<PageRequest>,
        cx: &mut Context<Self>,
    ) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let database = self.database;
        self.reading = Some(key.clone());
        self.start(
            i18n_key::REDIS_READING_VALUE,
            async move {
                let info = client.inspect(database, &key, page.clone()).await;
                Ok(Completion::Inspect {
                    info,
                    key,
                    page,
                    history,
                })
            },
            cx,
        );
    }

    fn finish_inspect(
        &mut self,
        info: Result<KeyInfo, RedisError>,
        key: Vec<u8>,
        page: PageRequest,
        history: Vec<PageRequest>,
        cx: &mut Context<Self>,
    ) {
        if self.reading.take().is_some()
            && (self.doc.selected_key.as_ref() != Some(&key) || self.doc.editor.is_some())
        {
            self.load_document(false, cx);
            return;
        }
        let info = match info {
            Ok(info) => info,
            Err(error) => {
                // A context menu opened for this pending selection must
                // never fall back to actions on the previously read key.
                self.menu = None;
                self.menu_position = None;
                self.menu_return_focus = None;
                self.fail(error, cx);
                return;
            }
        };
        self.update_detail(key, info, page, history);
        if self.workspace.prefers_browser() && !self.key_group_focused() {
            self.workspace.show_content();
        }
    }

    fn refresh_value(&mut self, cx: &mut Context<Self>) {
        if self.refresh_blocker().is_some() || self.window_state.is_locked() {
            return;
        }
        if let Some(key) = self.doc.selected_key.clone() {
            self.inspect(
                key,
                self.doc.detail_page.clone(),
                self.doc.detail_history.clone(),
                cx,
            );
        }
    }

    fn page_value(&mut self, next: bool, cx: &mut Context<Self>) {
        if !self.available(cx) {
            return;
        }
        let Some(key) = self.doc.selected_key.clone() else {
            return;
        };
        let mut history = self.doc.detail_history.clone();
        let page = if next {
            let Some(page) = self.doc.info.as_ref().and_then(|info| info.next.clone()) else {
                return;
            };
            history.push(self.doc.detail_page.clone());
            page
        } else {
            let Some(page) = history.pop() else { return };
            page
        };
        self.inspect(key, page, history, cx);
    }

    fn mutate(
        &mut self,
        args: Vec<Vec<u8>>,
        key: Option<Vec<u8>>,
        expected: ExpectedReply,
        rejection: &'static str,
        cx: &mut Context<Self>,
    ) {
        if self.busy.is_some() || self.native_pending || self.closed {
            return;
        }
        if key
            .as_deref()
            .is_some_and(|name| self.has_other_draft(name))
        {
            self.error = Some(i18n_key::REDIS_KEY_HAS_DRAFT.into());
            cx.notify();
            return;
        }
        let Some(client) = self.client.clone() else {
            return;
        };
        let database = self.database;
        self.set_editor_read_only(true, cx);
        self.start(
            i18n_key::WORKSPACE_SAVING_CHANGES,
            async move {
                let result = client.command(database, args).await?;
                let accepted = match expected {
                    ExpectedReply::Any => true,
                    ExpectedReply::Nonzero => {
                        matches!(result, RedisValue::Integer(value) if value != 0)
                    }
                    ExpectedReply::Present => !matches!(result, RedisValue::Nil),
                };
                Ok(Completion::Mutation {
                    key,
                    accepted,
                    rejection,
                })
            },
            cx,
        );
    }
}

impl Drop for RedisView {
    fn drop(&mut self) {
        if let Some(client) = self.client.take() {
            client.close();
        }
    }
}

fn retained_row(previous: &KeyData, current: &KeyData, row: usize) -> Option<usize> {
    match (previous, current) {
        (KeyData::Hash(before), KeyData::Hash(after))
        | (KeyData::ZSet(before), KeyData::ZSet(after)) => {
            let identity = &before.get(row)?.0;
            after.iter().position(|(key, _)| key == identity)
        }
        (KeyData::Set(before), KeyData::Set(after)) => {
            let member = before.get(row)?;
            after.iter().position(|value| value == member)
        }
        (KeyData::Stream(before), KeyData::Stream(after)) => {
            let id = &before.get(row)?.id;
            after.iter().position(|entry| &entry.id == id)
        }
        (KeyData::List(before), KeyData::List(after)) => {
            // Lists have no stable member ID. A shifted or changed value must
            // not inherit a selection used by the next edit action.
            (before.get(row)? == after.get(row)?).then_some(row)
        }
        _ => None,
    }
}

fn input(placeholder: &'static str, value: &str, cx: &mut Context<RedisView>) -> Entity<TextInput> {
    cx.new(|cx| {
        let mut input = TextInput::new(placeholder, false, cx);
        input.set_compact(true, cx);
        input.set_value(value, cx);
        input
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn redis_pane(
        app: &mut gpui::TestAppContext,
    ) -> (Entity<RedisView>, &mut gpui::VisualTestContext) {
        app.background_executor.allow_parking();
        let dir = tempfile::tempdir().unwrap();
        let paths = rustterm::config::AppPaths::discover(Some(dir.path().join("config"))).unwrap();
        let (view, cx) = app.add_window_view(|window, cx| {
            RedisView::new(
                1,
                "Cache".into(),
                RedisLaunch {
                    config: RedisConfig {
                        host: "127.0.0.1".into(),
                        port: 0,
                        ..Default::default()
                    },
                    secret: None,
                    sentinel_secret: None,
                    ssh: None,
                },
                WindowState::new(window, &paths),
                window,
                cx,
            )
        });
        view.update_in(cx, |view, _, cx| view.disconnect(cx));
        (view, cx)
    }

    fn with_browser(
        app: &mut gpui::TestAppContext,
        check: impl FnOnce(&mut RedisView, &mut Window, &mut Context<RedisView>),
    ) {
        let (view, cx) = redis_pane(app);
        view.update_in(cx, check);
    }

    pub(super) fn delayed_redis() -> (RedisClient, std::net::TcpStream) {
        // The socket accepts a connection but withholds the first TYPE response.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let client = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(RedisClient::connect(
                RedisConfig {
                    host: "127.0.0.1".into(),
                    port: listener.local_addr().unwrap().port(),
                    timeout_secs: 1,
                    ..Default::default()
                },
                None,
            ))
            .unwrap();
        let (socket, _) = listener.accept().unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        (client, socket)
    }

    #[gpui::test]
    fn opening_the_console_during_a_key_edit_preserves_the_draft(app: &mut gpui::TestAppContext) {
        let (view, cx) = redis_pane(app);
        view.update_in(cx, |view, window, cx| {
            view.set_layout_size((960., 590.), cx);
            view.state = ConnectionState::Connected;
            view.update_detail(
                b"user:1".to_vec(),
                KeyInfo {
                    kind: KeyType::String,
                    length: 5,
                    ttl_ms: -1,
                    data: KeyData::String(b"first".to_vec()),
                    next: None,
                },
                PageRequest::default(),
                vec![],
            );
            view.edit_value(false, window, cx);
            view.doc
                .editor
                .as_ref()
                .unwrap()
                .value
                .update(cx, |input, cx| input.set_value("new draft", cx));
            view.select_section(operations::Section::Console, window, cx);
            assert!(
                view.console
                    .input
                    .read(cx)
                    .focus_handle()
                    .is_focused(window)
            );
            assert!(view.has_unsaved_changes());
            view.select_section(operations::Section::Keys, window, cx);
            assert_eq!(
                view.doc.editor.as_ref().unwrap().value.read(cx).value(),
                "new draft"
            );
            view.open_search(window, cx);
            assert!(view.lookup.input.read(cx).focus_handle().is_focused(window));
        });
    }

    #[gpui::test]
    fn tool_dock_sits_below_keys_and_keeps_the_browser_full_height(app: &mut gpui::TestAppContext) {
        let (view, cx) = redis_pane(app);
        cx.simulate_resize(gpui::size(gpui::px(950.), gpui::px(580.)));
        view.update_in(cx, |view, window, cx| {
            view.state = ConnectionState::Connected;
            view.set_layout_size((950., 580.), cx);
            view.update_detail(
                b"demo".to_vec(),
                KeyInfo {
                    kind: KeyType::String,
                    data: KeyData::String(b"abc".to_vec()),
                    ttl_ms: -1,
                    length: 3,
                    next: None,
                },
                PageRequest::default(),
                vec![],
            );
            view.select_section(operations::Section::Console, window, cx);
        });
        cx.run_until_parked();
        let dock = cx.debug_bounds("redis-tool-strip").expect("tool strip");
        let keys = cx
            .debug_bounds("redis-key-panel")
            .expect("visible key pane");
        let console = cx.debug_bounds("redis-console-panel").expect("console");
        assert!(keys.bottom() <= dock.top());
        assert!(dock.bottom() <= console.top());
        assert!(keys.size.height >= gpui::px(210.));
        let strip = cx.debug_bounds("redis-workspace-tabs").expect("tab strip");
        let tree = cx.debug_bounds("redis-lookup-mode").expect("key search");
        assert!(tree.right() < strip.left());
        assert!(tree.right() < console.left());
        let hide = cx.debug_bounds("redis-collapse-tools").unwrap();
        cx.simulate_click(hide.center(), Default::default());
        cx.run_until_parked();
        view.read_with(cx, |view, _| assert!(!view.tool_visible()));
        let expanded = cx.debug_bounds("redis-key-panel").unwrap();
        assert!(expanded.size.height >= keys.size.height + console.size.height);
        let show = cx.debug_bounds("redis-tool-console").unwrap();
        cx.simulate_click(show.center(), Default::default());
        cx.run_until_parked();
        view.read_with(cx, |view, _| assert!(view.tool_visible()));
        assert_eq!(
            cx.debug_bounds("redis-key-panel").unwrap().size.height,
            keys.size.height
        );
    }

    #[gpui::test]
    fn failed_switch_keeps_the_active_database_and_identifies_the_rejected_target(
        app: &mut gpui::TestAppContext,
    ) {
        with_browser(app, |view, _, cx| {
            view.state = ConnectionState::Connected;
            view.complete(
                Completion::Scan {
                    page: Err(RedisError::Server),
                    pattern: b"*".to_vec(),
                    intent: ScanIntent::Database(1234),
                },
                cx,
            );
            assert_eq!(view.database, 0);
            assert!(view.error.as_ref().unwrap().render().contains("1234"));
            assert!(view.status_text().contains("DB 0"));
        });
    }

    #[gpui::test]
    fn fast_key_navigation_preserves_the_last_selection_while_reading(
        app: &mut gpui::TestAppContext,
    ) {
        let (client, _socket) = delayed_redis();
        with_browser(app, |view, window, cx| {
            view.client = Some(client);
            view.state = ConnectionState::Connected;
            view.scan.replace(KeyPage {
                keys: vec![b"alpha".to_vec(), b"beta".to_vec(), b"gamma".to_vec()],
                next_cursor: 0,
            });
            for _ in 0..3 {
                view.move_key_selection("down", window, cx);
            }
            let mut position = rustterm::config::PanePosition::default();
            view.save_position(&mut position);
            assert_eq!(position.selected_key.as_deref(), Some(b"gamma".as_slice()));
            assert!(!view.enabled(), "writes still need a confirmed key");
            view.disconnect(cx);
            view.save_position(&mut position);
            assert!(position.selected_key.is_none());
        });
    }

    #[gpui::test]
    fn exact_jump_does_not_replace_the_current_scan_or_its_filter(app: &mut gpui::TestAppContext) {
        let (view, cx) = redis_pane(app);
        cx.update(|window, _| window.activate_window());
        cx.simulate_resize(gpui::size(gpui::px(940.), gpui::px(520.)));
        view.update_in(cx, |view, _, cx| {
            view.set_layout_size((940., 520.), cx);
            view.state = ConnectionState::Connected;
            view.restore_filter("users:*", cx);
            view.scan.replace(KeyPage {
                keys: vec![],
                next_cursor: 17,
            });
            cx.notify();
        });
        cx.run_until_parked();
        let toggle = cx
            .debug_bounds("redis-lookup-mode")
            .expect("exact key switch");
        cx.simulate_click(toggle.center(), Default::default());
        cx.simulate_input("cancel");
        cx.simulate_keystrokes("escape");
        view.read_with(cx, |view, cx| {
            assert_eq!(view.scan.next(), 17);
            assert_eq!(view.lookup.input.read(cx).value(), "users:*");
            assert_eq!(view.scan.pattern, b"users:*");
            assert!(view.busy.is_none());
        });
        let (client, mut socket) = delayed_redis();
        view.update_in(cx, |view, _, cx| {
            view.client = Some(client);
            // A key missing on the previous lookup could now exist.
            view.update_detail(
                b" x*[a] ".to_vec(),
                KeyInfo {
                    kind: KeyType::Missing,
                    ttl_ms: -2,
                    length: 0,
                    data: KeyData::Missing,
                    next: None,
                },
                PageRequest::default(),
                Vec::new(),
            );
            cx.write_to_clipboard(ClipboardItem::new_string(" x*[a] ".into()));
        });
        cx.simulate_click(toggle.center(), Default::default());
        cx.simulate_keystrokes("ctrl-v enter");
        view.read_with(cx, |view, cx| {
            assert_eq!(view.pending_key(), Some(b" x*[a] ".as_slice()));
            assert_eq!(view.scan.next(), 17);
            assert_eq!(view.lookup.input.read(cx).value(), "users:*");
        });
        let request = redis::Parser::new().parse_value(&mut socket).unwrap();
        assert_eq!(
            request,
            redis::Value::Array(vec![
                redis::Value::BulkString(b"TYPE".to_vec()),
                redis::Value::BulkString(b" x*[a] ".to_vec()),
            ])
        );
    }

    #[gpui::test]
    fn string_controls_match_the_contents_of_the_current_page(app: &mut gpui::TestAppContext) {
        for (bytes, json, edit) in [
            (&b"{\"a\":true}"[..], true, true),
            (b"plain text", false, true),
            (b"\xff", false, false),
        ] {
            let (view, cx) = redis_pane(app);
            view.update_in(cx, |view, _, cx| {
                view.set_layout_size((900., 600.), cx);
                view.update_detail(
                    b"key".to_vec(),
                    KeyInfo {
                        kind: KeyType::String,
                        data: KeyData::String(bytes.to_vec()),
                        ttl_ms: -1,
                        length: bytes.len() as u64,
                        next: None,
                    },
                    PageRequest::default(),
                    vec![],
                );
                cx.notify();
            });
            cx.run_until_parked();
            assert_eq!(
                cx.debug_bounds("redis-preview-json").is_some(),
                json,
                "unexpected format controls for {bytes:?}"
            );
            assert_eq!(
                cx.debug_bounds("redis-edit-value").is_some(),
                edit,
                "unexpected edit control for {bytes:?}"
            );
        }
    }

    #[gpui::test]
    fn refreshing_a_value_keeps_the_browser_collapsed(app: &mut gpui::TestAppContext) {
        with_browser(app, |view, _, cx| {
            view.set_layout_size((1000., 600.), cx);
            view.workspace.set_browser(false);
            view.complete(
                Completion::Inspect {
                    info: Ok(KeyInfo {
                        kind: KeyType::List,
                        ttl_ms: -1,
                        length: 1,
                        data: KeyData::List(vec![b"job".to_vec()]),
                        next: None,
                    }),
                    key: b"queue".to_vec(),
                    page: PageRequest::default(),
                    history: vec![],
                },
                cx,
            );
            assert!(view.layout() == Layout::Detail);
        });
    }

    #[gpui::test]
    fn fullscreen_console_does_not_rename_a_hidden_key(app: &mut gpui::TestAppContext) {
        let (view, cx) = redis_pane(app);
        view.update_in(cx, |view, window, cx| {
            view.set_layout_size((540., 310.), cx);
            view.state = ConnectionState::Connected;
            view.update_detail(
                b"demo".to_vec(),
                KeyInfo {
                    kind: KeyType::String,
                    data: KeyData::String(vec![]),
                    ttl_ms: -1,
                    length: 0,
                    next: None,
                },
                PageRequest::default(),
                vec![],
            );
            view.select_section(operations::Section::Console, window, cx);
            view.focus.focus(window, cx);
        });
        cx.simulate_keystrokes("f2");
        view.read_with(cx, |view, _| assert!(!view.has_unsaved_changes()));
        view.update_in(cx, |view, window, cx| {
            view.select_section(operations::Section::Keys, window, cx)
        });
        cx.simulate_keystrokes("f2");
        view.read_with(cx, |view, _| assert!(view.has_unsaved_changes()));
    }

    #[gpui::test]
    fn empty_scans_offer_only_an_action_that_can_produce_results(app: &mut gpui::TestAppContext) {
        for (width, pattern, next, action) in [
            (960., "*", 0, "redis-empty-create"),
            (360., "a:*", 0, "redis-empty-clear"),
            (720., "a:*", 42, "redis-empty-continue"),
        ] {
            let (view, cx) = redis_pane(app);
            cx.simulate_resize(gpui::size(gpui::px(width), gpui::px(450.)));
            view.update_in(cx, |view, _, cx| {
                view.set_layout_size((width, 450.), cx);
                view.state = ConnectionState::Connected;
                view.restore_filter(pattern, cx);
                view.scan.replace(KeyPage {
                    keys: vec![],
                    next_cursor: next,
                });
                cx.notify();
            });
            cx.run_until_parked();
            let button = cx.debug_bounds(action).expect(action);
            assert!(button.size.width > gpui::px(24.));
            if action == "redis-empty-create" {
                cx.simulate_click(button.center(), Default::default());
                view.read_with(cx, |view, _| assert!(view.has_unsaved_changes()));
            }
        }
    }

    #[gpui::test]
    fn interrupted_edit_offers_reconnect_without_losing_the_draft(app: &mut gpui::TestAppContext) {
        let (view, cx) = redis_pane(app);
        view.update_in(cx, |view, window, cx| {
            view.set_layout_size((760., 380.), cx);
            view.state = ConnectionState::Connected;
            view.create_key(window, cx);
            let editor = view.doc.editor.as_ref().unwrap();
            editor
                .name
                .update(cx, |name, cx| name.set_value("draft", cx));
            view.disconnect(cx);
        });
        cx.run_until_parked();
        let retry = cx
            .debug_bounds("redis-reconnect-edit")
            .expect("the draft needs a way to reconnect");
        cx.simulate_click(retry.center(), Default::default());
        view.read_with(cx, |view, cx| {
            assert_eq!(
                view.doc.editor.as_ref().unwrap().name.read(cx).value(),
                "draft"
            )
        });
    }

    #[gpui::test]
    fn short_editor_keeps_save_and_cancel_visible(app: &mut gpui::TestAppContext) {
        use gpui::{px, size};
        let (view, cx) = redis_pane(app);
        let (width, height) = RedisView::MINIMUM_SIZE;
        cx.simulate_resize(size(px(width), px(height)));
        view.update_in(cx, |view, window, cx| {
            view.set_layout_size((width, height), cx);
            view.state = ConnectionState::Connected;
            view.create_key(window, cx);
            view.set_edit_kind(DataKind::Hash, cx);
        });
        cx.run_until_parked();
        let save = cx.debug_bounds("redis-save-edit").unwrap();
        let cancel = cx.debug_bounds("redis-cancel-edit").unwrap();
        assert!(cancel.right() < save.left());
        assert!(save.bottom() <= px(height) && save.right() <= px(width));
        cx.simulate_click(cancel.center(), Default::default());
        view.read_with(cx, |view, _| assert!(view.doc.editor.is_none()));
    }

    #[gpui::test]
    fn list_index_and_value_columns_align_and_leave_room_for_data(app: &mut gpui::TestAppContext) {
        use gpui::{px, size};
        let (view, cx) = redis_pane(app);
        for width in [360., 680., 1120.] {
            cx.simulate_resize(size(px(width), px(520.)));
            view.update_in(cx, |view, _, cx| {
                view.set_layout_size((width, 520.), cx);
                view.update_detail(
                    b"jobs".to_vec(),
                    KeyInfo {
                        kind: KeyType::List,
                        data: KeyData::List(vec![b"report.pdf".to_vec()]),
                        ttl_ms: 999,
                        length: 201,
                        next: None,
                    },
                    PageRequest {
                        offset: 200,
                        ..Default::default()
                    },
                    vec![PageRequest::default()],
                );
                cx.notify();
            });
            cx.run_until_parked();
            let column = cx.debug_bounds("redis-column-value").unwrap();
            let value = cx.debug_bounds("redis-cell-value").unwrap();
            assert!((column.left() - value.left()).abs() <= px(1.));
            assert!((column.right() - value.right()).abs() <= px(1.));
            assert!(
                value.size.width > px(208.),
                "insufficient space for a list value at {width}: {value:?}"
            );
        }
    }

    #[gpui::test]
    fn key_search_replaces_the_current_filter_and_leaves_all_keys_blank(
        app: &mut gpui::TestAppContext,
    ) {
        with_browser(app, |view, window, cx| {
            for pattern in ["user:*", "*"] {
                view.restore_position(
                    &rustterm::config::PanePosition {
                        key_pattern: Some(pattern.into()),
                        ..Default::default()
                    },
                    cx,
                );
                view.open_search(window, cx);
                let input = view.lookup.input.read(cx);
                if pattern == "*" {
                    assert!(input.value().is_empty());
                } else {
                    assert_eq!(input.selected_text(), Some(pattern));
                }
            }
        });
    }

    #[gpui::test]
    fn loading_more_keys_keeps_the_current_document(app: &mut gpui::TestAppContext) {
        with_browser(app, |view, _, cx| {
            view.doc.selected_key = Some(b"old".to_vec());
            view.complete(
                Completion::Scan {
                    page: Ok(KeyPage {
                        keys: vec![b"new".to_vec()],
                        next_cursor: 0,
                    }),
                    pattern: view.scan.pattern.clone(),
                    intent: ScanIntent::Append,
                },
                cx,
            );
            let mut position = rustterm::config::PanePosition::default();
            view.save_position(&mut position);
            assert_eq!(position.selected_key.as_deref(), Some(b"old".as_slice()));
        });
    }

    #[test]
    fn selection_tracks_collection_identity_after_reordering() {
        let before = KeyData::Hash(vec![
            (b"a".to_vec(), b"1".to_vec()),
            (b"b".to_vec(), b"2".to_vec()),
        ]);
        let after = KeyData::Hash(vec![
            (b"b".to_vec(), b"changed".to_vec()),
            (b"a".to_vec(), b"1".to_vec()),
        ]);
        assert_eq!(retained_row(&before, &after, 1), Some(0));
        assert_eq!(retained_row(&before, &KeyData::Hash(Vec::new()), 1), None);
        assert_eq!(retained_row(&before, &KeyData::Missing, 1), None);
    }

    #[test]
    fn list_selection_does_not_follow_shifted_or_replaced_members() {
        let before = KeyData::List(vec![b"a".to_vec(), b"b".to_vec()]);
        let shifted = KeyData::List(vec![b"new".to_vec(), b"a".to_vec(), b"b".to_vec()]);
        assert_eq!(retained_row(&before, &before, 1), Some(1));
        assert_eq!(retained_row(&before, &shifted, 1), None);
        assert_eq!(retained_row(&before, &KeyData::List(Vec::new()), 1), None);
    }
}
