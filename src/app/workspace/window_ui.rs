//! A pane travels with its session. Window chrome and popups stay with their host.
use super::{Axis, DragTarget, Menu, Modal, Pane, SessionTool, Workspace, menus, palette::Palette};
use gpui::{App, Bounds, FocusHandle, Pixels, Subscription, WeakFocusHandle, Window};
use rustterm::i18n::Message;

pub(super) struct MenuState {
    pub open: Option<Menu>,
    pub search: Option<menus::TabSearch>,
    pub index: usize,
    pub tracked: Option<menus::MenuAction>,
    pub focus: FocusHandle,
    pub scroll: gpui::ScrollHandle,
    pub submenu_scroll: gpui::ScrollHandle,
    pub button_bounds: [Option<Bounds<Pixels>>; menus::MENU_BUTTON_COUNT],
    pub anchor: gpui::Point<Pixels>,
}

impl MenuState {
    pub(super) fn close(&mut self) {
        self.open = None;
        self.search = None;
        self.tracked = None;
    }

    pub(super) fn scroll_for(&self, menu: Menu) -> &gpui::ScrollHandle {
        if matches!(menu, Menu::Child(_)) {
            &self.submenu_scroll
        } else {
            &self.scroll
        }
    }

    fn new(cx: &App) -> Self {
        Self {
            open: None,
            search: None,
            index: 0,
            tracked: None,
            focus: cx.focus_handle(),
            scroll: gpui::ScrollHandle::new(),
            submenu_scroll: gpui::ScrollHandle::new(),
            button_bounds: [None; menus::MENU_BUTTON_COUNT],
            anchor: gpui::Point::default(),
        }
    }

    pub(super) fn select(&mut self, index: usize, action: menus::MenuAction) {
        self.index = index;
        self.tracked = match action {
            menus::MenuAction::ActivateTab { .. }
            | menus::MenuAction::ShowTransfers(_)
            | menus::MenuAction::DisconnectDesktop(_)
            | menus::MenuAction::ReconnectDesktop(_)
            | menus::MenuAction::ReviewRdpFiles
            | menus::MenuAction::ShowNotice { .. }
            | menus::MenuAction::ReopenClosedTab(_) => Some(action),
            _ => None,
        };
    }
}

pub(super) struct DialogState {
    pub modal: Option<Modal>,
    pub error: Option<Message>,
    pub focus: FocusHandle,
    pub subscriptions: Vec<Subscription>,
    pub inputs_bound: Option<Vec<gpui::EntityId>>,
    pub cancel: FocusHandle,
    pub scroll: gpui::ScrollHandle,
    pub save: FocusHandle,
}

impl DialogState {
    fn new(cx: &App) -> Self {
        Self {
            modal: None,
            error: None,
            focus: cx.focus_handle(),
            subscriptions: Vec::new(),
            inputs_bound: None,
            cancel: cx.focus_handle(),
            scroll: gpui::ScrollHandle::new(),
            save: cx.focus_handle(),
        }
    }
    pub(super) fn reset(&mut self) {
        self.modal = None;
        self.error = None;
        self.inputs_bound = None;
        self.scroll = gpui::ScrollHandle::new();
        self.subscriptions.clear();
    }
}

#[derive(Default)]
pub(super) struct PaneUi {
    pub last_visit: Option<std::time::Instant>,
    pub attempt: Option<crate::app::connection_progress::Attempt>,
    pub login_saves: std::collections::HashMap<rustterm::config::Uuid, gpui::Task<()>>,
    input: Option<WeakFocusHandle>,
    pub tool: Option<SessionTool>,
    tool_input: Option<WeakFocusHandle>,
}

impl PaneUi {
    pub fn select_tool(&mut self, tool: Option<SessionTool>) {
        self.tool = tool;
        self.tool_input = None;
    }
}

struct FocusRestore {
    root: WeakFocusHandle,
    input: WeakFocusHandle,
}

impl FocusRestore {
    fn validate(self, window: &mut Window, cx: &mut App) {
        if let Some(input) = self.input.upgrade()
            && input.is_focused(window)
            && let Some(root) = self.root.upgrade()
            && !root.contains(&input, window)
        {
            root.focus(window, cx);
        }
    }
}

pub(super) struct WindowUi {
    pub placement: Option<rustterm::config::WindowPlacement>,
    pub panels: rustterm::config::WindowPanels,
    pub dialog: DialogState,
    pub menu: MenuState,
    pub palette: Palette,
    pub root: FocusHandle,
    pub switcher: FocusHandle,
    pub compact: bool,
    pub area: (f32, f32),
    pub dragging: Option<DragTarget>,
    pub split_bounds: std::collections::HashMap<usize, (Axis, Bounds<Pixels>)>,
    return_focus: Option<(usize, WeakFocusHandle)>,
    presented_pane: Option<usize>,
    pending_focus: Option<FocusRestore>,
}

impl WindowUi {
    pub(super) fn blocks_session_change(&self) -> bool {
        self.dialog.modal.is_some() || self.palette.is_open()
    }

    pub(super) fn suspend(&mut self) {
        self.menu.close();
        self.dragging = None;
        self.forget_focus();
        self.pending_focus = None;
        if !self.palette.editing_command() {
            self.palette.hide();
        }
    }

    pub(super) fn new(
        host: gpui::AnyWindowHandle,
        panels: rustterm::config::WindowPanels,
        cx: &mut gpui::Context<Workspace>,
    ) -> Self {
        Self {
            panels,
            placement: None,
            menu: MenuState::new(cx),
            dialog: DialogState::new(cx),
            palette: Palette::new(host, cx),
            root: cx.focus_handle(),
            switcher: cx.focus_handle(),
            compact: false,
            area: (0., 0.),
            dragging: None,
            split_bounds: Default::default(),
            return_focus: None,
            presented_pane: None,
            pending_focus: None,
        }
    }

    pub(super) fn forget_focus(&mut self) {
        self.return_focus = None;
    }
}

impl Workspace {
    // GPUI containment describes the last rendered frame, even after the tab
    // order has changed. Never attribute its focus to the incoming session.
    pub(super) fn remember_pane_input(&mut self, window: &Window, cx: &App) {
        let Some(id) = self.ui_for(window).presented_pane else {
            return;
        };
        let Some(input) = window.focused(cx) else {
            return;
        };
        let dock = self.window_dock(window);
        if dock.tool_for(id).is_some() && dock.focus.contains(&input, window) {
            self.pane_ui.entry(id).or_default().tool_input = Some(input.downgrade());
        } else if let Some(pane) = self.panes.get(&id)
            && !matches!(pane, Pane::Rdp(_) | Pane::PveConsole(_))
            && pane.focus_handle(cx).contains(&input, window)
        {
            let saved = self.pane_ui.entry(id).or_default();
            saved.tool_input = None;
            saved.input = (pane.focus_handle(cx) != &input).then(|| input.downgrade());
        }
    }

    // Unlike tab history, quick open spans windows and individual split panes.
    fn record_pane_visit(&mut self, pane: usize, window: &Window) {
        if self.last_visited_pane != Some(pane)
            && window.is_window_active()
            && !self.lock_screen.locked
            && self.panes.contains_key(&pane)
        {
            self.last_visited_pane = Some(pane);
            self.pane_ui.entry(pane).or_default().last_visit = Some(std::time::Instant::now());
        }
    }

    pub(super) fn activate_pane(&mut self, window: &mut Window, cx: &mut App) {
        self.remember_pane_input(window, cx);
        self.sync_tool_selection(window, cx);
        if self.focus_foreground(window, cx) {
            return;
        }
        let id = self.window_focus(window);
        self.record_pane_visit(id, window);
        let tool = self
            .pane_ui
            .get_mut(&id)
            .and_then(|ui| ui.tool_input.take());
        let (root, input) = if self.window_dock(window).tool_for(id).is_some()
            && let Some(tool) = tool
        {
            (self.window_dock(window).focus.clone(), Some(tool))
        } else {
            let input = self.pane_ui.get_mut(&id).and_then(|ui| ui.input.take());
            (self.session_focus(window, cx), input)
        };
        if let Some(input) = input.and_then(|input| input.upgrade()) {
            input.focus(window, cx);
            let pending = FocusRestore {
                root: root.downgrade(),
                input: input.downgrade(),
            };
            self.ui_for_mut(window).pending_focus = Some(pending);
        } else {
            root.focus(window, cx);
        }
    }

    pub(super) fn present_pane(&mut self, window: &mut Window, cx: &mut App) {
        let pane = self.window_focus(window);
        self.record_pane_visit(pane, window);
        let state = self.ui_for_mut(window);
        state.presented_pane = Some(pane);
        if let Some(restore) = state.pending_focus.take() {
            // Defer from render so containment sees the incoming dispatch tree.
            // A newer click or popup always wins over a saved focus request.
            window.defer(cx, move |window, cx| restore.validate(window, cx));
        }
    }

    pub(super) fn record_window_bounds(&mut self, window: &Window, cx: &mut gpui::Context<Self>) {
        let ui = self.ui_for_mut(window);
        if let Some(placement) =
            crate::app::window_placement::capture(window, ui.placement.as_ref(), cx)
            && ui.placement.as_ref() != Some(&placement)
        {
            ui.placement = Some(placement);
            self.schedule_workspace_persistence(cx);
        }
    }

    pub(super) fn invalidate_connection_results(&mut self) {
        self.primary.ui.palette.invalidate_connections();
        for host in self.detached.values_mut() {
            host.ui.palette.invalidate_connections();
        }
    }

    pub(super) fn ui_for(&self, window: &Window) -> &WindowUi {
        &self.host(window).ui
    }

    pub(super) fn ui_for_mut(&mut self, window: &Window) -> &mut WindowUi {
        &mut self.host_mut(window).ui
    }

    pub(super) fn remember_popup_focus(&mut self, window: &Window, cx: &App) {
        let pane = self.window_focus(window);
        let state = self.ui_for_mut(window);
        if state.return_focus.is_none() {
            state.return_focus = window.focused(cx).map(|focus| (pane, focus.downgrade()));
        }
    }

    pub(super) fn restore_popup_focus(&mut self, window: &mut Window, cx: &mut App) {
        let previous = self.ui_for_mut(window).return_focus.take();
        if let Some((pane, focus)) = previous
            && !self.lock_screen.locked
            && self.modal_in(window).is_none()
            && self.active_authentication(window, cx).is_none()
            && self.window_focus(window) == pane
            && let Some(focus) = focus.upgrade()
            && self.ui_for(window).root.contains(&focus, window)
            && (self.sidebar_visible || !self.sidebar_focus.contains(&focus, window))
            && (!self.window_dock(window).overlay
                || self.window_dock(window).focus.contains(&focus, window))
        {
            focus.focus(window, cx);
        } else {
            self.restore_focus(window, cx);
        }
    }
}
