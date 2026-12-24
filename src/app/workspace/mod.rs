mod activity;
mod auth_fields;
mod authentication;
mod chrome;
pub(super) use chrome::tab_drag::pane_grip;
mod closing;
mod command_notice;
mod connection_kind;
mod connections;
mod diagnosis;
mod dialogs;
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
pub(super) mod test_support;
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
    panes: HashMap<usize, Pane>,
    pane_ui: HashMap<usize, window_ui::PaneUi>,
    last_visited_pane: Option<usize>,
    pane_profiles: targets::PaneProfiles,
    session_names: session_names::SessionNames,
    subscriptions: HashMap<usize, Subscription>,
    next_id: usize,
    notices: status::Notices,
    command_notices: Vec<crate::app::pane::CommandCompletion>,
    confirming_close: bool,
    library_folds: sidebar::LibraryFolds,
    saving: bool,
    save_failed: bool,
    last_save_error: Option<Message>,
    diagnostic_states: HashMap<usize, &'static str>,
    save_again: bool,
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
    files: HashMap<usize, Entity<FileTransferView>>,
    files_subscriptions: HashMap<usize, Subscription>,
    connection_type: Option<connection_kind::ConnectionKind>,
    command_views: HashMap<usize, Entity<CommandHistoryView>>,
    command_subscriptions: HashMap<usize, Subscription>,
    resources: resources::Resources,
    ports: ports::Ports,
    library_selection: Option<sidebar::LibraryItem>,
    library_filter_origin: Option<sidebar::LibraryPosition>,
    library_search: sidebar::LibrarySearch,
    sidebar_focus: FocusHandle,
    sidebar_scroll: gpui::ScrollHandle,
    sidebar_visible: bool,
    sidebar_overlay_requested: bool,
    modal_observer: Option<Subscription>,
    modal_saving: bool,
    lock_screen: locking::LockState,
    git_sync: git_sync::GitSync,
    probe_auth: authentication::Authentication,
    session_auth: HashMap<usize, authentication::Authentication>,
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
        let filter_subscription = Self::subscribe_hosted(
            |ws| Some(ws.primary.state.handle),
            &session_filter,
            cx,
            |this, _, event, window, cx| {
                if matches!(event, InputEvent::Changed) {
                    this.connection_filter_changed(cx);
                    return;
                }
                if matches!(event, InputEvent::Submit)
                    && !this.lock_screen.locked
                    && this.primary.ui.dialog.modal.is_none()
                    && !this.session_filter.read(cx).is_composing()
                {
                    let profile = this.selected_filtered_profile(cx);
                    if let Some(profile) = profile {
                        this.open_or_focus_profile(profile, window, cx);
                    }
                }
                cx.notify();
            },
        );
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
            panes: HashMap::new(),
            pane_ui: HashMap::new(),
            last_visited_pane: None,
            pane_profiles: targets::PaneProfiles::default(),
            session_names: session_names::SessionNames::default(),
            subscriptions: HashMap::new(),
            next_id: 1,
            notices: Default::default(),
            command_notices: Vec::new(),
            confirming_close: false,
            library_folds: Default::default(),
            saving: false,
            save_failed: false,
            last_save_error: None,
            diagnostic_states: HashMap::new(),
            save_again: false,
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
            files: HashMap::new(),
            files_subscriptions: HashMap::new(),
            connection_type: None,
            command_views: HashMap::new(),
            command_subscriptions: HashMap::new(),
            resources: resources::Resources::default(),
            ports: ports::Ports::default(),
            library_selection: None,
            library_filter_origin: None,
            library_search: sidebar::LibrarySearch::new(window, cx),
            sidebar_focus: cx.focus_handle(),
            sidebar_scroll: gpui::ScrollHandle::new(),
            sidebar_visible: false,
            sidebar_overlay_requested: false,
            modal_observer: None,
            modal_saving: false,
            lock_screen,
            git_sync: git_sync::GitSync::default(),
            probe_auth,
            session_auth: HashMap::new(),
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
    fn request_exit(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.confirm_exit(false, window, cx)
    }
    fn confirm_exit(&mut self, restart: bool, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.lock_screen.locked {
            return self.close_locked(window, cx);
        }
        if self.modal_saving || self.primary.ui.dialog.composing(cx) {
            return false;
        }
        if self.modal_dirty(cx) {
            // A detached window can request Quit, but only the primary window
            // can resolve its draft before the application-wide confirmation.
            let generation = self.modal_generation;
            self.in_workspace_window(
                self.primary.state.handle,
                window,
                cx,
                move |ws, window, cx| {
                    if ws.modal_generation == generation {
                        ws.request_leave_modal(LeaveAction::Exit, window, cx);
                    }
                },
            );
            return false;
        }
        self.primary.ui.menu.open = None;
        if self.confirming_close {
            return false;
        }
        // The quit dialog lists losses across the application. Hold each
        // window's gate until the user cancels or the exit transaction ends.
        let Some(permits) = self
            .hosts()
            .map(|host| host.state.prompts.acquire())
            .collect::<Option<Vec<_>>>()
        else {
            return false;
        };
        let still_valid = move || permits.iter().all(|permit| permit.is_valid());
        self.confirming_close = true;
        let response = self.exit_prompt(cx).map(|prompt| prompt.ask(window, cx));
        cx.spawn_in(window, async move |this, cx| {
            if let Some(response) = response
                && !response.await
            {
                let _ = this.update(cx, |this, _| {
                    this.confirming_close = false;
                });
                return;
            }
            let started = this
                .update(cx, |this, cx| {
                    if !still_valid() {
                        this.confirming_close = false;
                        cx.notify();
                        return false;
                    }
                    if this.capture_port_settings() || this.save_failed {
                        this.save(cx);
                    }
                    this.persist_workspace(cx);
                    this.flush_pending_workspace(cx);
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
                            && !this.workspace_saving()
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
                        this.primary.state.record("forced-application-exit", 0);
                    }
                    this.saving
                        || this.workspace_saving()
                        || this.save_failed
                        || this.pending_credentials > 0
                })
                .unwrap_or(false);
            if incomplete {
                let response = cx.update(|window, cx| {
                    if !still_valid() {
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
                if !confirmed || !still_valid() {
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
                    if still_valid() {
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
        let others = std::mem::take(&mut self.detached)
            .into_values()
            .map(|host| host.state.handle);
        for handle in std::iter::once(self.primary.state.handle).chain(others) {
            if handle != window.window_handle() {
                cx.defer(move |cx| {
                    let _ = handle.update(cx, |_, window, _| window.remove_window());
                });
            }
        }
        window.remove_window();
        true
    }
}
