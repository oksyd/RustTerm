use super::*;
use crate::app::ui::{Icon, icon, icon_button, metrics};
use gpui::{AnyElement, MouseButton, Pixels, Point, div, prelude::*, px, rgb};
use rustterm::i18n::messages as i18n_key;

use operations::Section;

pub(super) fn tool_icon(section: Section) -> Icon {
    match section {
        Section::Keys | Section::Server => Icon::Pulse,
        Section::SlowLog => Icon::History,
        Section::Console => Icon::Terminal,
        Section::PubSub => Icon::Connections,
    }
}

#[derive(Clone, Copy)]
enum MenuAction {
    Filter(Option<KeyType>),
    CopyAddress,
    Browser,
    Connection,
    Refresh,
    CopyKey,
    Rename,
    Ttl,
    DeleteKey,
    CopyEntry,
    EditEntry,
    DeleteEntry,
}

impl RedisView {
    fn connection_address(&self) -> String {
        let host = if self.config.host.contains(':') && !self.config.host.starts_with('[') {
            format!("[{}]", self.config.host)
        } else {
            self.config.host.clone()
        };
        format!(
            "{}://{host}:{}",
            if self.config.tls { "rediss" } else { "redis" },
            self.config.port
        )
    }

    fn connection_detail(&self) -> String {
        let route = if let Some(vpn) = &self.config.vpn {
            vpn.protocol_name()
        } else if self.ssh_route.is_some() {
            tr(i18n_key::REDIS_SSH_TUNNEL)
        } else {
            tr(i18n_key::REDIS_DIRECT_CONNECTION)
        };
        let mut detail = format!("{}\n{route}", self.title);
        if self.config.tls {
            detail.push_str(" · ");
            detail.push_str(tr(i18n_key::REDIS_TLS_CONNECTION));
        }
        if let Some(host) = &self.ssh_route {
            detail.push('\n');
            detail.push_str(&rustterm::trf!(i18n_key::REDIS_VIA_SSH_HOST, host = host));
        }
        detail
    }

    pub(super) fn browser_only_header(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let controls = self.browser_header(window, cx).h_full().border_b_0();
        self.frame_header(controls, cx)
    }

    pub(super) fn render_header(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let tabs = if self.tabs.documents(&self.doc).next().is_some() {
            self.render_tabs(cx)
        } else {
            div()
                .debug_selector(|| "redis-workspace-tabs".into())
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .child(
                    ui::connection_address(
                        "redis-address",
                        Icon::Redis,
                        "Redis",
                        self.connection_address(),
                        self.connection_detail(),
                    )
                    .debug_selector(|| "redis-address".into()),
                )
                .into_any_element()
        };
        let controls = div()
            .flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .gap(px(4.))
            .items_center()
            .when(self.layout() == Layout::Detail, |bar| {
                bar.child(
                    icon_button(
                        "redis-back-to-keys",
                        Icon::ChevronLeft,
                        i18n_key::REDIS_SHOW_KEYS,
                    )
                    .debug_selector(|| "redis-back-to-keys".into())
                    .on_click(cx.listener(|this, _, window, cx| this.activate_browser(window, cx))),
                )
                .child(self.render_database(window, cx))
            })
            .child(tabs);
        self.frame_header(controls, cx)
    }

    fn frame_header(&self, controls: impl IntoElement, cx: &mut Context<Self>) -> AnyElement {
        crate::app::pane::header(self.index, self.pane_close_visible)
            .h(px(dock::HEADER))
            .min_h(px(dock::HEADER))
            .min_w_0()
            .px(px(4.))
            .gap(px(2.))
            .when(self.layout() == Layout::Browser, |bar| {
                bar.bg(rgb(ui::colors().surface))
            })
            .child(controls)
            .child(
                self.header_menu(
                    RedisMenu::Pane,
                    icon_button(
                        "redis-pane-menu",
                        Icon::More,
                        i18n_key::REDIS_REDIS_PANE_ACTIONS,
                    )
                    .debug_selector(|| "redis-pane-menu".into()),
                    cx,
                ),
            )
            .when(self.pane_close_visible, |header| {
                header.child(
                    icon_button(
                        "redis-close",
                        Icon::Close,
                        i18n_key::TERMINAL_CLOSE_PANE_CTRL_SHIFT_W,
                    )
                    .debug_selector(|| "redis-close".into())
                    .tab_index(0)
                    .on_click(cx.listener(|this, _, _, cx| cx.emit(PaneEvent::Close(this.index)))),
                )
            })
            .into_any_element()
    }

    pub(super) fn header_menu(
        &self,
        menu: RedisMenu,
        trigger: gpui::Stateful<gpui::Div>,
        cx: &Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        trigger
            .relative()
            .child(self.menu_anchor(menu, cx))
            .when(
                self.menu == Some(menu) && self.menu_position.is_none(),
                |d| d.bg(rgb(ui::colors().selected)),
            )
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, _, window, cx| this.toggle_menu(menu, window, cx)))
    }

    pub(super) fn menu_anchor(&self, menu: RedisMenu, cx: &Context<Self>) -> gpui::Canvas<()> {
        ui::popup::measure_button(cx, move |this, bounds| {
            this.menu_buttons
                .get_mut(menu as usize)
                .is_some_and(|slot| slot.replace(bounds) != Some(bounds))
                && this.menu == Some(menu)
                && this.menu_position.is_none()
        })
    }

    pub(super) fn toggle_menu(
        &mut self,
        menu: RedisMenu,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.menu == Some(menu) {
            self.close_menu(window, cx);
            return;
        }
        self.open_menu(menu, None, window, cx);
    }

    pub(super) fn open_context_menu(
        &mut self,
        menu: RedisMenu,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(bounds) = self.bounds {
            self.open_menu(menu, Some(position - bounds.origin), window, cx);
        }
    }

    fn open_menu(
        &mut self,
        menu: RedisMenu,
        position: Option<Point<Pixels>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.menu.is_none() {
            self.menu_return_focus = window.focused(cx);
        }
        self.menu = Some(menu);
        self.menu_position = position;
        self.menu_index = self
            .menu_actions(menu)
            .into_iter()
            .position(|action| match action {
                MenuAction::Filter(kind) => self.scan.kind == kind,
                _ => self.menu_item(action).2,
            })
            .unwrap_or(0);
        self.menu_scroll.scroll_to_item(self.menu_index);
        self.focus.focus(window, cx);
        cx.notify();
    }

    pub(super) fn menu_surface(
        &self,
        menu: RedisMenu,
        rows: usize,
        extra_height: f32,
        cx: &Context<Self>,
    ) -> Option<gpui::Stateful<gpui::Div>> {
        let bounds = ui::popup::in_pane(
            self.menu_buttons.get(menu as usize).copied().flatten(),
            self.menu_position,
            self.bounds?,
            gpui::size(
                px(210.),
                px(rows as f32 * metrics::ROW + extra_height + 2. * ui::popup::PADDING),
            ),
        );
        Some(
            ui::popup::surface(self.window_state.rendering(cx), "redis-actions-popup")
                .debug_selector(|| "redis-actions-popup".into())
                .absolute()
                .left(bounds.origin.x)
                .top(bounds.origin.y)
                .w(bounds.size.width)
                .max_h(bounds.size.height),
        )
    }

    pub(super) fn render_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let menu = self.menu?;
        let popup = match menu {
            RedisMenu::Database => self.database_picker(cx)?,
            _ => self.action_picker(menu, cx)?,
        };
        Some(
            div()
                .absolute()
                .top_0()
                .left_0()
                .right_0()
                .bottom_0()
                .occlude()
                .on_scroll(|_, _, cx| cx.stop_propagation())
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, window, cx| {
                        this.close_menu(window, cx);
                        cx.stop_propagation();
                    }),
                )
                .child(popup)
                .into_any_element(),
        )
    }

    fn action_picker(&self, menu: RedisMenu, cx: &mut Context<Self>) -> Option<AnyElement> {
        let actions = self.menu_actions(menu);
        let popup = self
            .menu_surface(menu, actions.len(), 0., cx)?
            .overflow_y_scroll()
            .map(ui::preserve_scroll_axes)
            .track_scroll(&self.menu_scroll)
            .children(actions.into_iter().enumerate().map(|(index, action)| {
                let (label, glyph, enabled, danger) = self.menu_item(action);
                ui::popup::row(
                    ("redis-menu-action", index),
                    enabled,
                    index == self.menu_index,
                )
                .when(matches!(action, MenuAction::CopyAddress), |row| {
                    row.tooltip(ui::hint(format!(
                        "{}\n{}",
                        self.connection_detail(),
                        self.connection_address()
                    )))
                })
                .when(danger && enabled, |row| {
                    row.text_color(rgb(ui::colors().danger))
                })
                .on_mouse_move(cx.listener(move |this, _, _, cx| {
                    if enabled && this.menu_index != index {
                        this.menu_index = index;
                        cx.notify();
                    }
                }))
                .when(!enabled, |button| {
                    let reason = self.section_blocker().unwrap_or(match action {
                        MenuAction::CopyKey | MenuAction::CopyEntry if self.doc.info.is_some() => {
                            i18n_key::REDIS_BINARY_VALUES_CANNOT_BE_COPIED_AS_TEXT
                        }
                        MenuAction::Rename | MenuAction::EditEntry if self.doc.info.is_some() => {
                            i18n_key::REDIS_BINARY_OR_OVERSIZED_VALUES_ARE_READ_ONLY_IN_THIS_EDITOR
                        }
                        MenuAction::CopyEntry | MenuAction::EditEntry | MenuAction::DeleteEntry => {
                            i18n_key::COMMON_SELECT_AN_AVAILABLE_ENTRY_FIRST
                        }
                        _ => i18n_key::COMMON_SELECT_AN_EXISTING_KEY_FIRST,
                    });
                    button.tooltip(move |_, cx| cx.new(|_| ui::Tooltip(tr(reason).into())).into())
                })
                .child(icon(glyph).text_color(rgb(match action {
                    MenuAction::Filter(Some(kind)) if enabled => detail::kind_color(&kind),
                    _ if danger && enabled => ui::colors().danger,
                    _ => ui::colors().muted,
                })))
                .child(tr(label))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.run_menu_action(index, window, cx);
                }))
            }));
        Some(ui::scrollable(popup, Some(self.menu_scroll.clone())).into_any_element())
    }

    pub(super) fn entry_editable(&self) -> bool {
        self.doc.details.entry(self.doc.selected_row).editable
    }

    pub(super) fn entry_removable(&self) -> bool {
        self.can_remove_entry(self.doc.selected_row)
    }

    pub(super) fn entry_copyable(&self) -> bool {
        self.doc.details.entry(self.doc.selected_row).copyable
    }

    fn menu_actions(&self, menu: RedisMenu) -> Vec<MenuAction> {
        match menu {
            RedisMenu::Type => self.type_options().map(MenuAction::Filter).collect(),
            RedisMenu::Database => Vec::new(),
            RedisMenu::Pane => {
                let mut actions = Vec::new();
                if !self.compact() || self.doc.open() || self.workspace.selected() != Section::Keys
                {
                    actions.push(MenuAction::Browser);
                }
                actions.extend([MenuAction::CopyAddress, MenuAction::Connection]);
                actions
            }
            RedisMenu::Key if self.menu_position.is_some() => vec![
                MenuAction::CopyKey,
                MenuAction::Refresh,
                MenuAction::Rename,
                MenuAction::Ttl,
                MenuAction::DeleteKey,
            ],
            // The header already has direct copy, refresh and expiry controls.
            RedisMenu::Key => vec![MenuAction::Rename, MenuAction::DeleteKey],
            RedisMenu::Entry if self.menu_position.is_some() => vec![
                MenuAction::CopyEntry,
                MenuAction::EditEntry,
                MenuAction::DeleteEntry,
            ],
            RedisMenu::Entry => vec![MenuAction::DeleteEntry],
        }
    }

    fn menu_item(&self, action: MenuAction) -> (&'static str, Icon, bool, bool) {
        let exists = self
            .doc
            .info
            .as_ref()
            .is_some_and(|info| !matches!(info.kind, KeyType::Missing));
        let enabled = self.enabled();
        match action {
            MenuAction::Filter(kind) => (
                kind.as_ref()
                    .map_or(i18n_key::REDIS_ALL_KEY_TYPES, detail::kind_label),
                if self.scan.kind == kind {
                    Icon::Check
                } else if kind.is_none() {
                    Icon::Table
                } else {
                    Icon::Key
                },
                self.can_browse(),
                false,
            ),
            MenuAction::CopyAddress => (
                i18n_key::WORKSPACE_COPY_CONNECTION_ADDRESS,
                Icon::Copy,
                true,
                false,
            ),
            MenuAction::Browser => (
                i18n_key::REDIS_TOGGLE_KEY_BROWSER,
                Icon::Key,
                self.doc.editor.is_none(),
                false,
            ),
            MenuAction::Connection => (
                if self.is_running() {
                    i18n_key::COMMON_DISCONNECT
                } else {
                    i18n_key::COMMON_RECONNECT
                },
                Icon::Disconnect,
                !self.is_running() || !self.has_unsaved_changes(),
                false,
            ),
            MenuAction::CopyKey => (
                i18n_key::REDIS_COPY_KEY_NAME,
                Icon::Copy,
                enabled && self.doc.details.key.copyable,
                false,
            ),
            MenuAction::Refresh => (
                i18n_key::REDIS_REFRESH_VALUE,
                Icon::Refresh,
                self.refresh_blocker().is_none(),
                false,
            ),
            MenuAction::Rename => (
                i18n_key::REDIS_RENAME_KEY,
                Icon::Edit,
                enabled && self.doc.details.key.editable,
                false,
            ),
            MenuAction::Ttl => (
                i18n_key::REDIS_SET_TTL,
                Icon::Edit,
                enabled && exists && self.doc.info.as_ref().is_some_and(|info| info.ttl_ms != -2),
                false,
            ),
            MenuAction::DeleteKey => (
                i18n_key::REDIS_DELETE_KEY,
                Icon::Trash,
                enabled && exists,
                true,
            ),
            MenuAction::CopyEntry => (
                i18n_key::REDIS_COPY_VALUE,
                Icon::Copy,
                enabled && self.entry_copyable(),
                false,
            ),
            MenuAction::EditEntry => (
                i18n_key::REDIS_EDIT_ENTRY,
                Icon::Edit,
                enabled && self.entry_editable(),
                false,
            ),
            MenuAction::DeleteEntry => (
                i18n_key::REDIS_DELETE_ENTRY,
                Icon::Trash,
                enabled && self.entry_removable(),
                true,
            ),
        }
    }

    fn run_menu_action(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.window_state.is_locked() {
            return;
        }
        let Some(menu) = self.menu else {
            return;
        };
        let Some(action) = self.menu_actions(menu).get(index).copied() else {
            return;
        };
        if !self.menu_item(action).2 {
            return;
        }
        self.close_menu(window, cx);
        match action {
            MenuAction::Filter(kind) => self.filter_by_type(kind, cx),
            MenuAction::CopyAddress => {
                crate::app::clipboard::write(
                    cx,
                    ClipboardItem::new_string(self.connection_address()),
                );
                self.show_success(i18n_key::COMMON_ADDRESS_COPIED, cx);
            }
            MenuAction::Browser => {
                self.workspace.set_browser(self.layout() == Layout::Detail);
            }
            MenuAction::Connection => self.disconnect_or_reconnect(cx),
            MenuAction::Refresh => self.refresh_value(cx),
            MenuAction::Rename => self.rename_key(window, cx),
            MenuAction::Ttl => self.edit_ttl(window, cx),
            MenuAction::EditEntry => self.edit_value(false, window, cx),
            MenuAction::CopyEntry => self.copy_value(cx),
            MenuAction::DeleteEntry => self.delete_row(window, cx),
            MenuAction::DeleteKey => self.delete_key(window, cx),
            MenuAction::CopyKey => self.copy_key_name(cx),
        }
        cx.notify();
    }

    pub(super) fn copy_key_name(&mut self, cx: &mut Context<Self>) {
        if self.window_state.is_locked() || self.window_state.prompts.is_blocked() {
            return;
        }
        if let Some(key) = self
            .doc
            .selected_key
            .as_ref()
            .and_then(|key| std::str::from_utf8(key).ok())
        {
            crate::app::clipboard::write(cx, ClipboardItem::new_string(key.to_owned()));
            self.show_success(i18n_key::REDIS_KEY_NAME_COPIED, cx);
        } else {
            self.error = Some(i18n_key::REDIS_BINARY_VALUES_CANNOT_BE_COPIED_AS_TEXT.into());
            cx.notify();
        }
    }

    pub(super) fn close_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        self.menu_position = None;
        self.menu_return_focus
            .take()
            .unwrap_or_else(|| self.focus.clone())
            .focus(window, cx);
        cx.notify();
    }

    pub(super) fn menu_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(menu) = self.menu else {
            return;
        };
        let key = ui::popup::command_key(event);
        if menu == RedisMenu::Database {
            match key {
                Some("escape") => self.close_menu(window, cx),
                Some("up" | "down" | "tab") => self.navigate_databases(event, window, cx),
                Some("enter" | "return") => self.change_database(window, cx),
                None if matches!(event.keystroke.key.as_str(), "enter" | "return") => {}
                _ => return,
            }
            cx.stop_propagation();
            window.prevent_default();
            return;
        }
        let enabled: Vec<_> = self
            .menu_actions(menu)
            .into_iter()
            .map(|action| self.menu_item(action).2)
            .collect();
        match key {
            Some("escape") => self.close_menu(window, cx),
            Some("up" | "down" | "tab" | "home" | "end") => {
                if let Some(index) = ui::popup::next_index(event, self.menu_index, &enabled) {
                    self.menu_index = index;
                }
            }
            Some("enter" | "return" | "space") => self.run_menu_action(self.menu_index, window, cx),
            _ => {}
        }
        self.menu_scroll.scroll_to_item(self.menu_index);
        cx.notify();
        cx.stop_propagation();
        window.prevent_default();
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::redis_pane;
    use super::*;

    #[gpui::test]
    fn key_header_reuses_empty_tab_space_for_the_connection_address(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx) = redis_pane(app);
        cx.simulate_resize(gpui::size(px(960.), px(520.)));
        view.update_in(cx, |view, _, cx| {
            view.set_layout_size((960., 520.), cx);
            view.state = ConnectionState::Connected;
            cx.notify();
        });
        cx.run_until_parked();
        let address = cx
            .debug_bounds("redis-address")
            .expect("connection address");
        let menu = cx.debug_bounds("redis-pane-menu").unwrap();
        assert!(address.right() <= menu.left());
        assert!(address.top() <= menu.center().y && address.bottom() >= menu.center().y);
        view.update_in(cx, |view, window, cx| view.create_key(window, cx));
        cx.run_until_parked();
        assert!(cx.debug_bounds("redis-address").is_none());
        assert!(cx.debug_bounds("redis-workspace-tabs").is_some());
    }

    #[gpui::test]
    fn key_header_compact_browser_keeps_database_and_pane_actions_in_one_row(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx) = redis_pane(app);
        cx.simulate_resize(gpui::size(px(360.), px(520.)));
        view.update_in(cx, |view, _, cx| {
            view.set_layout_size((360., 520.), cx);
            view.set_pane_close_visible(true, cx);
            view.state = ConnectionState::Connected;
            cx.notify();
        });
        cx.run_until_parked();
        let database = cx.debug_bounds("redis-switch-database").unwrap();
        let menu = cx.debug_bounds("redis-pane-menu").unwrap();
        let close = cx.debug_bounds("redis-close").unwrap();
        assert!(database.right() <= menu.left() && menu.right() <= close.left());
        assert!(database.top() <= menu.center().y && database.bottom() >= menu.center().y);
        assert!(close.right() <= px(360.));
    }

    #[gpui::test]
    fn key_header_shares_the_database_row_without_duplicate_tool_tabs(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx) = redis_pane(app);
        cx.simulate_resize(gpui::size(px(960.), px(520.)));
        view.update_in(cx, |view, _, cx| {
            view.set_layout_size((960., 520.), cx);
            view.state = ConnectionState::Connected;
            view.update_detail(
                b"account:profile:10482".to_vec(),
                KeyInfo {
                    kind: KeyType::String,
                    ttl_ms: -1,
                    length: 1,
                    data: KeyData::String(b"1".to_vec()),
                    next: None,
                },
                PageRequest::default(),
                vec![],
            );
            cx.notify();
        });
        cx.run_until_parked();
        let database = cx.debug_bounds("redis-switch-database").unwrap();
        let tabs = cx.debug_bounds("redis-workspace-tabs").unwrap();
        let first = cx.debug_bounds("redis-key-tab-0").unwrap();
        assert_eq!(first.left(), tabs.left());
        assert!(
            first.size.height <= px(metrics::INPUT)
                && first.top() > tabs.top()
                && first.bottom() < tabs.bottom(),
            "key tabs should occupy an inset row within the workspace header: {first:?}, {tabs:?}"
        );
        assert!(database.center().y >= tabs.top() && database.center().y <= tabs.bottom());
    }

    #[gpui::test]
    fn key_header_retains_access_to_the_full_connection_address(app: &mut gpui::TestAppContext) {
        let (view, cx) = redis_pane(app);
        cx.simulate_resize(gpui::size(px(960.), px(520.)));
        view.update_in(cx, |view, _, cx| {
            view.set_layout_size((960., 520.), cx);
            view.config.host = "::1".into();
            view.config.port = 6380;
            view.config.tls = true;
            cx.notify();
        });
        cx.run_until_parked();
        let menu = cx.debug_bounds("redis-pane-menu").expect("pane actions");
        cx.simulate_click(menu.center(), Default::default());
        cx.simulate_keystrokes("end up ctrl-enter");
        assert!(view.read_with(cx, |view, _| view.menu.is_some()));
        cx.simulate_keystrokes("enter");
        assert_eq!(
            cx.read_from_clipboard()
                .and_then(|item| item.text())
                .as_deref(),
            Some("rediss://[::1]:6380")
        );
    }

    #[gpui::test]
    fn database_picker_offers_confirmed_and_configured_numbers(app: &mut gpui::TestAppContext) {
        let (view, cx) = redis_pane(app);
        cx.update(|window, _| window.activate_window());
        cx.simulate_resize(gpui::size(px(360.), px(520.)));
        view.update_in(cx, |view, _, cx| {
            view.set_layout_size((360., 520.), cx);
            view.state = ConnectionState::Connected;
            view.error = None;
            view.config.database = 27;
            for database in [5, 19] {
                view.complete(
                    Completion::Scan {
                        page: Ok(KeyPage {
                            keys: vec![],
                            next_cursor: 0,
                        }),
                        pattern: b"*".to_vec(),
                        intent: ScanIntent::Database(database),
                    },
                    cx,
                );
            }
            cx.notify();
        });
        cx.run_until_parked();
        let trigger = cx.debug_bounds("redis-switch-database").unwrap();
        cx.simulate_click(trigger.center(), Default::default());
        for selector in ["redis-db-0", "redis-db-5", "redis-db-19", "redis-db-27"] {
            assert!(cx.debug_bounds(selector).is_some(), "{selector}");
        }
        cx.simulate_keystrokes("down");
        view.read_with(cx, |view, cx| {
            assert_eq!(view.database_input.read(cx).value(), "5");
            assert_eq!(view.database, 19);
            assert!(view.busy.is_none());
        });
        cx.simulate_keystrokes("escape");
        view.update_in(cx, |view, window, cx| {
            assert!(view.menu.is_none());
            assert!(
                !view
                    .database_input
                    .read(cx)
                    .focus_handle()
                    .is_focused(window)
            );
        });
        cx.simulate_click(trigger.center(), Default::default());
        cx.simulate_input("2147483648");
        view.read_with(cx, |view, cx| {
            assert_eq!(view.database_input.read(cx).value(), "2147483648");
        });
        cx.simulate_keystrokes("ctrl-enter");
        assert!(cx.debug_bounds("input-validation-error").is_none());
        cx.simulate_keystrokes("enter");
        assert!(cx.debug_bounds("input-validation-error").is_some());
        cx.simulate_keystrokes("escape");
        view.read_with(cx, |view, _| {
            assert!(view.menu.is_none());
            assert_eq!(view.database, 19);
            assert!(view.error.is_none());
        });
        cx.simulate_click(trigger.center(), Default::default());
        view.read_with(cx, |view, cx| {
            let input = view.database_input.read(cx);
            assert_eq!(input.selected_text(), Some("19"));
            assert!(input.validation_message().is_none());
        });
    }

    #[gpui::test]
    fn hiding_the_key_browser_survives_tool_switches_and_compact_navigation(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx) = redis_pane(app);
        view.update_in(cx, |view, window, cx| {
            view.set_layout_size((960., 580.), cx);
            view.state = ConnectionState::Connected;
            view.update_detail(
                b"user".to_vec(),
                KeyInfo {
                    kind: KeyType::String,
                    ttl_ms: -1,
                    length: 1,
                    data: KeyData::String(b"1".to_vec()),
                    next: None,
                },
                PageRequest::default(),
                vec![],
            );
            view.menu = Some(RedisMenu::Pane);
            view.run_menu_action(0, window, cx);
            assert!(view.layout() == Layout::Detail);
            view.select_section(Section::Console, window, cx);
            assert!(
                view.layout() == Layout::Detail,
                "console reopened the key browser"
            );
            view.set_layout_size((430., 500.), cx);
            view.open_key_search(window, cx);
            assert!(view.layout() == Layout::Browser);
            view.select_section(Section::Keys, window, cx);
            view.set_layout_size((960., 580.), cx);
            assert!(view.layout() == Layout::Detail);
            view.open_key_search(window, cx);
            assert!(view.layout() == Layout::Split);
        });
    }
}
