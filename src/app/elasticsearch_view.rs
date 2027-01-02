mod browser;
mod render;
mod response;
mod results;
#[cfg(test)]
mod tests;

use super::{
    interaction::WindowState,
    pane::PaneEvent,
    text_input::{InputEvent, TextInput},
    ui,
};
use gpui::{
    App, AppContext, ClipboardItem, Context, Entity, EventEmitter, FocusHandle, KeyDownEvent,
    Subscription, Task, Window,
};
use response::PreparedResponse;
use results::{Results, Target};
use rustterm::{
    config::{ElasticsearchConfig, Secret, Settings},
    elasticsearch::{
        DEFAULT_QUERY, ElasticsearchClient, ElasticsearchError, Index, MAX_QUERY_BYTES, Request,
    },
    i18n::{Message, messages as msg, tr},
    session::{HostKeyChallenge, SshOptions},
};
use std::collections::VecDeque;
use tokio::sync::mpsc;

const HISTORY_ITEMS: usize = 50;

pub struct ElasticsearchLaunch {
    pub config: ElasticsearchConfig,
    pub secret: Secret,
    pub ssh: Option<SshOptions>,
}
#[derive(Clone, PartialEq, Eq)]
struct Query {
    index: Option<String>,
    body: String,
}
#[derive(Clone)]
pub struct Draft {
    query: Query,
    history: VecDeque<Query>,
    drafts: VecDeque<Query>,
}

pub struct ElasticsearchView {
    index: usize,
    title: String,
    config: ElasticsearchConfig,
    window_state: WindowState,
    focus: FocusHandle,
    query: Entity<TextInput>,
    filter: Entity<TextInput>,
    history_filter: Entity<TextInput>,
    index_scroll: gpui::UniformListScrollHandle,
    history_scroll: gpui::UniformListScrollHandle,
    client: Option<ElasticsearchClient>,
    task: Option<Task<()>>,
    trust_task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
    connecting: bool,
    waiting_host_key: bool,
    error: Option<Message>,
    pub(super) failure_card_visible: bool,
    indices: Vec<Index>,
    indices_truncated: bool,
    selected: Option<String>,
    history: VecDeque<Query>,
    drafts: VecDeque<Query>,
    history_open: bool,
    browser_cursor: Option<usize>,
    sidebar: crate::app::data_workspace::Sidebar,
    results: Results,
    editor_open: bool,
    editor_height: Option<f32>,
    divider_offset: Option<f32>,
    visible: bool,
    unread: bool,
    closed: bool,
    pane_close_visible: bool,
    viewport_size: (f32, f32),
}

impl EventEmitter<PaneEvent> for ElasticsearchView {}
impl ElasticsearchView {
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
            cx.on_focus_in(&self.focus, window, |this, _, cx| {
                cx.emit(PaneEvent::Focused(this.index))
            }),
            cx.subscribe(&self.filter, |this, _, _, cx| {
                this.browser_cursor = None;
                this.index_scroll = Default::default();
                cx.notify();
            }),
            cx.subscribe(&self.history_filter, |this, _, _, cx| {
                this.browser_cursor = None;
                this.history_scroll = Default::default();
                cx.notify();
            }),
            cx.subscribe(&self.query, |this, _, event, cx| {
                if matches!(event, InputEvent::Changed) {
                    this.results.set_error(Target::Search, None);
                    cx.notify();
                }
                if matches!(event, InputEvent::Submit) {
                    this.run(Target::Search, cx);
                }
                if let InputEvent::Rejected(message) = event {
                    this.results
                        .set_error(Target::Search, Some((*message).into()));
                    cx.notify();
                }
            }),
        ];
    }

    pub fn new(
        index: usize,
        title: String,
        launch: ElasticsearchLaunch,
        window_state: WindowState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let query = cx.new(|cx| {
            let mut input = TextInput::new(msg::ES_QUERY, false, cx);
            input.set_literal(true, cx);
            input.set_value(DEFAULT_QUERY, cx);
            input
        });
        let filter = cx.new(|cx| TextInput::new(msg::ES_FILTER, false, cx));
        let history_filter = cx.new(|cx| TextInput::new(msg::ES_FILTER_HISTORY, false, cx));
        let focus = cx.focus_handle();
        let mut view = Self {
            index,
            title,
            config: launch.config,
            window_state,
            focus,
            query,
            filter,
            history_filter,
            index_scroll: Default::default(),
            history_scroll: Default::default(),
            client: None,
            task: None,
            trust_task: None,
            _subscriptions: Vec::new(),
            connecting: true,
            waiting_host_key: false,
            error: None,
            failure_card_visible: false,
            indices: Vec::new(),
            indices_truncated: false,
            selected: None,
            history: VecDeque::new(),
            drafts: VecDeque::new(),
            history_open: false,
            browser_cursor: None,
            sidebar: Default::default(),
            results: Results::default(),
            editor_open: true,
            editor_height: None,
            divider_offset: None,
            visible: true,
            unread: false,
            closed: false,
            pane_close_visible: true,
            viewport_size: (800., 600.),
        };
        view.bind_window(window, cx);
        let config = view.config.clone();
        let ssh = launch.ssh.map(|ssh| (ssh, view.trust_channel(cx)));
        let task =
            cx.background_executor()
                .spawn(rustterm::connection_progress::Progress::connecting(
                    ElasticsearchClient::connect(config, launch.secret, ssh),
                ));
        view.task = Some(cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.closed {
                    if let Ok(client) = result {
                        client.close();
                    }
                    return;
                }
                this.task = None;
                this.connecting = false;
                this.waiting_host_key = false;
                match result {
                    Ok(client) => {
                        this.client = Some(client);
                        this.refresh(cx);
                    }
                    Err(error) => this.error = Some(Message::from_error(error)),
                }
                cx.emit(PaneEvent::connection_result(this.client.is_some()));
                cx.notify();
            });
        }));
        view
    }

    fn available(&self) -> bool {
        self.request_blocker().is_none()
    }

    fn request_blocker(&self) -> Option<&'static str> {
        if self.connecting {
            Some(msg::COMMON_CONNECTING_PROGRESS)
        } else if self.closed || self.client.is_none() {
            Some(msg::COMMON_DISCONNECTED)
        } else if self.task.is_some() {
            Some(msg::ES_LOADING)
        } else if self.window_state.is_locked() || self.window_state.prompts.is_blocked() {
            Some(msg::COMMON_FINISH_THE_CURRENT_DIALOG_FIRST)
        } else {
            None
        }
    }
    pub fn focus_handle(&self) -> &FocusHandle {
        &self.focus
    }
    pub(in crate::app) fn connection_failed(&self) -> bool {
        !self.connecting && self.client.is_none() && self.error.is_some()
    }

    pub(in crate::app) fn connection_error(&self) -> Option<String> {
        self.error.as_ref().map(Message::render)
    }

    pub(in crate::app) fn is_connecting(&self) -> bool {
        self.connecting && !self.waiting_host_key
    }

    pub fn is_running(&self) -> bool {
        !self.closed && (self.connecting || self.client.is_some())
    }
    pub fn has_unread(&self) -> bool {
        self.unread
    }
    pub fn has_unsaved_changes(&self, cx: &App) -> bool {
        !self.drafts.is_empty() || self.editor_has_draft(cx)
    }

    fn editor_has_draft(&self, cx: &App) -> bool {
        let body = self.query.read(cx).value();
        body != DEFAULT_QUERY
            && !body.trim().is_empty()
            && !self
                .history
                .iter()
                .any(|query| query.index == self.selected && query.body == body)
    }
    pub fn diagnostic_state(&self) -> &'static str {
        if self.connecting {
            "connecting"
        } else if self.client.is_some() {
            "connected"
        } else if self.error.is_some() {
            "failed"
        } else {
            "disconnected"
        }
    }
    pub fn status_text(&self) -> String {
        tr(if self.waiting_host_key {
            msg::TERMINAL_WAITING_FOR_HOST_CONFIRMATION
        } else if self.connecting {
            msg::COMMON_CONNECTING_PROGRESS
        } else if self.client.is_some() {
            msg::COMMON_CONNECTED
        } else {
            msg::COMMON_DISCONNECTED
        })
        .into()
    }
    pub fn status_color(&self) -> u32 {
        if self.error.is_some() && self.client.is_none() {
            ui::colors().danger
        } else if self.client.is_some() {
            ui::colors().success
        } else {
            ui::colors().muted
        }
    }
    pub fn status_details(&self) -> String {
        let mut details = format!("Elasticsearch · {}", self.config.endpoint);
        if let Some(vpn) = &self.config.vpn {
            details.push_str(" · ");
            details.push_str(vpn.protocol_name());
        }
        details
    }
    pub fn input_composing(&self, cx: &App) -> bool {
        self.query.read(cx).is_composing()
            || self.filter.read(cx).is_composing()
            || self.history_filter.read(cx).is_composing()
    }
    pub(in crate::app) const MINIMUM_SIZE: (f32, f32) = (400., 400.);

    fn visible_editor_height(&self) -> f32 {
        let height = self.viewport_size.1;
        let auto = (height * 0.30).clamp(88., 380.).round();
        super::data_workspace::editor_height(self.editor_height.unwrap_or(auto), height)
    }

    fn update_editor_height(&self, cx: &mut Context<Self>) {
        let height = self.visible_editor_height();
        self.query
            .update(cx, |query, cx| query.set_multiline_height(height, cx));
    }

    fn browser_open(&self) -> bool {
        self.sidebar.visible(self.compact())
    }

    fn set_browser_open(&mut self, open: bool) {
        self.sidebar.set_open(open, self.compact());
    }

    pub fn set_layout_size(&mut self, size: (f32, f32), cx: &mut Context<Self>) {
        if self.viewport_size != size {
            self.viewport_size = size;
            self.divider_offset = None;
            self.update_editor_height(cx);
            cx.notify();
        }
    }
    pub fn set_pane_close_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if self.pane_close_visible != visible {
            self.pane_close_visible = visible;
            cx.notify();
        }
    }
    pub fn set_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if self.visible == visible {
            return;
        }
        self.visible = visible;
        self.divider_offset = None;
        if visible {
            self.unread = false;
        }
        cx.notify();
    }
    pub fn apply_settings(&mut self, _: &Settings, cx: &mut Context<Self>) {
        cx.notify();
    }
    pub fn close(&mut self, cx: &mut Context<Self>) {
        self.closed = true;
        self.cancel(cx);
        if let Some(client) = self.client.take() {
            client.close();
        }
        self.trust_task = None;
        cx.notify();
    }
    pub fn disconnect_or_reconnect(&mut self, cx: &mut Context<Self>) {
        if self.window_state.is_locked() {
            return;
        }
        if self.is_running() {
            self.cancel(cx);
            if let Some(client) = self.client.take() {
                client.close();
            }
            self.error = None;
            cx.emit(PaneEvent::Activity);
            cx.notify();
        } else {
            cx.emit(PaneEvent::Reconnect(self.index));
        }
    }
    fn editor_query(&self, cx: &App) -> Query {
        Query {
            index: self.selected.clone(),
            body: self.query.read(cx).value().to_owned(),
        }
    }

    pub fn draft(&self, cx: &App) -> Draft {
        Draft {
            query: self.editor_query(cx),
            history: self.history.clone(),
            drafts: self.drafts.clone(),
        }
    }
    pub fn restore_draft(&mut self, draft: Draft, cx: &mut Context<Self>) {
        self.selected = draft.query.index;
        self.query
            .update(cx, |input, cx| input.set_value(draft.query.body, cx));
        self.history = draft.history;
        self.drafts = draft.drafts;
    }
    fn focus_query(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sidebar.show_document();
        self.results.target = Target::Search;
        self.editor_open = true;
        self.query.read(cx).focus_handle().focus(window, cx);
        cx.notify();
    }
    pub fn paste_query(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.window_state.is_locked()
            || self.window_state.prompts.is_blocked()
            || self.input_composing(cx)
        {
            return;
        }
        if self.query.update(cx, |input, cx| input.paste(window, cx)) {
            self.focus_query(window, cx);
        }
    }
    pub fn focus_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_browser_open(true);
        self.browser_cursor = None;
        self.browser_filter().update(cx, |input, cx| {
            input.focus_handle().focus(window, cx);
            input.select_all(cx);
        });
        cx.notify();
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        if !self.available() {
            return;
        }
        let Some(client) = self.client.clone() else {
            return;
        };
        self.error = None;
        let task = cx
            .background_executor()
            .spawn(async move { client.indices().await });
        self.task = Some(cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.closed {
                    return;
                }
                this.task = None;
                match result {
                    Ok(list) => {
                        this.browser_cursor = None;
                        this.indices = list.indices;
                        this.indices_truncated = list.truncated;
                    }
                    Err(error) => this.error = Some(Message::from_error(error)),
                }
                cx.emit(PaneEvent::Activity);
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn remember(&mut self, query: Query) {
        self.drafts.retain(|entry| entry != &query);
        self.history.retain(|entry| entry != &query);
        self.history.push_front(query);
        let mut bytes = 0;
        let keep = self
            .history
            .iter()
            .take(HISTORY_ITEMS)
            .take_while(|item| {
                bytes += item.body.len();
                bytes <= 256 * 1024
            })
            .count();
        self.history.truncate(keep);
        self.browser_cursor = None;
        self.history_scroll = Default::default();
    }

    fn search_blocker(&self, cx: &App) -> Option<&'static str> {
        self.request_blocker()
            .or_else(|| self.query.read(cx).submission_blocker())
    }

    fn format_query(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.window_state.is_locked()
            || self.window_state.prompts.is_blocked()
            || self.query.read(cx).submission_blocker().is_some()
            || self.input_composing(cx)
        {
            return;
        }
        let body = self.query.read(cx).value();
        let formatted = rustterm::elasticsearch::validate_query(body)
            .ok()
            .and_then(|_| super::json_view::pretty_json(body, MAX_QUERY_BYTES, MAX_QUERY_BYTES));
        if let Some(formatted) = formatted {
            self.query
                .update(cx, |input, cx| input.set_value(formatted, cx));
            self.focus_query(window, cx);
            self.results.set_error(Target::Search, None);
        } else {
            self.results.set_error(
                Target::Search,
                Some(Message::from_error(ElasticsearchError::InvalidQuery)),
            );
        }
        cx.notify();
    }

    fn run(&mut self, target: Target, cx: &mut Context<Self>) {
        self.sidebar.show_document();
        let blocker = match target {
            Target::Search => self.search_blocker(cx),
            Target::Mapping => self.request_blocker(),
        };
        if blocker.is_some() || self.input_composing(cx) {
            return;
        }
        let Some(client) = self.client.clone() else {
            return;
        };
        let query = (target == Target::Search).then(|| self.editor_query(cx));
        let request = if let Some(query) = &query {
            if let Err(error) = rustterm::elasticsearch::validate_query(&query.body) {
                self.results
                    .set_error(target, Some(Message::from_error(error)));
                cx.notify();
                return;
            }
            self.remember(query.clone());
            Request::Search {
                index: query.index.clone(),
                body: query.body.clone(),
            }
        } else {
            Request::Mapping(self.selected.clone())
        };
        self.results.begin(target);
        self.error = None;
        let task = cx.background_executor().spawn(async move {
            client
                .request(request)
                .await
                .and_then(|response| PreparedResponse::new(response, target))
        });
        self.task = Some(cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.closed {
                    return;
                }
                this.task = None;
                this.results.pending = None;
                match result {
                    Ok(response) => this.results.show_response(query, response),
                    Err(error) => this
                        .results
                        .set_error(target, Some(Message::from_error(error))),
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
    fn cancel(&mut self, cx: &mut Context<Self>) {
        self.task = None;
        self.results.pending = None;
        self.connecting = false;
        self.waiting_host_key = false;
        self.trust_task = None;
        cx.emit(PaneEvent::Activity);
        cx.notify();
    }
    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.window_state.is_locked()
            || self.window_state.prompts.is_blocked()
            || self.input_composing(cx)
        {
            return;
        }
        if event.keystroke.key == "escape" && self.task.is_some() {
            self.cancel(cx);
        } else {
            let modifiers = event.keystroke.modifiers;
            if event.keystroke.key != "enter"
                || !modifiers.control
                || modifiers.alt
                || modifiers.shift
            {
                return;
            }
            if self.browser_open()
                && (self.compact()
                    || self.filter.read(cx).focus_handle().is_focused(window)
                    || self
                        .history_filter
                        .read(cx)
                        .focus_handle()
                        .is_focused(window))
            {
                return;
            }
            self.run(self.results.target, cx);
        }
        window.prevent_default();
        cx.stop_propagation();
    }

    fn trust_channel(&mut self, cx: &mut Context<Self>) -> mpsc::Sender<HostKeyChallenge> {
        let (sender, task) = ui::prompt::tunnel_trust(
            ui::prompt::SshHostContext::Elasticsearch,
            cx,
            |this, waiting, cx| {
                if this.closed || !this.connecting {
                    return None;
                }
                if this.waiting_host_key != waiting {
                    this.waiting_host_key = waiting;
                    cx.emit(PaneEvent::Activity);
                    cx.notify();
                }
                Some((&this.window_state, this.visible))
            },
        );
        self.trust_task = Some(task);
        sender
    }
}
impl Drop for ElasticsearchView {
    fn drop(&mut self) {
        if let Some(client) = &self.client {
            client.close();
        }
    }
}
