use super::{ChildMenu, Menu, MenuAction, MenuItem};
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

#[cfg(test)]
thread_local! {
    static RENDERED_ROWS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl MenuItem {
    fn height(&self) -> f32 {
        if self.details.is_empty() {
            ROW_HEIGHT
        } else {
            46.
        }
    }
}

impl Workspace {
    pub(in crate::app::workspace) fn render_menu(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let menu = self.menu_in(window)?;
        let parent = menu.root();
        let searching = self.ui_for(window).menu.searching(window, cx);
        let items = self.menu_rows(parent, searching && parent == menu, cx);
        if !self.align_live_menu(parent, &items, window, cx) {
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
        let requested = self.menu_size(parent, &items, limits.size, searching && parent == menu);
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
            .on_scroll(|_, _, cx| cx.stop_propagation());
        for button in [MouseButton::Left, MouseButton::Right, MouseButton::Middle] {
            backdrop = backdrop
                .on_mouse_down(
                    button,
                    cx.listener(|this, _, window, cx| {
                        this.dismiss_menu(window, cx);
                        window.prevent_default();
                        cx.stop_propagation();
                        window.refresh();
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
        if let Menu::Child(child) = menu {
            let children = self.menu_rows(menu, searching, cx);
            if !self.align_live_menu(menu, &children, window, cx) {
                return None;
            }
            let index = items
                .iter()
                .position(|item| item.action == MenuAction::OpenChild(child))?;
            let row_y = parent_bounds.top()
                + px(MENU_PADDING + index as f32 * ROW_HEIGHT)
                + self.ui_for(window).menu.scroll.offset().y;
            let child_bounds = place_submenu(
                parent_bounds,
                row_y,
                self.menu_size(menu, &children, limits.size, searching),
                limits,
            );
            backdrop = backdrop.child(self.render_menu_popup(
                menu,
                &children,
                child_bounds,
                content,
                window,
                cx,
            ));
        }
        Some(backdrop.into_any_element())
    }

    fn menu_insets(&self, menu: Menu, searching: bool) -> Pixels {
        let header = if searching || menu.profile(&self.config.profiles).is_some() {
            HEADER_HEIGHT
        } else {
            0.
        };
        px(2. * MENU_PADDING + header)
    }

    fn menu_size(
        &self,
        menu: Menu,
        items: &[MenuItem],
        available: Size<Pixels>,
        searching: bool,
    ) -> Size<Pixels> {
        let width = match menu {
            Menu::Tab(_) => 240.,
            Menu::Notices(_) => 460.,
            Menu::ConnectionType | Menu::Create | Menu::Child(ChildMenu::NewConnection) => 196.,
            _ if menu.searchable() && items.iter().any(|item| !item.details.is_empty()) => 440.,
            Menu::Tabs(_) => 320.,
            Menu::File => 320.,
            Menu::Child(_) | Menu::Profile(_) | Menu::Group(_) => 300.,
            _ => 380.,
        };
        let height =
            px(items.iter().map(MenuItem::height).sum::<f32>()) + self.menu_insets(menu, searching);
        size(px(width).min(available.width), height.min(available.height))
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
        let child = matches!(menu, Menu::Child(_));
        let state = &self.ui_for(window).menu;
        let pane = self.panes.get(&self.window_focus(window));
        let active = state.open == Some(menu);
        let searching = state.match_indices().is_some();
        let pending = state.has_pending_input(cx);
        let scroll = state.scroll_for(menu);
        let mut popup = ui::popup::surface(
            ui::RenderPolicy::for_window(window, cx),
            if child {
                "connection-submenu"
            } else {
                "workspace-menu"
            },
        )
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
        if active && let Some(search) = &state.search {
            let visible = state.searching(window, cx);
            let matches = state.match_indices().unwrap_or_default();
            let position = matches.binary_search(&state.index).map_or(0, |i| i + 1);
            popup = popup.child(
                div()
                    .relative()
                    .flex_none()
                    .h(px(if visible { HEADER_HEIGHT } else { 0. }))
                    .child(ui::speed_search::field(
                        ui::RenderPolicy::for_window(window, cx),
                        &search.input,
                        visible,
                        position,
                        matches.len(),
                        0.,
                    )),
            );
        }
        let mut top = px(0.);
        let edges = std::iter::once(top)
            .chain(entries.iter().map(|item| {
                top += px(item.height());
                top
            }))
            .collect();
        let insets = self.menu_insets(menu, active && state.searching(window, cx));
        let height = (bounds.size.height - insets).max(px(0.));
        let current = (active && state.matches_row(state.index)).then_some(state.index);
        let (items, visible, after) = scroll.layout(&edges, current, height);
        let mut items = items
            .id(if child {
                "connection-submenu-items"
            } else {
                "workspace-menu-items"
            })
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .map(ui::preserve_scroll_axes);
        #[cfg(test)]
        RENDERED_ROWS.set(0);
        for index in visible {
            let item = &entries[index];
            #[cfg(test)]
            RENDERED_ROWS.update(|count| count + 1);
            let action = item.action;
            if let Some(row) = notice_row(menu, item, index, active && index == state.index, cx) {
                items = items.child(row);
                continue;
            }
            let submenu = matches!(action, MenuAction::OpenChild(_));
            let disabled = self.action_disabled_reason(action, window, cx);
            let enabled = disabled.is_none() && !pending;
            let selected = if active {
                state.selected(index, action) && state.matches_row(index)
            } else {
                matches!(action, MenuAction::OpenChild(child) if state.open == Some(Menu::Child(child)))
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
                (MenuAction::Disconnect, Some(Pane::PveConsole(_))) => {
                    i18n_key::WORKSPACE_CLOSE_CURRENT_PANE
                }
                (MenuAction::Disconnect, Some(pane)) if pane.is_running(cx) => {
                    i18n_key::COMMON_DISCONNECT
                }
                (MenuAction::Disconnect, Some(_)) => i18n_key::COMMON_RECONNECT,
                _ => item.label.as_ref(),
            };
            let shortcut = item.binding(&self.config.settings);
            let dynamic_label = matches!(item.label, std::borrow::Cow::Owned(_));
            let caption = if dynamic_label { label } else { tr(label) }.to_owned();
            let tab = item
                .tab()
                .and_then(|row| self.host(window).tabs.get(row.index));
            let checked = match action {
                MenuAction::FilterType(kind) => self.connection_type == kind,
                MenuAction::ActivateTab { tab, pane } => {
                    self.window_focus(window) == pane && self.tab_is_active(tab)
                }
                MenuAction::LineNumbers => self.config.settings.line_numbers,
                MenuAction::LineTimestamps => self.config.settings.line_timestamps,
                MenuAction::Highlight => self.config.settings.highlight,
                MenuAction::Sidebar => self.sidebar_visible,
                MenuAction::Session(super::PaneCommand::Zoom) => {
                    self.host(window).selected().is_some_and(|tab| tab.zoomed)
                }
                _ => false,
            };
            let title = match (tab, action) {
                (Some(tab), MenuAction::ActivateTab { pane, .. }) if searching => self
                    .pane_label(pane, &tab.title, self.pane_protected(pane, cx))
                    .into_any_element(),
                (Some(tab), _) => {
                    self.workspace_tab_label(tab, self.pane_protected(tab.focused, cx))
                }
                _ => div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(caption.clone())
                    .into_any_element(),
            };
            items = items.child(
                div()
                    // GPUI carries the press across renders. Rows that move must
                    // keep their own identity until the matching mouse release.
                    .id(match action {
                        MenuAction::ActivateTab { pane, .. } => ("switch-to-pane", pane).into(),
                        MenuAction::ReopenClosedTab(id) => ("reopen-tab", id).into(),
                        MenuAction::ShowTransfers(target) => target.element_id(),
                        MenuAction::ReviewRdpFiles => "review-rdp-files".into(),
                        MenuAction::TerminalConnection(target) => target.element_id(),
                        MenuAction::DisconnectDesktop(target) => {
                            target.element_id("disconnect-desktop")
                        }
                        MenuAction::ReconnectDesktop(target) => {
                            target.element_id("reconnect-desktop")
                        }
                        // Static entries have a stable, untranslated message key.
                        _ => gpui::SharedString::from(item.label.as_ref()).into(),
                    })
                    .when(selected && tab.is_some(), |row| {
                        row.debug_selector(|| "selected-tab-menu-row".into())
                    })
                    .when(
                        selected && matches!(action, MenuAction::ShowTransfers(_)),
                        |row| row.debug_selector(|| "selected-transfer-menu-row".into()),
                    )
                    .when(
                        action == MenuAction::Session(super::PaneCommand::Zoom),
                        |row| row.debug_selector(|| "menu-zoom".into()),
                    )
                    .when_some(disabled, |row, reason| row.tooltip(ui::hint(tr(reason))))
                    .when(dynamic_label && enabled, |row| {
                        match tab.filter(|_| !searching) {
                            Some(tab) => row.tooltip(Self::tab_hint(tab.id, caption.clone(), cx)),
                            None => row.tooltip(ui::hint(if item.details.is_empty() {
                                caption
                            } else {
                                format!("{caption}\n{}", item.details.join(" · "))
                            })),
                        }
                    })
                    .h(px(item.height()))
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
                            .when(!selected, |row| {
                                row.hover(|style| style.bg(rgb(ui::colors().hover)))
                            })
                            .on_mouse_move(ui::popup::select_on_hover(
                                cx,
                                move |this, window, cx| {
                                    if this.menu_in(window).map(Menu::root) == Some(menu)
                                        && !submenu
                                    {
                                        this.return_to_parent_menu(window, cx);
                                    }
                                    if this
                                        .menu_in(window)
                                        .is_some_and(|open| open == menu || open.root() == menu)
                                    {
                                        if submenu {
                                            this.menu_action(action, window, cx);
                                        } else if !this.ui_for(window).menu.selected(index, action)
                                            && this.ui_for(window).menu.matches_row(index)
                                        {
                                            this.ui_for_mut(window).menu.select(index, action);
                                            window.refresh();
                                        }
                                    }
                                },
                            ))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if this
                                    .menu_in(window)
                                    .is_some_and(|open| open == menu || open.root() == menu)
                                {
                                    this.menu_action(action, window, cx);
                                }
                                cx.stop_propagation();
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
                                        MenuAction::FilterType(Some(kind))
                                        | MenuAction::NewProfile(kind) => Some(kind.icon()),
                                        MenuAction::ReviewRdpFiles => Some(Icon::Copy),
                                        MenuAction::ShowTransfers(target) => {
                                            Some(target.source.icon())
                                        }
                                        MenuAction::ActivateTab { pane, .. } => {
                                            self.pane_profiles.get(&pane).map(|profile| {
                                                Icon::for_connection(&profile.connection)
                                            })
                                        }
                                        _ => None,
                                    },
                                    |d, glyph| d.child(icon(glyph)),
                                )
                            }),
                    )
                    .child(if item.details.is_empty() {
                        title
                    } else {
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .child(div().flex().min_w_0().child(title))
                            .child(item_details(&item.details))
                            .into_any_element()
                    })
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
                    }),
            );
        }
        if after > px(0.) {
            items = items.child(div().h(after));
        }
        popup
            .child(ui::scrollable(items, Some(scroll.handle.clone())))
            .into_any_element()
    }
}

fn item_details(details: &[String]) -> gpui::Div {
    use super::super::connection_labels::address_label;
    let mut line = div()
        .flex()
        .min_w_0()
        .items_center()
        .gap_1()
        .text_size(px(11.))
        .text_color(rgb(ui::colors().muted));
    for (index, detail) in details.iter().enumerate() {
        if index > 0 {
            line = line.child("·");
        }
        line = line.child(address_label(detail.clone()));
    }
    line
}

fn notice_row(
    menu: Menu,
    item: &MenuItem,
    index: usize,
    selected: bool,
    cx: &Context<Workspace>,
) -> Option<gpui::Stateful<gpui::Div>> {
    let action = item.action;
    let MenuAction::ShowNotice { id, pane } = action else {
        return None;
    };
    let details = item.label.to_string();
    Some(
        div()
            .id(("workspace-notice", id))
            .debug_selector(move || format!("notice-item-{index}"))
            .h(px(ROW_HEIGHT))
            .flex()
            .items_center()
            .gap_1()
            .pl_2()
            .pr_1()
            .when(selected, |row| row.bg(rgb(ui::colors().selected)))
            .when(!selected, |row| {
                row.hover(|style| style.bg(rgb(ui::colors().hover)))
            })
            .on_mouse_move(ui::popup::select_on_hover(cx, move |ws, window, _| {
                let state = &mut ws.ui_for_mut(window).menu;
                if state.open == Some(menu) && state.index != index {
                    state.select(index, action);
                    window.refresh();
                }
            }))
            .child(
                icon(Icon::Warning)
                    .size(px(13.))
                    .text_color(rgb(ui::colors().danger)),
            )
            .child(
                div()
                    .id("notice-label")
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .tooltip(ui::hint(details.clone()))
                    .child(details.lines().next().unwrap_or_default().to_owned())
                    .when(pane.is_some(), |label| {
                        label
                            .cursor_pointer()
                            .on_click(cx.listener(move |ws, _, window, cx| {
                                if ws.menu_in(window) == Some(menu) {
                                    ws.menu_action(action, window, cx);
                                }
                                cx.stop_propagation();
                            }))
                    }),
            )
            .child(
                div()
                    .debug_selector(move || format!("notice-copy-{index}"))
                    .child(ui::copy_error_button(details)),
            )
            .child(
                ui::icon_button(
                    "dismiss-notice",
                    Icon::Close,
                    i18n_key::TERMINAL_DISMISS_NOTIFICATION,
                )
                .debug_selector(move || format!("notice-dismiss-{index}"))
                .size(px(24.))
                .on_click(ui::first_click(cx, move |ws, window, cx| {
                    ws.dismiss_list_item(action, window, cx);
                    cx.stop_propagation();
                })),
            ),
    )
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

    #[gpui::test]
    fn overflow_builds_only_the_visible_controls_and_reveals_distant_rows(
        app: &mut gpui::TestAppContext,
    ) {
        use rustterm::config::Profile;
        let (_dir, owner, ref mut cx) =
            crate::app::workspace::test_support::workspace(app, Default::default());
        cx.simulate_resize(size(px(480.), px(240.)));
        owner.update_in(cx, |ws, window, cx| {
            window.activate_window();
            for i in 0..32 {
                let profile = Profile::ssh(format!("Node {i}"), Default::default());
                let slot = ws.reserve_pane(None, None);
                ws.add_session(profile, Err(anyhow::anyhow!("offline")), slot, window, cx);
            }
        });
        cx.run_until_parked();
        let trigger = cx.debug_bounds("all-workspace-tabs").unwrap();
        cx.simulate_click(trigger.center(), Default::default());
        for (keys, expected) in [("", 32), ("home", 0), ("end", 32)] {
            if !keys.is_empty() {
                cx.simulate_keystrokes(keys);
            }
            cx.run_until_parked();
            let visible = cx.debug_bounds("selected-tab-menu-row").unwrap();
            owner.read_with(cx, |ws, _| {
                let menu = &ws.primary.ui.menu;
                assert_eq!(menu.index, expected);
                assert!(ui::fully_visible(visible, menu.scroll.bounds()));
                let count = RENDERED_ROWS.get();
                let rows = f32::from(menu.scroll.bounds().size.height) / ROW_HEIGHT;
                assert!(
                    (1..=rows.ceil() as usize + 3).contains(&count),
                    "built {count} controls for {rows} visible rows"
                );
            });
        }
        let scroll = owner.read_with(cx, |ws, _| ws.primary.ui.menu.scroll.clone());
        cx.simulate_event(gpui::ScrollEvent {
            position: scroll.bounds().center(),
            delta: gpui::ScrollDelta::Pixels(point(px(0.), scroll.handle.max_offset().y / 2.)),
            ..Default::default()
        });
        cx.run_until_parked();
        let index = scroll.top_item() + 1;
        assert!((8..24).contains(&index));
        let click = scroll.bounds_for_item(index).unwrap().center() + scroll.offset();
        cx.simulate_click(click, Default::default());
        cx.run_until_parked();
        assert_eq!(owner.read_with(cx, |ws, _| ws.primary.active), index);
    }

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
