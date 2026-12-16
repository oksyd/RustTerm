mod activity;
mod auth_fields;
mod chrome;
mod closing;
mod command_notice;
mod connection_kind;
mod connections;
mod dialogs;
mod docker;
mod editing;
mod git_sync;
mod layout;
mod locking;
mod menus;
mod palette;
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
mod test_support;
mod transfers;
mod utilities;
mod window_ui;

use crate::app::command_view::CommandHistoryView;
use crate::app::file_transfer::FileTransferView;
use crate::app::forms::{Fields, ProfileForm, SettingsForm};
use crate::app::interaction::WindowState;
use crate::app::layout::{Axis, DockPanel, PaneNode};
use crate::app::pane::{Pane, SessionTool};
use crate::app::text_input::{InputEvent, TextInput};
use crate::app::{ExitUpdate, Startup, UpdateAction, diagnostics};
use gpui::prelude::*;
use gpui::{Context, Entity, FocusHandle, Pixels, PromptLevel, Subscription, Window};
use menus::Menu;
use rustterm::config::{AppConfig, ConfigLock, CredentialRef, KnownHosts, Profile, Uuid};
use rustterm::i18n::messages as i18n_key;
use rustterm::i18n::{Message, set_language, tr};
use rustterm::session::Session;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::time::Duration;

struct Tab {
    id: usize,
    title: String,
    pinned: bool,
    layout: PaneNode,
    focused: usize,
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
    Profile(Entity<ProfileForm>),
    Settings(Entity<SettingsForm>),
    Group {
        editing: Option<Uuid>,
        parent: Option<Uuid>,
        fields: Fields,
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
    ContinueSync,
    Exit,
}

pub struct Workspace {
    config: AppConfig,
    path: PathBuf,
    paths: rustterm::config::AppPaths,
    _lock: ConfigLock,
    #[cfg(windows)]
    activation: Option<crate::app::instance_activation::Registration>,
    tabs: Vec<Tab>,
    main_window: gpui::AnyWindowHandle,
    detached: BTreeMap<gpui::WindowId, tab_windows::DetachedTabs>,
    tab_history: tab_history::TabHistory,
    opening_initial_tabs: bool,
    collapsed_tab_groups: HashSet<Uuid>,
    tab_group_colors: tab_groups::TabGroupColors,
    save_confirmation: Option<gpui::Task<()>>,
    panes: HashMap<usize, Pane>,
    pane_profiles: targets::PaneProfiles,
    session_names: session_names::SessionNames,
    subscriptions: HashMap<usize, Subscription>,
    active: usize,
    focused: usize,
    next_id: usize,
    notices: status::Notices,
    command_notices: Vec<crate::app::pane::CommandCompletion>,
    confirming_close: bool,
    collapsed: HashSet<Uuid>,
    saving: bool,
    save_failed: bool,
    last_save_error: Option<Message>,
    diagnostic_states: HashMap<usize, &'static str>,
    save_again: bool,
    _bounds: Subscription,
    #[cfg(windows)]
    window_placement: super::window_placement::Tracker,
    window_state: WindowState,
    modal_generation: usize,
    closing: bool,
    pending_credentials: usize,
    pending_credential_writes: HashMap<Uuid, CredentialRef>,
    credential_cleanup: HashSet<CredentialRef>,
    persisted_credentials: HashSet<CredentialRef>,
    session_filter: Entity<TextInput>,
    _filter_subscription: Subscription,
    main_ui: window_ui::WindowUi,
    dock: utilities::SessionDock,
    settings_position: dialogs::SettingsPosition,
    files: HashMap<usize, Entity<FileTransferView>>,
    files_subscriptions: HashMap<usize, Subscription>,
    connection_type: Option<connection_kind::ConnectionKind>,
    command_views: HashMap<usize, Entity<CommandHistoryView>>,
    command_subscriptions: HashMap<usize, Subscription>,
    resources: resources::Resources,
    docker: docker::Dockers,
    ports: ports::Ports,
    library_selection: Option<sidebar::LibraryItem>,
    library_search: sidebar::LibrarySearch,
    sidebar_focus: FocusHandle,
    sidebar_scroll: gpui::ScrollHandle,
    sidebar_visible: bool,
    sidebar_overlay_requested: bool,
    zoomed: Option<usize>,
    immersive_rdp: Option<usize>,
    modal_observer: Option<Subscription>,
    modal_saving: bool,
    lock_screen: locking::LockState,
    git_sync: git_sync::GitSync,
    authentication: Entity<crate::app::auth_prompt::AuthPrompt>,
    _authentication_subscription: Subscription,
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
        startup: Startup,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        crate::app::window_frame::WindowFrame::new(window).configure(window);
        set_language(config.settings.language);
        Session::set_global_history_budget(config.settings.global_history_bytes);
        let bounds = cx.observe_window_bounds(window, |this, window, cx| {
            this.record_window_bounds(window, cx);
            let tiled = matches!(
                window.window_decorations(),
                gpui::Decorations::Client { tiling } if tiling.is_tiled()
            );
            if !window.is_fullscreen() && !window.is_maximized() && !tiled {
                // Persist the full surface size, matching WindowOptions at startup.
                let size = window.viewport_size();
                this.config.settings.window_width = f32::from(size.width).clamp(480., 16384.);
                this.config.settings.window_height = f32::from(size.height).clamp(300., 16384.);
            }
            cx.notify();
        });
        let persisted_credentials = config
            .profiles
            .iter()
            .flat_map(Profile::credential_references)
            .collect();
        let session_filter = cx.new(|cx| {
            let mut input = TextInput::new(i18n_key::WORKSPACE_FILTER_CONNECTIONS, false, cx);
            input.set_compact(true, cx);
            input.set_borderless(true, cx);
            input
        });
        let filter_subscription =
            cx.subscribe_in(&session_filter, window, |this, _, event, window, cx| {
                if matches!(event, InputEvent::Submit)
                    && !this.lock_screen.locked
                    && this.main_ui.dialog.modal.is_none()
                    && !this.session_filter.read(cx).is_composing()
                {
                    let profile = this.selected_filtered_profile(cx);
                    if let Some(profile) = profile {
                        this.open_or_focus_profile(profile, window, cx);
                    }
                }
                cx.notify();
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
        let authentication =
            cx.new(|cx| crate::app::auth_prompt::AuthPrompt::new(window_state.clone(), window, cx));
        let authentication_subscription =
            cx.subscribe_in(&authentication, window, |this, prompt, _, window, cx| {
                if prompt.read(cx).is_active() {
                    this.main_ui.menu.open = None;
                } else {
                    this.restore_focus(window, cx);
                }
                cx.notify();
            });
        let lock_screen = locking::LockState::new(&config.app_lock, window, cx);
        let updates = cx.new(|cx| crate::app::updates::Updates::new(&config.settings, cx));
        let updates_subscription = cx.observe(&updates, |_, _, cx| cx.notify());
        let mut this = Self {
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
            tabs: Vec::new(),
            main_window: window.window_handle(),
            detached: BTreeMap::new(),
            tab_history: Default::default(),
            opening_initial_tabs: false,
            collapsed_tab_groups: HashSet::new(),
            tab_group_colors: tab_groups::TabGroupColors::default(),
            save_confirmation: None,
            panes: HashMap::new(),
            pane_profiles: targets::PaneProfiles::default(),
            session_names: session_names::SessionNames::default(),
            subscriptions: HashMap::new(),
            active: 0,
            focused: 0,
            next_id: 1,
            notices: Default::default(),
            command_notices: Vec::new(),
            confirming_close: false,
            collapsed: HashSet::new(),
            saving: false,
            save_failed: false,
            last_save_error: None,
            diagnostic_states: HashMap::new(),
            save_again: false,
            _bounds: bounds,
            #[cfg(windows)]
            window_placement: super::window_placement::Tracker::default(),
            window_state,
            modal_generation: 0,
            closing: false,
            pending_credentials: 0,
            pending_credential_writes: HashMap::new(),
            credential_cleanup: HashSet::new(),
            persisted_credentials,
            session_filter,
            _filter_subscription: filter_subscription,
            main_ui: window_ui::WindowUi::new(window.window_handle(), cx),
            dock: utilities::SessionDock::new(cx),
            settings_position: Default::default(),
            files: HashMap::new(),
            files_subscriptions: HashMap::new(),
            connection_type: None,
            command_views: HashMap::new(),
            command_subscriptions: HashMap::new(),
            resources: resources::Resources::default(),
            docker: docker::Dockers::default(),
            ports: ports::Ports::default(),
            library_selection: None,
            library_search: sidebar::LibrarySearch::new(window, cx),
            sidebar_focus: cx.focus_handle(),
            sidebar_scroll: gpui::ScrollHandle::new(),
            sidebar_visible: false,
            sidebar_overlay_requested: false,
            zoomed: None,
            immersive_rdp: None,
            modal_observer: None,
            modal_saving: false,
            lock_screen,
            git_sync: git_sync::GitSync::default(),
            authentication,
            _authentication_subscription: authentication_subscription,
            recovery: recovery::Recovery::default(),
        };
        this.main_ui.placement =
            super::window_placement::capture(window, this.config.workspace.main_placement(), cx);
        this.initialize_lock(startup, window, cx);
        this.start_port_sync(cx);
        let weak = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            weak.update(cx, |this, cx| this.request_exit(window, cx))
                .unwrap_or(true)
        });
        this
    }
    fn id(&mut self) -> usize {
        let id = self.next_id;
        self.next_id += 1;
        id
    }
    fn request_exit(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.confirm_exit(false, window, cx)
    }
    fn confirm_exit(&mut self, restart: bool, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.lock_screen.locked {
            return self.close_locked(window, cx);
        }
        if self.modal_saving || self.main_ui.dialog.composing(cx) {
            return false;
        }
        if self.modal_dirty(cx) {
            self.request_leave_modal(LeaveAction::Exit, window, cx);
            return false;
        }
        self.main_ui.menu.open = None;
        if self.confirming_close {
            return false;
        }
        let running = self.panes.values().filter(|p| p.is_running(cx)).count();
        let Some(permit) = self.window_state.prompts.acquire() else {
            return false;
        };
        self.confirming_close = true;
        let files_busy = self
            .files
            .values()
            .any(|files| files.read(cx).is_busy() || files.read(cx).has_pending_name());
        let unsaved = self.panes.values().any(|pane| pane.has_unsaved_changes(cx));
        let response = (running > 0 || files_busy || unsaved).then(|| {
            window.prompt(
                PromptLevel::Warning,
                &rustterm::trf!(i18n_key::WORKSPACE_END_RUNNING_SESSIONS_AND_QUIT, running = running),
                Some(tr(i18n_key::REDIS_ALL_CONNECTIONS_AND_TRANSFERS_WILL_CLOSE_UNSAVED_DATA_EDITS_WILL)),
                &[tr(i18n_key::COMMON_CANCEL), tr(i18n_key::WORKSPACE_QUIT)],
                cx,
            )
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Some(response) = response
                && response.await != Ok(1)
            {
                let _ = this.update(cx, |this, _| {
                    this.confirming_close = false;
                });
                return;
            }
            let started = this
                .update(cx, |this, cx| {
                    if !permit.is_valid() {
                        this.confirming_close = false;
                        cx.notify();
                        return false;
                    }
                    this.capture_port_settings();
                    this.persist_workspace(cx);
                    this.closing = true;
                    this.ports.registry.stop_all();
                    this.files.clear();
                    this.files_subscriptions.clear();
                    this.dismiss_modal(cx);
                    let mut runs = 0;
                    let mut snapshots = 0;
                    for pane in this.panes.values() {
                        if let Pane::Terminal(view) = pane {
                            let (count, generated) = view.read(cx).metrics();
                            runs += count;
                            snapshots += generated;
                        }
                        pane.close(cx);
                    }
                    diagnostics::metrics(&this.paths.logs(), this.panes.len(), runs, snapshots);
                    this.save(cx);
                    cx.notify();
                    true
                })
                .unwrap_or(false);
            if !started {
                return;
            }
            for _ in 0..60 {
                gpui::Timer::after(Duration::from_millis(100)).await;
                if this
                    .update(cx, |this, cx| {
                        !this.saving
                            && this.pending_credentials == 0
                            && this.panes.values().all(|p| !p.is_running(cx))
                    })
                    .unwrap_or(true)
                {
                    break;
                }
            }
            let incomplete = this
                .update(cx, |this, cx| {
                    let forced = this.panes.values().any(|p| p.is_running(cx));
                    if forced {
                        this.window_state.record("forced-application-exit", 0);
                    }
                    this.saving || this.save_failed || this.pending_credentials > 0
                })
                .unwrap_or(false);
            if incomplete {
                let response = cx.update(|window, cx| {
                    if !permit.is_valid() {
                        return None;
                    }
                    Some(window.prompt(
                        PromptLevel::Warning,
                        tr(i18n_key::WORKSPACE_SOME_SAVE_OPERATIONS_ARE_STILL_UNCONFIRMED),
                        Some(tr(
                            i18n_key::WORKSPACE_GO_BACK_TO_REVIEW_ERRORS_AND_RETRY_QUITTING_NOW_MAY,
                        )),
                        &[
                            tr(i18n_key::WORKSPACE_GO_BACK),
                            tr(i18n_key::WORKSPACE_QUIT_ANYWAY),
                        ],
                        cx,
                    ))
                });
                let confirmed = match response {
                    Ok(Some(response)) => response.await == Ok(1),
                    _ => false,
                };
                if !confirmed || !permit.is_valid() {
                    let _ = this.update(cx, |this, cx| {
                        this.confirming_close = false;
                        this.closing = false;
                        cx.notify();
                    });
                    return;
                }
            }
            let _ = cx.update(|window, cx| {
                this.update(cx, |this, cx| {
                    if permit.is_valid() {
                        this.finish_exit(restart, window, cx);
                    } else {
                        this.confirming_close = false;
                        this.closing = false;
                        cx.notify();
                    }
                })
            });
        })
        .detach();
        false
    }

    fn finish_exit(&mut self, restart: bool, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.try_finish_exit(restart, window, cx) {
            return true;
        }
        // The install may have started while we were confirming or saving.
        // Resume this confirmed exit when the updater reports completion.
        self.confirming_close = true;
        if self.lock_screen.locked {
            self.lock_screen.error = Some(i18n_key::UPDATES_BUSY_EXIT.into());
        } else {
            self.notices
                .report(NoticeSource::Workspace, i18n_key::UPDATES_BUSY_EXIT.into());
        }
        self.updates_subscription =
            cx.observe_in(&self.updates, window, move |this, _, window, cx| {
                if !this.try_finish_exit(restart, window, cx) {
                    cx.notify();
                }
            });
        cx.notify();
        false
    }

    fn try_finish_exit(
        &mut self,
        restart: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let updates = self.updates.read(cx);
        if !updates.prepare_exit() {
            return false;
        }
        if let Some(installation) = &updates.installation
            && let Some(action) = UpdateAction::on_close(installation.is_portable(), restart)
        {
            *self.exit_update.borrow_mut() = Some((action, installation.clone()));
        }
        #[cfg(windows)]
        drop(self.activation.take());
        // The workspace owns all sessions. After the confirmed exit, release
        // every native window so the app's final-window hook can terminate.
        for (_, host) in std::mem::take(&mut self.detached) {
            let handle = host.handle;
            cx.defer(move |cx| {
                let _ = handle.update(cx, |_, window, _| window.remove_window());
            });
        }
        window.remove_window();
        true
    }
}
