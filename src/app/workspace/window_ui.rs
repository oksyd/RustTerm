//! Transient interaction state belongs to the window that received the input.
use super::{Axis, DragTarget, Menu, Modal, Workspace, menus, palette::Palette};
use gpui::{App, Bounds, FocusHandle, Pixels, Subscription, WeakFocusHandle, Window};
use rustterm::i18n::Message;

pub(super) struct MenuState {
    pub open: Option<Menu>,
    pub index: usize,
    pub focus: FocusHandle,
    pub scroll: gpui::ScrollHandle,
    pub submenu_scroll: gpui::ScrollHandle,
    pub button_bounds: [Option<Bounds<Pixels>>; menus::MENU_BUTTON_COUNT],
    pub anchor: gpui::Point<Pixels>,
}

impl MenuState {
    fn new(cx: &App) -> Self {
        Self {
            open: None,
            index: 0,
            focus: cx.focus_handle(),
            scroll: gpui::ScrollHandle::new(),
            submenu_scroll: gpui::ScrollHandle::new(),
            button_bounds: [None; menus::MENU_BUTTON_COUNT],
            anchor: gpui::Point::default(),
        }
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

pub(super) struct WindowUi {
    pub placement: Option<rustterm::config::WindowPlacement>,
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
}

impl WindowUi {
    pub(super) fn blocks_session_change(&self) -> bool {
        self.dialog.modal.is_some() || self.palette.is_open()
    }

    pub(super) fn suspend(&mut self) {
        self.menu.open = None;
        self.dragging = None;
        self.forget_focus();
        self.palette.hide();
    }

    pub(super) fn new(host: gpui::AnyWindowHandle, cx: &mut gpui::Context<Workspace>) -> Self {
        Self {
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
        }
    }

    pub(super) fn forget_focus(&mut self) {
        self.return_focus = None;
    }
}

impl Workspace {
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
        self.main_ui.palette.invalidate_connections();
        for host in self.detached.values_mut() {
            host.ui.palette.invalidate_connections();
        }
    }

    pub(super) fn ui_for(&self, window: &Window) -> &WindowUi {
        self.ui_for_id(window.window_handle().window_id())
    }

    pub(super) fn ui_for_id(&self, id: gpui::WindowId) -> &WindowUi {
        self.detached
            .get(&id)
            .map_or(&self.main_ui, |host| &host.ui)
    }

    pub(super) fn ui_for_mut(&mut self, window: &Window) -> &mut WindowUi {
        self.detached
            .get_mut(&window.window_handle().window_id())
            .map_or(&mut self.main_ui, |host| &mut host.ui)
    }

    pub(super) fn remember_popup_focus(&mut self, window: &Window, cx: &App) {
        let pane = self.window_focus(window);
        let state = self.ui_for_mut(window);
        if state.return_focus.is_none() {
            state.return_focus = window.focused(cx).map(|focus| (pane, focus.downgrade()));
        }
    }

    pub(super) fn restore_popup_focus(&mut self, window: &mut Window, cx: &App) {
        let previous = self.ui_for_mut(window).return_focus.take();
        if let Some((pane, focus)) = previous
            && !self.lock_screen.locked
            && self.modal_in(window).is_none()
            && !self.authentication.read(cx).is_active()
            && self.window_focus(window) == pane
            && let Some(focus) = focus.upgrade()
            && self.ui_for(window).root.contains(&focus, window)
            && (self.sidebar_visible || !self.sidebar_focus.contains(&focus, window))
            && (!self.window_dock(window).overlay
                || self.window_dock(window).focus.contains(&focus, window))
        {
            focus.focus(window);
        } else {
            self.restore_focus(window, cx);
        }
    }
}
