use super::{Menu, MenuAction, MenuItem};
use crate::app::ui::{Icon, icon};
use crate::app::{pane::Pane, ui, window_frame::WindowFrame, workspace::Workspace};
use gpui::{
    AnyElement, Bounds, Context, MouseButton, Pixels, Point, Size, Window, div, point, prelude::*,
    px, rgb, size,
};
use rustterm::i18n::messages as i18n_key;
use rustterm::i18n::tr;

const ROW_HEIGHT: f32 = ui::metrics::ROW;
const HEADER_HEIGHT: f32 = 32.;
const MENU_PADDING: f32 = ui::popup::PADDING; // Four pixels of padding and the one-pixel border.
const MENU_GAP: f32 = ui::popup::GAP;

impl Workspace {
    pub(in crate::app::workspace) fn render_menu(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let menu = self.menu_in(window)?;
        let parent = if menu == Menu::NewConnection {
            Menu::File
        } else {
            menu
        };
        let items = self.menu_items(parent, cx);
        if matches!(parent, Menu::Transfers(_)) && !self.align_transfer_menu(&items, window, cx) {
            return None;
        }
        let content = WindowFrame::new(window).content_bounds(window.viewport_size());
        let limits = Bounds::new(
            content.origin + point(px(MENU_GAP), px(ui::TITLE_HEIGHT + MENU_GAP)),
            size(
                (content.size.width - px(2. * MENU_GAP)).max(px(1.)),
                (content.size.height - px(ui::TITLE_HEIGHT + 2. * MENU_GAP)).max(px(1.)),
            ),
        );
        let requested = self.menu_size(parent, items.len(), limits.size);
        let parent_bounds = if let Some(index) = menu.button_index() {
            let trigger = self.ui_for(window).menu.button_bounds[index]?;
            ui::popup::at_button(trigger, requested, limits, menu.category().is_none())
        } else {
            fit_popup(self.ui_for(window).menu.anchor, requested, limits)
        };
        let mut backdrop = div()
            .absolute()
            .top(px(ui::TITLE_HEIGHT))
            .left_0()
            .right_0()
            .bottom_0()
            .occlude()
            .on_scroll_wheel(|_, _, cx| cx.stop_propagation());
        for button in [MouseButton::Left, MouseButton::Right, MouseButton::Middle] {
            backdrop = backdrop
                .on_mouse_down(
                    button,
                    cx.listener(|this, _, window, cx| {
                        this.dismiss_menu(window, cx);
                        window.prevent_default();
                        cx.stop_propagation();
                        cx.notify();
                    }),
                )
                .on_mouse_up(button, |_, _, cx| cx.stop_propagation());
        }
        backdrop = backdrop.child(self.render_menu_popup(
            parent,
            &items,
            parent_bounds,
            content,
            window,
            cx,
        ));
        if menu == Menu::NewConnection {
            let items = self.menu_items(menu, cx);
            let index = Menu::File
                .items()
                .iter()
                .position(|item| matches!(item.action, MenuAction::NewConnection))
                .expect("File contains the connection submenu");
            let row_y = parent_bounds.top()
                + px(MENU_PADDING + index as f32 * ROW_HEIGHT)
                + self.ui_for(window).menu.scroll.offset().y;
            let child_bounds = place_submenu(
                parent_bounds,
                row_y,
                self.menu_size(menu, items.len(), limits.size),
                limits,
            );
            backdrop = backdrop.child(self.render_menu_popup(
                menu,
                &items,
                child_bounds,
                content,
                window,
                cx,
            ));
        }
        Some(backdrop.into_any_element())
    }

    fn menu_size(&self, menu: Menu, count: usize, available: Size<Pixels>) -> Size<Pixels> {
        let width = match menu {
            Menu::Tab(_) => 240.,
            Menu::ConnectionType => 196.,
            Menu::Tabs(_) => 320.,
            Menu::File => 320.,
            Menu::Create | Menu::NewConnection | Menu::Profile(_) | Menu::Group(_) => 300.,
            _ => 380.,
        };
        let header = if menu.profile(&self.config.profiles).is_some() {
            HEADER_HEIGHT
        } else {
            0.
        };
        size(
            px(width).min(available.width),
            px(count as f32 * ROW_HEIGHT + 2. * MENU_PADDING + header).min(available.height),
        )
    }

    fn disabled_action_reason(&self, action: MenuAction, window: &Window) -> &'static str {
        use MenuAction::*;
        if self.window_dock(window).overlay && !action.is_tab_action() {
            return i18n_key::WORKSPACE_CLOSE_OVERLAY_FIRST;
        }
        let pane = self.panes.get(&self.window_focus(window));
        match action {
            GroupToRoot => i18n_key::WORKSPACE_GROUP_AT_ROOT,
            CloseTab | CloseOtherTabs | CloseTabsToRight | CloseTabGroup => {
                i18n_key::WORKSPACE_NO_CLOSABLE_TABS
            }
            Zoom => i18n_key::WORKSPACE_ZOOM_NEEDS_SPLIT,
            Files => i18n_key::WORKSPACE_TOOL_NEEDS_SSH,
            LineNumbers | LineTimestamps | Highlight => i18n_key::WORKSPACE_SELECT_TERMINAL,
            _ if pane.is_none() => i18n_key::WORKSPACE_ACTION_NEEDS_SESSION,
            Paste if matches!(pane, Some(Pane::Terminal(_))) => i18n_key::TERMINAL_NEEDS_LIVE_INPUT,
            Copy if matches!(pane, Some(Pane::Terminal(_))) => {
                i18n_key::COMMON_FINISH_THE_CURRENT_INPUT_OR_DIALOG_FIRST
            }
            _ => i18n_key::WORKSPACE_ACTION_NOT_SUPPORTED,
        }
    }

    fn render_menu_popup(
        &self,
        menu: Menu,
        entries: &[MenuItem],
        bounds: Bounds<Pixels>,
        content: Bounds<Pixels>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let child = menu == Menu::NewConnection;
        let state = &self.ui_for(window).menu;
        let pane = self.panes.get(&self.window_focus(window));
        let active = state.open == Some(menu);
        let scroll = if child {
            &state.submenu_scroll
        } else {
            &state.scroll
        };
        let mut popup = ui::popup::surface(if child {
            "connection-submenu"
        } else {
            "workspace-menu"
        })
        .debug_selector(|| "workspace-popup".into())
        .absolute()
        .left(bounds.left() - content.left())
        .top(bounds.top() - content.top() - px(ui::TITLE_HEIGHT))
        .w(bounds.size.width)
        .h(bounds.size.height)
        .flex()
        .flex_col()
        .overflow_hidden()
        .when(active, |d| d.track_focus(&self.ui_for(window).menu.focus));
        for button in [MouseButton::Left, MouseButton::Right, MouseButton::Middle] {
            popup = popup
                .on_mouse_down(button, |_, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                })
                .on_mouse_up(button, |_, _, cx| cx.stop_propagation());
        }
        if let Some(profile) = menu.profile(&self.config.profiles) {
            popup = popup.child(
                div()
                    .px_3()
                    .id("profile-menu-title")
                    .tooltip(ui::hint(profile.name.clone()))
                    .h(px(HEADER_HEIGHT))
                    .flex()
                    .items_center()
                    .flex_shrink_0()
                    .min_w_0()
                    .text_size(px(11.))
                    .text_color(rgb(ui::colors().muted))
                    .border_b_1()
                    .border_color(rgb(ui::colors().border))
                    .child(div().truncate().child(profile.name.clone())),
            );
        }
        let mut items = div()
            .id(if child {
                "connection-submenu-items"
            } else {
                "workspace-menu-items"
            })
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .map(ui::preserve_scroll_axes)
            .track_scroll(scroll);
        for (index, item) in entries.iter().enumerate() {
            let action = item.action;
            let submenu = matches!(action, MenuAction::NewConnection);
            let enabled = self.action_enabled(action, window, cx);
            let selected = if active {
                index == state.index
            } else {
                submenu
            };
            let label = match (action, pane) {
                (MenuAction::Copy, Some(Pane::Terminal(_))) => {
                    i18n_key::WORKSPACE_COPY_TERMINAL_SELECTION
                }
                (MenuAction::Paste, Some(Pane::Terminal(_))) => {
                    i18n_key::WORKSPACE_PASTE_INTO_TERMINAL
                }
                (MenuAction::Copy, Some(Pane::Database(_))) => {
                    i18n_key::WORKSPACE_COPY_SQL_SELECTION_OR_RESULTS
                }
                (MenuAction::Paste, Some(Pane::Database(_))) => {
                    i18n_key::WORKSPACE_PASTE_INTO_SQL_EDITOR
                }
                (MenuAction::Copy, Some(Pane::Elasticsearch(_))) => i18n_key::ES_COPY,
                (MenuAction::Paste, Some(Pane::Elasticsearch(_))) => i18n_key::ES_PASTE,
                (MenuAction::Disconnect, Some(Pane::Pve(view))) if !view.read(cx).is_running() => {
                    i18n_key::COMMON_RECONNECT
                }
                (MenuAction::Disconnect, Some(Pane::Terminal(view))) => {
                    if view.read(cx).is_running() {
                        i18n_key::COMMON_DISCONNECT
                    } else {
                        i18n_key::COMMON_RECONNECT
                    }
                }
                _ => item.label.as_ref(),
            };
            use rustterm::config::ShortcutAction;
            let configurable = match action {
                MenuAction::Palette => Some(ShortcutAction::Palette),
                MenuAction::QuickOpen => Some(ShortcutAction::QuickOpen),
                MenuAction::Sidebar => Some(ShortcutAction::Sidebar),
                MenuAction::Search => Some(ShortcutAction::Search),
                _ => None,
            };
            let shortcut = if let Some(binding) = configurable {
                self.config.settings.shortcuts.label(binding)
            } else if action == MenuAction::Disconnect
                && matches!(pane, Some(Pane::Terminal(view)) if !view.read(cx).is_running())
            {
                "Ctrl+Shift+R"
            } else {
                item.shortcut
            };
            let dynamic_label = matches!(
                action,
                MenuAction::ActivateTab(_) | MenuAction::ShowTransfers(_)
            );
            let caption = if dynamic_label { label } else { tr(label) }.to_owned();
            let tab = match (menu, action) {
                (Menu::Tabs(host), MenuAction::ActivateTab(id)) => {
                    self.window_tabs(host).0.iter().find(|tab| tab.id == id)
                }
                _ => None,
            };
            let checked = match action {
                MenuAction::FilterType(kind) => self.connection_type == kind,
                MenuAction::ActivateTab(id) => self.tab_is_active(id),
                MenuAction::LineNumbers => self.config.settings.line_numbers,
                MenuAction::LineTimestamps => self.config.settings.line_timestamps,
                MenuAction::Highlight => self.config.settings.highlight,
                MenuAction::Sidebar => self.sidebar_visible,
                MenuAction::Zoom => self.window_selection(window).1.is_some(),
                _ => false,
            };
            items = items.child(
                div()
                    .id((if child { "submenu-item" } else { "menu-item" }, index))
                    .when(action == MenuAction::Zoom, |row| {
                        row.debug_selector(|| "menu-zoom".into())
                    })
                    .when(!enabled, |row| {
                        row.tooltip(ui::hint(tr(self.disabled_action_reason(action, window))))
                    })
                    .when(dynamic_label && enabled, |row| {
                        row.tooltip(ui::hint(caption.clone()))
                    })
                    .h(px(ROW_HEIGHT))
                    .px_3()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_color(rgb(if !enabled {
                        ui::colors().faint
                    } else if matches!(action, MenuAction::DeleteProfile) {
                        ui::colors().danger
                    } else {
                        ui::colors().text
                    }))
                    .when(
                        matches!(action, MenuAction::DeleteProfile)
                            || (index > 0
                                && matches!(
                                    action,
                                    MenuAction::CloseTab | MenuAction::CloseTabGroup
                                )),
                        |d| d.border_t_1().border_color(rgb(ui::colors().border)),
                    )
                    .when(selected, |d| d.bg(rgb(ui::colors().selected)))
                    .when(enabled, |d| {
                        d.cursor_pointer()
                            .hover(|style| style.bg(rgb(ui::colors().selected)))
                            .on_mouse_move(cx.listener(move |this, _, window, cx| {
                                if this.ui_for(window).menu.open == Some(menu) {
                                    if submenu {
                                        this.menu_action(action, window, cx);
                                    } else if this.ui_for(window).menu.index != index {
                                        this.ui_for_mut(window).menu.select(index, action);
                                        cx.notify();
                                    }
                                }
                            }))
                    })
                    .child(
                        div()
                            .w(px(14.))
                            .flex_shrink_0()
                            .when(checked, |d| d.child(icon(Icon::Check)))
                            .when(!checked, |d| {
                                d.when_some(
                                    match action {
                                        MenuAction::FilterType(Some(kind)) => Some(kind.icon()),
                                        MenuAction::ShowTransfers(target) => {
                                            Some(target.source.icon())
                                        }
                                        MenuAction::ActivateTab(_) => tab
                                            .and_then(|tab| self.pane_profiles.get(&tab.focused))
                                            .map(|profile| {
                                                Icon::for_connection(&profile.connection)
                                            }),
                                        _ => None,
                                    },
                                    |d, glyph| d.child(icon(glyph)),
                                )
                            }),
                    )
                    .child(div().flex_1().min_w_0().truncate().child(caption))
                    .when(submenu, |d| d.child(icon(Icon::ChevronRight).size(px(12.))))
                    .when(tab.is_some_and(|tab| tab.pinned), |d| {
                        d.child(
                            icon(Icon::Pin)
                                .size(px(12.))
                                .text_color(rgb(ui::colors().muted)),
                        )
                    })
                    .when(!submenu && !shortcut.is_empty(), |d| {
                        d.child(
                            div()
                                .text_size(px(10.))
                                .flex_shrink_0()
                                .text_color(rgb(ui::colors().muted))
                                .child(shortcut.to_owned()),
                        )
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if this.ui_for(window).menu.open == Some(menu)
                            || (menu == Menu::File
                                && this.ui_for(window).menu.open == Some(Menu::NewConnection))
                        {
                            this.menu_action(action, window, cx);
                        }
                        cx.stop_propagation();
                    })),
            );
        }
        popup
            .child(ui::scrollable(items, Some(scroll.clone())))
            .into_any_element()
    }
}

fn fit_popup(anchor: Point<Pixels>, size: Size<Pixels>, limits: Bounds<Pixels>) -> Bounds<Pixels> {
    ui::popup::fit(anchor, size, limits)
}

fn place_submenu(
    parent: Bounds<Pixels>,
    row_y: Pixels,
    size: Size<Pixels>,
    limits: Bounds<Pixels>,
) -> Bounds<Pixels> {
    let right = parent.right() + px(MENU_GAP);
    let x = if right + size.width <= limits.right() {
        right
    } else {
        parent.left() - px(MENU_GAP) - size.width
    };
    fit_popup(point(x, row_y - px(MENU_PADDING)), size, limits)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn popups_stay_inside_content_and_submenus_flip_left() {
        let limits = Bounds::new(point(px(15.), px(47.)), size(px(670.), px(380.)));
        let parent = fit_popup(point(px(15.), px(47.)), size(px(320.), px(220.)), limits);
        assert_eq!(parent.origin, limits.origin);
        let child = place_submenu(parent, px(82.), size(px(300.), px(250.)), limits);
        assert_eq!(child.left(), parent.right() + px(MENU_GAP));
        assert_eq!(child.top(), px(77.));
        assert!(child.right() <= limits.right());
        let parent = fit_popup(point(px(680.), px(420.)), parent.size, limits);
        let child = place_submenu(parent, parent.bottom(), child.size, limits);
        assert_eq!(child.right(), parent.left() - px(MENU_GAP));
        assert_eq!(child.bottom(), limits.bottom());
        assert!(child.left() >= limits.left());
    }
}
