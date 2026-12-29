mod activity;
mod auth_fields;
mod authentication;
mod chrome;
pub(super) use chrome::tab_drag::pane_grip;
mod closing;
mod command_notice;
mod connection_labels;
mod connections;
mod diagnosis;
mod dialogs;
mod editing;
mod exit;
mod git_sync;
mod layout;
mod layout_storage;
mod locking;
mod menus;
mod palette;
mod pane_store;
mod panes;
mod persistence;
mod ports;
mod probing;
mod rdp_file;
mod recovery;
mod render;
mod resources;
mod session_names;
mod sidebar;
mod status;
use status::NoticeSource;
mod tab_groups;
mod tab_history;
mod tab_windows;
mod targets;
#[cfg(test)]
pub(super) mod test_support;
mod transfers;
mod utilities;
mod window_ui;

use crate::app::forms::{ProfileForm, SettingsForm};
use crate::app::interaction::{ShortcutKeys, WindowState};
use crate::app::layout::{Axis, DockPanel, PaneNode};
use crate::app::pane::{Pane, SessionTool};
use crate::app::text_input::{InputEvent, TextInput};
use crate::app::{ExitUpdate, Startup};
use gpui::prelude::*;
use gpui::{Context, Entity, FocusHandle, Pixels, Subscription, Window};
use menus::Menu;
use rustterm::config::{AppConfig, ConfigLock, CredentialRef, KnownHosts, Profile, Uuid};
use rustterm::i18n::messages as i18n_key;
#[cfg(test)]
use rustterm::i18n::tr;
use rustterm::i18n::{Message, set_language};
use rustterm::session::Session;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::time::Duration;

#[derive(Clone)]
struct Tab {
    id: usize,
    title: String,
    pinned: bool,
    layout: PaneNode,
    focused: usize,
    zoomed: bool,
}

#[derive(Clone, Copy)]
pub(super) enum Reconnect {
    Configured(usize),
    PlainShell { pane: usize, run: Uuid },
}

impl Reconnect {
    fn pane(self) -> usize {
        match self {
            Self::Configured(pane) | Self::PlainShell { pane, .. } => pane,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum CredentialState {
    #[default]
    Manual,
    Loading,
    Saved,
}

enum Modal {
    SessionAlias {
        pane: usize,
        input: Entity<TextInput>,
    },
    Profile {
        form: Entity<ProfileForm>,
        retry: Option<diagnosis::ReviewedAttempt>,
    },
    Settings(Entity<SettingsForm>),
    Group {
        id: Uuid,
        parent: Option<Uuid>,
        original_name: Option<String>,
        input: Entity<TextInput>,
    },
    Auth {
        profile: Box<Profile>,
        saved_target: Option<Box<rustterm::config::Connection>>,
        reconnect: Option<Reconnect>,
        split: Option<(usize, Axis)>,
        secret: Entity<TextInput>,
        secondary_secret: Option<Entity<TextInput>>,
        credentials: HashMap<gpui::EntityId, CredentialState>,
        auto_connect: bool,
        remember: bool,
        tunnel: Option<Box<TunnelAuth>>,
    },
    Trust(KnownHosts),
    Loading,
    Help,
}

struct TunnelAuth {
    profile: Profile,
    secret: Entity<TextInput>,
    remember: bool,
}

#[derive(Clone, Copy)]
enum DragTarget {
    Split(usize),
    Panel {
        panel: DockPanel,
        start_x: Pixels,
        start_width: f32,
    },
}
#[derive(Clone, Copy)]
enum LeaveAction {
    CloseModal,
    CloseWindow,
    ContinueSync,
    Retry(diagnosis::ReviewedAttempt),
    Exit,
}

pub struct Workspace {
    config: AppConfig,
    local: rustterm::config::WorkspaceState,
    path: PathBuf,
    paths: rustterm::config::AppPaths,
    _lock: ConfigLock,
    #[cfg(windows)]
    activation: Option<crate::app::instance_activation::Registration>,
    primary: tab_windows::SessionWindow,
    detached: BTreeMap<gpui::WindowId, tab_windows::SessionWindow>,
    opening_initial_tabs: bool,
    save_confirmation: Option<gpui::Task<()>>,
    panes: pane_store::Panes,
    last_visited_pane: Option<usize>,
    // Quick open can move focus to another window before key-up.
    navigation_keys: std::rc::Rc<ShortcutKeys>,
    pane_profiles: targets::PaneProfiles,
    session_names: session_names::SessionNames,
    next_id: usize,
    notices: status::Notices,
    command_notices: Vec<crate::app::pane::CommandCompletion>,
    confirming_close: bool,
    library_folds: sidebar::LibraryFolds,
    library_cache: sidebar::LibraryCache,
    config_writer: persistence::ConfigWriter,
    layout_writer: layout_storage::LayoutWriter,
    _bounds: Subscription,
    #[cfg(windows)]
    window_placement: super::window_placement::Tracker,
    modal_generation: usize,
    closing: bool,
    pending_credentials: usize,
    pending_credential_writes: HashMap<Uuid, CredentialRef>,
    credential_cleanup: HashSet<CredentialRef>,
    persisted_credentials: HashSet<CredentialRef>,
    session_filter: Entity<TextInput>,
    _filter_subscription: Subscription,
    settings_position: dialogs::SettingsPosition,
    connection_type: Option<crate::app::connection_kind::ConnectionKind>,
    connection_query: String,
    resources: resources::Resources,
    ports: ports::Ports,
    library_selection: Option<sidebar::LibraryItem>,
    library_filter_origin: Option<sidebar::LibraryPosition>,
    library_search: sidebar::LibrarySearch,
    sidebar_focus: FocusHandle,
    sidebar_scroll: sidebar::LibraryScroll,
    library_drag: Option<gpui::WeakEntity<sidebar::LibraryDragPreview>>,
    sidebar_visible: bool,
    sidebar_overlay_requested: bool,
    modal_observer: Option<Subscription>,
    modal_saving: bool,
    lock_screen: locking::LockState,
    git_sync: git_sync::GitSync,
    probe_auth: authentication::Authentication,
    recovery: recovery::Recovery,
    updates: Entity<crate::app::updates::Updates>,
    updates_subscription: Subscription,
    modal_action_subscription: Option<Subscription>,
    exit_update: ExitUpdate,
}
impl Workspace {
    pub fn new(
        config: AppConfig,
        paths: rustterm::config::AppPaths,
        lock: ConfigLock,
        mut startup: Startup,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        crate::app::ui::RenderPolicy::install(window, cx);
        crate::app::window_frame::WindowFrame::new(window).configure(window);
        set_language(config.settings.language);
        Session::set_global_history_budget(config.settings.global_history_bytes);
        let bounds = cx.observe_window_bounds(window, |this, window, cx| {
            this.record_window_bounds(window, cx);
            cx.notify();
        });
        let persisted_credentials = config.credential_references().collect();
        let session_filter = cx.new(|cx| {
            let mut input = TextInput::new(i18n_key::WORKSPACE_FILTER_CONNECTIONS, false, cx);
            input.set_compact(true, cx);
            input.set_borderless(true, cx);
            input
        });
        let filter_subscription =
            cx.subscribe(&session_filter, |this, field, event, cx| match event {
                InputEvent::Changed => this.apply_connection_filter(this.connection_type, cx),
                InputEvent::Rejected(message) => {
                    this.library_selection = None;
                    field.update(cx, |input, cx| input.show_rejection(message, cx));
                    cx.notify();
                }
                InputEvent::Submit => {}
            });
        let window_state = WindowState::new(window, &paths);
        #[cfg(windows)]
        {
            let mut displays = window_state.visibility.subscribe_displays();
            cx.spawn(async move |this, cx| {
                while displays.changed().await.is_ok() {
                    if this
                        .update(cx, |this, cx| {
                            if this.window_placement.invalidate_displays() {
                                cx.notify();
                            }
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .detach();
        }
        #[cfg(target_os = "linux")]
        Self::observe_monitor_failure(cx.weak_entity(), &window_state, window, cx);
        let probe_auth =
            authentication::Authentication::new(None, window_state.prompts.clone(), cx);
        let lock_screen = locking::LockState::new(&config.app_lock, cx);
        let updates = cx.new(|cx| crate::app::updates::Updates::new(&config.settings, cx));
        let updates_subscription = cx.observe(&updates, |_, _, cx| cx.notify());
        cx.observe_global::<crate::app::rdp_view::staging::Staging>(|_, cx| cx.notify())
            .detach();
        let (local, state_status) = std::mem::take(&mut startup.workspace);
        let saved = local.snapshot.windows.first();
        window_state
            .rdp_toolbar_position
            .set(saved.and_then(|window| window.rdp_toolbar_position));
        let panels = saved
            .and_then(|window| window.panels)
            .unwrap_or_else(|| config.settings.panel_defaults());
        let mut this = Self {
            local,
            updates,
            updates_subscription,
            modal_action_subscription: None,
            exit_update: startup.exit_update.clone(),
            config,
            path: paths.config.clone(),
            #[cfg(windows)]
            activation: crate::app::window_controls::native_handle(window).and_then(|hwnd| {
                crate::app::instance_activation::Registration::new(hwnd, &paths.config)
            }),
            paths,
            _lock: lock,
            primary: tab_windows::SessionWindow::new(window_state, panels, cx),
            detached: BTreeMap::new(),
            opening_initial_tabs: false,
            save_confirmation: None,
            panes: Default::default(),
            last_visited_pane: None,
            navigation_keys: Default::default(),
            pane_profiles: targets::PaneProfiles::default(),
            session_names: session_names::SessionNames::default(),
            next_id: 1,
            notices: Default::default(),
            command_notices: Vec::new(),
            confirming_close: false,
            library_folds: Default::default(),
            library_cache: Default::default(),
            config_writer: Default::default(),
            layout_writer: Default::default(),
            _bounds: bounds,
            #[cfg(windows)]
            window_placement: super::window_placement::Tracker::default(),
            modal_generation: 0,
            closing: false,
            pending_credentials: 0,
            pending_credential_writes: HashMap::new(),
            credential_cleanup: HashSet::new(),
            persisted_credentials,
            session_filter,
            _filter_subscription: filter_subscription,
            settings_position: Default::default(),
            connection_type: None,
            connection_query: String::new(),
            resources: resources::Resources::default(),
            ports: ports::Ports::default(),
            library_selection: None,
            library_filter_origin: None,
            library_search: sidebar::LibrarySearch::new(window, cx),
            sidebar_focus: cx.focus_handle(),
            sidebar_scroll: sidebar::LibraryScroll::default(),
            library_drag: None,
            sidebar_visible: false,
            sidebar_overlay_requested: false,
            modal_observer: None,
            modal_saving: false,
            lock_screen,
            git_sync: git_sync::GitSync::default(),
            probe_auth,
            recovery: recovery::Recovery::default(),
        };
        this.primary.ui.placement =
            super::window_placement::capture(window, this.local.snapshot.main_placement(), cx);
        this.initialize_workspace_storage(state_status);
        this.initialize_lock(startup, window, cx);
        this.start_port_sync(cx);
        let weak = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            weak.update(cx, |this, cx| this.request_window_close(window, cx))
                .unwrap_or(true)
        });
        this
    }
    fn id(&mut self) -> usize {
        let id = self.next_id;
        self.next_id += 1;
        id
    }
}
