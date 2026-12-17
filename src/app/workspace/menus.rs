use rustterm::i18n::messages as i18n_key;
mod render;
mod tabs;

use super::sidebar::LibraryItem;
use super::{Modal, Workspace};
use crate::app::forms::{Fields, ProfileKind, SettingsSection};
use crate::app::layout::Axis;
use crate::app::pane::{Pane, PaneEvent, SessionTool};
use crate::app::ui;
use gpui::{App, Context, KeyDownEvent, Pixels, Window};
use rustterm::config::{Connection, Profile, Uuid};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Menu {
    File,
    Edit,
    View,
    Session,
    Help,
    NewConnection,
    ConnectionType,
    Tabs(gpui::WindowId),
    Transfers(gpui::WindowId),
    Create,
    Profile(Uuid),
    Group(Uuid),
    Tab(tabs::TabMenu),
}
pub(super) const APPLICATION_MENUS: [(Menu, &str); 5] = [
    (Menu::File, i18n_key::COMMON_FILE),
    (Menu::Edit, i18n_key::COMMON_EDIT),
    (Menu::View, i18n_key::WORKSPACE_VIEW),
    (Menu::Session, i18n_key::WORKSPACE_CONNECTIONS),
    (Menu::Help, i18n_key::COMMON_HELP),
];
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MenuAction {
    FilterType(Option<super::connection_kind::ConnectionKind>),
    ActivateTab(usize),
    ShowTransfers(super::transfers::TransferTarget),
    Palette,
    QuickOpen,
    Forwards,
    NewTerminal,
    NewConnection,
    NewLocal,
    NewSsh,
    NewTelnet,
    NewRedis,
    NewPve,
    NewElasticsearch,
    NewMysql,
    NewClickHouse,
    NewPostgres,
    NewSqlite,
    NewRdp,
    ImportRdp,
    ExportRdp,
    NewGroup,
    NewSubgroup,
    EditGroup,
    DeleteGroup,
    GroupToRoot,
    Settings,
    Updates,
    Lock,
    Quit,
    Copy,
    Paste,
    Search,
    Files,
    Filter,
    SplitHorizontal,
    SplitVertical,
    NextPane,
    NextTab,
    Sidebar,
    Zoom,
    LineNumbers,
    LineTimestamps,
    Highlight,
    Disconnect,
    Close,
    Trust,
    Help,
    EditProfile,
    OpenProfile,
    OpenProfileRight,
    OpenProfileBelow,
    DeleteProfile,
    NewTabSession,
    SessionAlias,
    SetTabPinned(bool),
    CloseTab,
    CloseOtherTabs,
    CloseTabsToRight,
    CloseTabGroup,
}
#[derive(Clone)]
struct MenuItem {
    label: std::borrow::Cow<'static, str>,
    shortcut: &'static str,
    action: MenuAction,
}
impl MenuItem {
    const fn new(label: &'static str, shortcut: &'static str, action: MenuAction) -> Self {
        Self {
            label: std::borrow::Cow::Borrowed(label),
            shortcut,
            action,
        }
    }
}
const BUTTON_MENUS: [Menu; 2] = [Menu::Create, Menu::ConnectionType];
const TAB_BUTTON_INDEX: usize = APPLICATION_MENUS.len() + BUTTON_MENUS.len();
const TRANSFER_BUTTON_INDEX: usize = TAB_BUTTON_INDEX + 1;
pub(super) const MENU_BUTTON_COUNT: usize = TRANSFER_BUTTON_INDEX + 1;

impl Menu {
    pub(super) fn category(self) -> Option<Self> {
        match self {
            Self::File | Self::NewConnection => Some(Self::File),
            Self::Edit | Self::View | Self::Session | Self::Help => Some(self),
            Self::Create
            | Self::Profile(_)
            | Self::Group(_)
            | Self::Tab(_)
            | Self::ConnectionType
            | Self::Tabs(_)
            | Self::Transfers(_) => None,
        }
    }

    pub(super) fn category_index(self) -> Option<usize> {
        let category = self.category()?;
        APPLICATION_MENUS
            .iter()
            .position(|(menu, _)| *menu == category)
    }

    fn button_index(self) -> Option<usize> {
        if matches!(self, Menu::Transfers(_)) {
            return Some(TRANSFER_BUTTON_INDEX);
        }
        if matches!(self, Menu::Tabs(_)) {
            return Some(TAB_BUTTON_INDEX);
        }
        self.category_index().or_else(|| {
            BUTTON_MENUS
                .iter()
                .position(|&menu| menu == self)
                .map(|i| APPLICATION_MENUS.len() + i)
        })
    }

    fn items(self) -> &'static [MenuItem] {
        use MenuAction::*;
        match self {
            Self::ConnectionType | Self::Tabs(_) | Self::Transfers(_) => &[],
            Self::Tab(menu) => menu.items(),
            Self::File => {
                const {
                    &[
                        MenuItem::new(
                            i18n_key::WORKSPACE_NEW_LOCAL_TERMINAL,
                            "Ctrl+Shift+T",
                            NewTerminal,
                        ),
                        MenuItem::new(i18n_key::COMMON_NEW_CONNECTION, "", NewConnection),
                        MenuItem::new(i18n_key::WORKSPACE_QUICK_OPEN_CONNECTION, "", QuickOpen),
                        MenuItem::new(i18n_key::RDP_FILE_IMPORT, "", ImportRdp),
                        MenuItem::new(i18n_key::WORKSPACE_NEW_GROUP, "", NewGroup),
                        MenuItem::new(i18n_key::COMMON_SETTINGS_DIALOG, "Ctrl+,", Settings),
                        MenuItem::new(i18n_key::WORKSPACE_COMMAND_PALETTE, "", Palette),
                        MenuItem::new(i18n_key::SETTINGS_LOCK_RUSTTERM, "Ctrl+Shift+L", Lock),
                        MenuItem::new(i18n_key::WORKSPACE_QUIT, "", Quit),
                    ]
                }
            }
            Self::Edit => {
                const {
                    &[
                        MenuItem::new(i18n_key::WORKSPACE_COPY_SELECTION, "Ctrl+Shift+C", Copy),
                        MenuItem::new(i18n_key::COMMON_PASTE, "Ctrl+Shift+V", Paste),
                        MenuItem::new(i18n_key::REDIS_SEARCH_CURRENT_PANE, "", Search),
                        MenuItem::new(i18n_key::WORKSPACE_FILTER_CONNECTION_PROFILES, "", Filter),
                    ]
                }
            }
            Self::View => {
                const {
                    &[
                        MenuItem::new(i18n_key::WORKSPACE_SHOW_CONNECTION_SIDEBAR, "", Sidebar),
                        MenuItem::new(
                            i18n_key::WORKSPACE_ZOOM_CURRENT_PANE,
                            "Ctrl+Shift+Enter",
                            Zoom,
                        ),
                        MenuItem::new(
                            i18n_key::WORKSPACE_DUPLICATE_CONNECTION_TO_THE_RIGHT,
                            "Ctrl+Shift+D",
                            SplitHorizontal,
                        ),
                        MenuItem::new(
                            i18n_key::WORKSPACE_DUPLICATE_CONNECTION_BELOW,
                            "Ctrl+Shift+E",
                            SplitVertical,
                        ),
                        MenuItem::new(i18n_key::WORKSPACE_NEXT_PANE, "Ctrl+Shift+J", NextPane),
                        MenuItem::new(i18n_key::WORKSPACE_NEXT_TAB, "Ctrl+Tab", NextTab),
                        MenuItem::new(i18n_key::WORKSPACE_SHOW_LINE_NUMBERS, "", LineNumbers),
                        MenuItem::new(
                            i18n_key::SETTINGS_SHOW_OUTPUT_TIMESTAMPS,
                            "",
                            LineTimestamps,
                        ),
                        MenuItem::new(i18n_key::WORKSPACE_TERMINAL_HIGHLIGHTING, "", Highlight),
                    ]
                }
            }
            Self::Session => {
                const {
                    &[
                        MenuItem::new(i18n_key::SFTP_FILE_MANAGER_DIALOG, "Ctrl+Shift+S", Files),
                        MenuItem::new(i18n_key::CONNECTIONS_MANAGE_PORT_FORWARDS, "", Forwards),
                        MenuItem::new(
                            i18n_key::WORKSPACE_DISCONNECT_RECONNECT_CURRENT_PANE,
                            "",
                            Disconnect,
                        ),
                        MenuItem::new(
                            i18n_key::WORKSPACE_CLOSE_CURRENT_PANE,
                            "Ctrl+Shift+W",
                            Close,
                        ),
                        MenuItem::new(i18n_key::WORKSPACE_MANAGE_TRUSTED_HOSTS, "", Trust),
                        MenuItem::new(i18n_key::WORKSPACE_NEW_GROUP, "", NewGroup),
                    ]
                }
            }
            Self::Help => {
                const {
                    &[
                        MenuItem::new(i18n_key::UPDATES_TITLE, "", Updates),
                        MenuItem::new(i18n_key::WORKSPACE_SHORTCUTS_AND_ABOUT_RUSTTERM, "", Help),
                    ]
                }
            }
            Self::NewConnection => {
                let items = Self::Create.items();
                &items[..items.len() - 1]
            }
            Self::Create => {
                const {
                    &[
                        MenuItem::new(i18n_key::WORKSPACE_ADD_SSH_PROFILE, "", NewSsh),
                        MenuItem::new(i18n_key::CONNECTIONS_ADD_TELNET_CONNECTION, "", NewTelnet),
                        MenuItem::new(i18n_key::REDIS_ADD_REDIS_CONNECTION, "", NewRedis),
                        MenuItem::new(i18n_key::PVE_ADD_CONNECTION, "", NewPve),
                        MenuItem::new(i18n_key::ES_ADD_CONNECTION, "", NewElasticsearch),
                        MenuItem::new(i18n_key::DATABASE_ADD_MYSQL_CONNECTION, "", NewMysql),
                        MenuItem::new(
                            i18n_key::DATABASE_ADD_CLICKHOUSE_CONNECTION,
                            "",
                            NewClickHouse,
                        ),
                        MenuItem::new(
                            i18n_key::DATABASE_ADD_POSTGRESQL_CONNECTION,
                            "",
                            NewPostgres,
                        ),
                        MenuItem::new(i18n_key::DATABASE_ADD_SQLITE_DATABASE, "", NewSqlite),
                        MenuItem::new(i18n_key::RDP_ADD_RDP_CONNECTION, "", NewRdp),
                        MenuItem::new(i18n_key::WORKSPACE_ADD_LOCAL_PROFILE, "", NewLocal),
                        MenuItem::new(i18n_key::WORKSPACE_NEW_GROUP, "", NewGroup),
                    ]
                }
            }
            Self::Group(_) => {
                const {
                    &[
                        MenuItem::new(i18n_key::WORKSPACE_NEW_SUBGROUP, "", NewSubgroup),
                        MenuItem::new(i18n_key::WORKSPACE_EDIT_GROUP, "F2", EditGroup),
                        MenuItem::new(i18n_key::WORKSPACE_MOVE_GROUP_TO_ROOT, "", GroupToRoot),
                        MenuItem::new(i18n_key::WORKSPACE_DELETE_GROUP, "Delete", DeleteGroup),
                    ]
                }
            }
            Self::Profile(_) => {
                const {
                    &[
                        MenuItem::new(
                            i18n_key::WORKSPACE_EDIT_CONNECTION_PROFILE,
                            "F2",
                            EditProfile,
                        ),
                        MenuItem::new(i18n_key::WORKSPACE_OPEN_CONNECTION, "Enter", OpenProfile),
                        MenuItem::new(i18n_key::WORKSPACE_OPEN_TO_THE_RIGHT, "", OpenProfileRight),
                        MenuItem::new(i18n_key::WORKSPACE_OPEN_BELOW, "", OpenProfileBelow),
                        MenuItem::new(
                            i18n_key::WORKSPACE_DELETE_CONNECTION_PROFILE,
                            "Delete",
                            DeleteProfile,
                        ),
                    ]
                }
            }
        }
    }

    fn profile(self, profiles: &[Profile]) -> Option<&Profile> {
        let Self::Profile(id) = self else { return None };
        profiles.iter().find(|profile| profile.id == id)
    }
}

impl Workspace {
    fn menu_items(&self, menu: Menu, cx: &App) -> Vec<MenuItem> {
        match menu {
            Menu::ConnectionType => std::iter::once(MenuItem::new(
                i18n_key::WORKSPACE_ALL_TYPES,
                "",
                MenuAction::FilterType(None),
            ))
            .chain(
                super::connection_kind::ConnectionKind::ALL
                    .into_iter()
                    .map(|kind| {
                        MenuItem::new(kind.label(), "", MenuAction::FilterType(Some(kind)))
                    }),
            )
            .collect(),
            Menu::Transfers(host) => self
                .background_transfers(host, cx)
                .into_iter()
                .map(|entry| MenuItem {
                    label: entry.label.into(),
                    shortcut: "",
                    action: MenuAction::ShowTransfers(entry.target),
                })
                .collect(),
            Menu::Tabs(host) => self
                .window_tabs(host)
                .0
                .iter()
                .map(|tab| MenuItem {
                    label: self.workspace_tab_title(tab).into(),
                    shortcut: "",
                    action: MenuAction::ActivateTab(tab.id),
                })
                .collect(),
            Menu::Profile(_)
                if menu
                    .profile(&self.config.profiles)
                    .is_some_and(|p| matches!(p.connection, Connection::Rdp(_))) =>
            {
                let mut items = menu.items().to_vec();
                let delete = items
                    .iter()
                    .position(|i| i.action == MenuAction::DeleteProfile)
                    .unwrap_or(items.len());
                items.insert(
                    delete,
                    MenuItem::new(i18n_key::RDP_FILE_EXPORT, "", MenuAction::ExportRdp),
                );
                items
            }
            _ => menu.items().to_vec(),
        }
    }

    pub(super) fn edit_group(
        &mut self,
        editing: Option<Uuid>,
        parent: Option<Uuid>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.closing
            || self.lock_screen.locked
            || self.modal_in(window).is_some()
            || self.host_state(window).prompts.is_busy()
        {
            return;
        }
        let group = editing.and_then(|id| self.config.groups.iter().find(|g| g.id == id));
        let parent = group.map_or(parent, |g| g.parent);
        let name = group.map(|g| g.name.clone()).unwrap_or_default();
        self.remember_popup_focus(window, cx);
        let fields = Fields::new(vec![(i18n_key::WORKSPACE_GROUP_NAME, name)], cx);
        fields.focus(window, cx);
        self.primary.ui.dialog.modal = Some(Modal::Group {
            editing,
            parent,
            fields,
        });
        if let Some(parent) = parent {
            self.expand_library_group(parent);
        }
        cx.notify();
    }

    pub(super) fn open_group_menu(
        &mut self,
        id: Uuid,
        position: gpui::Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.closing
            || self.lock_screen.locked
            || self.modal_in(window).is_some()
            || self.host_state(window).prompts.is_busy()
            || !self.config.groups.iter().any(|g| g.id == id)
        {
            return;
        }
        self.dismiss_menu(window, cx);
        self.release_rdp_control(cx);
        self.library_selection = Some(LibraryItem::Group(Some(id)));
        self.focus_library(window, cx);
        self.remember_popup_focus(window, cx);
        self.primary.ui.menu.open = Some(Menu::Group(id));
        self.primary.ui.menu.anchor = position;
        self.primary.ui.menu.index = 0;
        self.primary.ui.menu.scroll.scroll_to_item(0);
        self.primary.ui.menu.focus.focus(window);
        cx.notify();
    }

    pub(super) fn application_menu(&self) -> Option<Menu> {
        self.primary.ui.menu.open.and_then(Menu::category)
    }

    pub(super) fn menu_button_bounds(&self, menu: Menu, cx: &Context<Self>) -> gpui::Canvas<()> {
        ui::popup::measure_button(cx, move |this, bounds| {
            let state = match menu {
                Menu::Tabs(id) | Menu::Transfers(id)
                    if id != this.primary.state.handle.window_id() =>
                {
                    let Some(host) = this.detached.get_mut(&id) else {
                        return false;
                    };
                    &mut host.ui.menu
                }
                _ => &mut this.primary.ui.menu,
            };
            if matches!(menu, Menu::Tabs(_) | Menu::Transfers(_)) && state.open != Some(menu) {
                return false;
            }
            let Some(index) = menu.button_index() else {
                return false;
            };
            state.button_bounds[index].replace(bounds) != Some(bounds)
                && state.open.and_then(Menu::button_index) == Some(index)
        })
    }

    pub(super) fn switch_application_menu(
        &mut self,
        menu: Menu,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.application_menu().is_some()
            && menu.category().is_some()
            && self.application_menu() != menu.category()
        {
            self.toggle_menu(menu, window, cx);
        }
    }

    pub(super) fn return_to_parent_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.primary.ui.menu.open != Some(Menu::NewConnection) {
            return;
        }
        self.primary.ui.menu.open = Some(Menu::File);
        self.primary.ui.menu.index = Menu::File
            .items()
            .iter()
            .position(|item| item.action == MenuAction::NewConnection)
            .expect("File contains the new connection submenu");
        self.primary
            .ui
            .menu
            .scroll
            .scroll_to_item(self.primary.ui.menu.index);
        self.primary.ui.menu.focus.focus(window);
        cx.notify();
    }

    pub(super) fn open_profile_menu(
        &mut self,
        id: Uuid,
        position: gpui::Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.closing
            || self.lock_screen.locked
            || self.modal_in(window).is_some()
            || self.host_state(window).prompts.is_busy()
            || !self.config.profiles.iter().any(|profile| profile.id == id)
        {
            return;
        }
        self.dismiss_menu(window, cx);
        self.library_selection = Some(LibraryItem::Profile(id));
        self.release_rdp_control(cx);
        self.focus_library(window, cx);
        self.remember_popup_focus(window, cx);
        self.primary.ui.menu.open = Some(Menu::Profile(id));
        self.primary.ui.menu.anchor = position;
        self.primary.ui.menu.index = 0;
        self.primary.ui.menu.scroll.scroll_to_item(0);
        self.primary.ui.menu.focus.focus(window);
        cx.notify();
    }
    pub(super) fn menu_in(&self, window: &Window) -> Option<Menu> {
        self.ui_for(window).menu.open
    }

    pub(super) fn dismiss_menu(&mut self, window: &mut Window, cx: &App) -> Option<Menu> {
        let menu = self.menu_in(window)?;
        self.ui_for_mut(window).menu.open = None;
        self.restore_popup_focus(window, cx);
        Some(menu)
    }

    pub(super) fn toggle_menu(&mut self, menu: Menu, window: &mut Window, cx: &mut Context<Self>) {
        if self.closing
            || self.lock_screen.locked
            || self.modal_in(window).is_some()
            || self.host_state(window).prompts.is_busy()
        {
            return;
        }
        if self.ui_for(window).menu.open == Some(menu)
            || (menu.category().is_some() && self.application_menu() == menu.category())
        {
            self.dismiss_menu(window, cx);
        } else {
            if self.menu_in(window).is_none() {
                self.remember_popup_focus(window, cx);
            }
            self.release_rdp_control(cx);
            if matches!(menu, Menu::Tabs(_) | Menu::Transfers(_))
                && let Some(index) = menu.button_index()
            {
                self.ui_for_mut(window).menu.button_bounds[index] = None;
            }
            if menu.category().is_some() && self.application_menu().is_none() {
                self.ui_for_mut(window).menu.button_bounds[..APPLICATION_MENUS.len()].fill(None);
            }
            self.ui_for_mut(window).menu.open = Some(menu);
            let items = self.menu_items(menu, cx);
            let index = items
                .iter()
                .position(|item| self.action_enabled(item.action, window, cx))
                .unwrap_or(0);
            if let Some(item) = items.get(index) {
                self.ui_for_mut(window).menu.select(index, item.action);
            }
            self.ui_for(window).menu.scroll.scroll_to_item(0);
            self.ui_for(window).menu.focus.focus(window);
        }
        cx.notify();
    }
    fn align_transfer_menu(&mut self, items: &[MenuItem], window: &mut Window, cx: &App) -> bool {
        let state = &mut self.ui_for_mut(window).menu;
        if let Some(target) = state.transfer
            && let Some(index) = items
                .iter()
                .position(|item| item.action == MenuAction::ShowTransfers(target))
        {
            if state.index != index {
                state.index = index;
                state.scroll.scroll_to_item(index);
            }
            return true;
        }
        self.dismiss_menu(window, cx);
        false
    }

    pub(super) fn menu_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(menu) = self.menu_in(window) else {
            return false;
        };
        if !self.ui_for(window).menu.focus.contains_focused(window, cx) {
            return false;
        }
        let modifiers = event.keystroke.modifiers;
        if modifiers.control || modifiers.alt || modifiers.platform {
            return false;
        }
        let items = self.menu_items(menu, cx);
        if matches!(menu, Menu::Transfers(_)) && !self.align_transfer_menu(&items, window, cx) {
            cx.stop_propagation();
            window.prevent_default();
            cx.notify();
            return true;
        }
        self.ui_for_mut(window).menu.index = self
            .ui_for(window)
            .menu
            .index
            .min(items.len().saturating_sub(1));
        let enabled: Vec<_> = items
            .iter()
            .map(|item| self.action_enabled(item.action, window, cx))
            .collect();
        match event.keystroke.key.as_str() {
            "escape" | "left" if menu == Menu::NewConnection => {
                self.return_to_parent_menu(window, cx);
            }
            "escape" => {
                self.dismiss_menu(window, cx);
            }
            "up" | "down" | "tab" | "home" | "end" => {
                if let Some(index) =
                    ui::popup::next_index(event, self.ui_for(window).menu.index, &enabled)
                {
                    self.ui_for_mut(window)
                        .menu
                        .select(index, items[index].action);
                }
            }
            "right"
                if items
                    .get(self.ui_for(window).menu.index)
                    .map(|item| item.action)
                    == Some(MenuAction::NewConnection) =>
            {
                self.menu_action(MenuAction::NewConnection, window, cx);
            }
            "left" | "right" => {
                if let Some(index) = menu.category_index() {
                    let count = APPLICATION_MENUS.len();
                    let next = if event.keystroke.key == "left" {
                        (index + count - 1) % count
                    } else {
                        (index + 1) % count
                    };
                    self.switch_application_menu(APPLICATION_MENUS[next].0, window, cx);
                }
            }
            "f2" if matches!(menu, Menu::Profile(_)) => {
                self.menu_action(MenuAction::EditProfile, window, cx)
            }
            "f2" if matches!(menu, Menu::Group(_)) => {
                self.menu_action(MenuAction::EditGroup, window, cx)
            }
            "delete" if matches!(menu, Menu::Group(_)) => {
                self.menu_action(MenuAction::DeleteGroup, window, cx)
            }
            "delete" if matches!(menu, Menu::Profile(_)) => {
                self.menu_action(MenuAction::DeleteProfile, window, cx)
            }
            "enter" | "return" | "space" => {
                if let Some(item) = items.get(self.ui_for(window).menu.index) {
                    self.menu_action(item.action, window, cx);
                }
            }
            _ => {}
        }
        if let Some(menu) = self.ui_for(window).menu.open {
            if menu == Menu::NewConnection {
                self.ui_for(window)
                    .menu
                    .submenu_scroll
                    .scroll_to_item(self.ui_for(window).menu.index);
            } else {
                self.ui_for(window)
                    .menu
                    .scroll
                    .scroll_to_item(self.ui_for(window).menu.index);
            }
        }
        cx.stop_propagation();
        window.prevent_default();
        cx.notify();
        true
    }
    fn action_enabled(&self, action: MenuAction, window: &Window, cx: &App) -> bool {
        if self.lock_screen.locked {
            return false;
        }
        use MenuAction::*;
        if action.is_tab_action() {
            return self.tab_action_enabled(action, window, cx);
        }
        if matches!(action, NewSubgroup | EditGroup | DeleteGroup | GroupToRoot) {
            return self
                .primary
                .ui
                .menu
                .open
                .and_then(|menu| match menu {
                    Menu::Group(id) => Some(id),
                    _ => None,
                })
                .and_then(|id| self.config.groups.iter().find(|g| g.id == id))
                .is_some_and(|g| action != GroupToRoot || g.parent.is_some());
        }
        if action == ExportRdp {
            return self
                .primary
                .ui
                .menu
                .open
                .and_then(|menu| menu.profile(&self.config.profiles))
                .is_some_and(|p| matches!(p.connection, Connection::Rdp(_)));
        }
        if matches!(action, NewConnection) {
            return self.application_menu() == Some(Menu::File);
        }
        let focused = self.window_focus(window);
        let pane = self.panes.get(&focused);
        let overlay = self.window_dock(window).overlay;
        if matches!(
            action,
            EditProfile | OpenProfile | OpenProfileRight | OpenProfileBelow | DeleteProfile
        ) {
            return self
                .primary
                .ui
                .menu
                .open
                .and_then(|menu| menu.profile(&self.config.profiles))
                .is_some()
                && (!matches!(action, OpenProfileRight | OpenProfileBelow)
                    || (!overlay && pane.is_some()));
        }
        // Utility overlays cover pane content; workspace navigation stays available.
        if overlay
            && matches!(
                action,
                Copy | Paste
                    | Search
                    | SplitHorizontal
                    | SplitVertical
                    | Zoom
                    | LineNumbers
                    | LineTimestamps
                    | Highlight
                    | Disconnect
                    | Close
            )
        {
            return false;
        }
        if matches!(action, Files) {
            return self.files.contains_key(&focused)
                || pane.is_some_and(
                    |p| matches!(p, Pane::Terminal(view) if view.read(cx).sftp_client().is_some()),
                );
        }
        if matches!(action, Forwards) {
            return true;
        }
        if matches!(action, Copy | Paste) {
            return match pane {
                Some(Pane::Terminal(view)) => {
                    let view = view.read(cx);
                    view.history_actions_allowed(cx)
                        && (matches!(action, Copy)
                            || view
                                .history_run()
                                .is_some_and(|run| view.can_insert_history_command(run)))
                }
                Some(Pane::Database(_) | Pane::Elasticsearch(_)) => true,
                _ => false,
            };
        }
        if matches!(action, LineNumbers | LineTimestamps | Highlight) {
            return matches!(pane, Some(Pane::Terminal(_)));
        }
        if matches!(action, Search) {
            return pane.is_some_and(Pane::can_search);
        }
        if matches!(action, Zoom) {
            let (tab, zoomed) = self.window_selection(window);
            return zoomed.is_some() || tab.is_some_and(|tab| tab.layout.is_split());
        }
        !matches!(
            action,
            Copy | Paste
                | Search
                | SplitHorizontal
                | SplitVertical
                | NextPane
                | Disconnect
                | Close
                | Zoom
        ) || pane.is_some()
    }
    pub(super) fn menu_action(
        &mut self,
        action: MenuAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.closing
            || self.lock_screen.locked
            || self.modal_in(window).is_some()
            || self.host_state(window).prompts.is_busy()
            || !self.action_enabled(action, window, cx)
        {
            cx.notify();
            return;
        }
        if matches!(action, MenuAction::NewConnection) {
            if self.ui_for(window).menu.open != Some(Menu::NewConnection) {
                self.ui_for_mut(window).menu.open = Some(Menu::NewConnection);
                self.ui_for_mut(window).menu.index = 0;
                self.ui_for(window).menu.submenu_scroll.scroll_to_item(0);
                self.ui_for(window).menu.focus.focus(window);
                cx.notify();
            }
            return;
        }
        if action.is_tab_action() {
            self.tab_menu_action(action, window, cx);
            return;
        }
        let menu = self.dismiss_menu(window, cx);
        let group = menu.and_then(|menu| match menu {
            Menu::Group(id) => Some(id),
            _ => None,
        });
        let profile = menu
            .and_then(|menu| menu.profile(&self.config.profiles))
            .cloned();
        use MenuAction::*;
        if matches!(action, Copy | Paste | Search | Disconnect | Close | Zoom) {
            self.restore_focus(window, cx);
        }
        let focused = self.window_focus(window);
        match action {
            FilterType(kind) => {
                self.connection_type = kind;
                self.library_selection = None;
                self.sidebar_scroll.scroll_to_item(0);
                self.session_filter.read(cx).focus_handle().focus(window);
                cx.notify();
            }
            ShowTransfers(id) => self.show_transfers(id, window, cx),
            ActivateTab(id) => self.select_hosted_tab(id, window, cx),
            NewTabSession | SessionAlias | SetTabPinned(_) | CloseTab | CloseOtherTabs
            | CloseTabsToRight | CloseTabGroup => {
                return;
            }
            NewConnection => self.toggle_menu(Menu::NewConnection, window, cx),
            Palette => self.toggle_palette(super::palette::PaletteScope::Commands, window, cx),
            QuickOpen => self.toggle_palette(super::palette::PaletteScope::Connections, window, cx),
            Forwards => self.open_tunnels(window, cx),
            EditProfile | OpenProfile | OpenProfileRight | OpenProfileBelow | DeleteProfile => {
                let Some(profile) = profile else { return };
                match action {
                    EditProfile => {
                        let kind = match &profile.connection {
                            Connection::Local(_) => ProfileKind::Local,
                            Connection::Ssh(_) => ProfileKind::Ssh,
                            Connection::Telnet(_) => ProfileKind::Telnet,
                            Connection::Redis(_) => ProfileKind::Redis,
                            Connection::Pve(_) => ProfileKind::Pve,
                            Connection::Elasticsearch(_) => ProfileKind::Elasticsearch,
                            Connection::Mysql(_) => ProfileKind::Mysql,
                            Connection::ClickHouse(_) => ProfileKind::ClickHouse,
                            Connection::Postgres(_) => ProfileKind::Postgres,
                            Connection::Sqlite(_) => ProfileKind::Sqlite,
                            Connection::Rdp(_) => ProfileKind::Rdp,
                        };
                        self.edit_profile(Some(profile), kind, window, cx);
                    }
                    OpenProfile => self.open_or_focus_profile(profile, window, cx),
                    OpenProfileRight => {
                        self.connect_profile(profile, Some(Axis::Horizontal), window, cx)
                    }
                    OpenProfileBelow => {
                        self.connect_profile(profile, Some(Axis::Vertical), window, cx)
                    }
                    DeleteProfile => self.delete_profile(profile.id, window, cx),
                    _ => return,
                }
            }
            NewTerminal => self.pane_event(&PaneEvent::NewTab, window, cx),
            NewLocal => self.edit_profile(None, ProfileKind::Local, window, cx),
            NewSsh => self.edit_profile(None, ProfileKind::Ssh, window, cx),
            NewTelnet => self.edit_profile(None, ProfileKind::Telnet, window, cx),
            NewPve => self.edit_profile(None, ProfileKind::Pve, window, cx),
            NewElasticsearch => self.edit_profile(None, ProfileKind::Elasticsearch, window, cx),
            NewRedis => self.edit_profile(None, ProfileKind::Redis, window, cx),
            NewMysql => self.edit_profile(None, ProfileKind::Mysql, window, cx),
            NewClickHouse => self.edit_profile(None, ProfileKind::ClickHouse, window, cx),
            NewPostgres => self.edit_profile(None, ProfileKind::Postgres, window, cx),
            NewSqlite => self.edit_profile(None, ProfileKind::Sqlite, window, cx),
            ImportRdp => self.pick_rdp_file(None, window, cx),
            ExportRdp => {
                if let Some(profile) = profile {
                    self.pick_rdp_file(Some(profile), window, cx)
                }
            }
            NewRdp => self.edit_profile(None, ProfileKind::Rdp, window, cx),
            NewGroup => self.edit_group(None, None, window, cx),
            NewSubgroup => self.edit_group(None, group, window, cx),
            EditGroup => self.edit_group(group, None, window, cx),
            DeleteGroup => {
                if let Some(id) = group {
                    self.delete_group(id, window, cx);
                }
            }
            GroupToRoot => {
                if let Some(id) = group
                    && self.config.move_group(id, None, None).is_ok()
                {
                    self.save(cx);
                }
            }
            Settings => self.open_settings(SettingsSection::General, window, cx),
            Updates => self.open_settings(SettingsSection::Updates, window, cx),
            Lock => self.lock_workspace(window, cx),
            Quit => {
                self.request_exit(window, cx);
            }
            Files => self.open_session_tool(SessionTool::Files, window, cx),
            Search => {
                if let Some(pane) = self.panes.get(&focused) {
                    pane.open_search(window, cx);
                }
            }
            Copy | Paste | Disconnect => match self.panes.get(&focused) {
                Some(Pane::Pending(view)) => {
                    if matches!(action, Disconnect) && !view.read(cx).scheduled() {
                        self.pane_event(
                            &crate::app::pane::PaneEvent::Reconnect(focused),
                            window,
                            cx,
                        );
                    }
                }
                Some(Pane::Terminal(pane)) => pane.update(cx, |p, cx| match action {
                    Copy => p.copy_selection(cx),
                    Paste => p.paste(window, cx),
                    _ => p.disconnect_or_reconnect(cx),
                }),
                Some(Pane::Pve(pane)) => {
                    if matches!(action, Disconnect) {
                        pane.update(cx, |p, cx| p.disconnect_or_reconnect(cx));
                    }
                }
                Some(Pane::PveConsole(_)) if matches!(action, Disconnect) => {
                    self.confirm_hosted_close(vec![focused], window, cx)
                }
                Some(Pane::PveConsole(_)) => {}
                Some(Pane::Elasticsearch(pane)) => pane.update(cx, |p, cx| match action {
                    Copy => p.copy_json(cx),
                    Paste => p.paste_query(window, cx),
                    _ => p.disconnect_or_reconnect(cx),
                }),
                Some(Pane::Redis(pane)) => {
                    if matches!(action, Disconnect) {
                        pane.update(cx, |p, cx| p.disconnect_or_reconnect(cx));
                    }
                }
                Some(Pane::Database(pane)) => pane.update(cx, |p, cx| match action {
                    Copy => p.copy_selection(window, cx),
                    Paste => p.paste_sql(window, cx),
                    _ => p.disconnect_or_reconnect(window, cx),
                }),
                Some(Pane::Rdp(pane)) => {
                    if matches!(action, Disconnect) {
                        pane.update(cx, |p, cx| p.disconnect_or_reconnect(cx));
                    }
                }
                None => {}
            },
            Filter => {
                if !self.sidebar_visible {
                    self.toggle_sidebar(window, cx);
                }
                self.session_filter.read(cx).focus(window);
            }
            Sidebar => self.toggle_sidebar(window, cx),
            Zoom => self.toggle_zoom(window, cx),
            SplitHorizontal => self.split(Axis::Horizontal, window, cx),
            SplitVertical => self.split(Axis::Vertical, window, cx),
            NextPane => self.pane_event(&PaneEvent::NextPane, window, cx),
            NextTab => {
                self.preview_tab_switch(false, window, cx);
                self.commit_tab_switch(window, cx);
            }
            LineNumbers | LineTimestamps | Highlight => {
                if matches!(action, LineNumbers) {
                    self.config.settings.line_numbers = !self.config.settings.line_numbers;
                } else if matches!(action, LineTimestamps) {
                    self.config.settings.line_timestamps = !self.config.settings.line_timestamps;
                } else {
                    self.config.settings.highlight = !self.config.settings.highlight;
                }
                for pane in self.panes.values() {
                    pane.apply_settings(&self.config.settings, cx);
                }
                self.save(cx);
            }
            Close => self.confirm_hosted_close(vec![focused], window, cx),
            Trust => self.open_trust(window, cx),
            Help => {
                self.remember_popup_focus(window, cx);
                self.primary.ui.dialog.modal = Some(Modal::Help);
            }
        }
        cx.notify();
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use rustterm::config::LocalConfig;

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn disabled_zoom_explains_the_split_requirement_and_does_not_run(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, owner, cx) = super::super::test_support::workspace(app, Default::default());
        cx.update(|window, _| window.activate_window());
        cx.simulate_resize(gpui::size(gpui::px(1000.), gpui::px(560.)));
        cx.run_until_parked();
        owner.update_in(cx, |ws, window, cx| ws.toggle_menu(Menu::View, window, cx));
        cx.run_until_parked();
        owner.read_with(cx, |ws, _| {
            assert_eq!(ws.primary.ui.menu.open, Some(Menu::View))
        });
        assert!(cx.debug_bounds("workspace-popup").is_some());
        let button = cx.debug_bounds("menu-zoom").unwrap();
        cx.simulate_mouse_move(button.center(), None, Default::default());
        cx.run_until_parked();
        cx.background_executor
            .advance_clock(std::time::Duration::from_secs(1));
        cx.run_until_parked();
        assert!(cx.debug_bounds("ui-tooltip").is_some());
        cx.simulate_click(button.center(), Default::default());
        owner.read_with(cx, |ws, _| {
            assert!(ws.primary.zoomed.is_none());
            assert_eq!(ws.primary.ui.menu.open, Some(Menu::View));
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn terminal_actions_align_with_the_menu_button_instead_of_the_pane_edge(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, _workspace, cx) = super::super::test_support::workspace(app, Default::default());
        cx.update(|window, _| window.activate_window());
        cx.simulate_resize(gpui::size(gpui::px(1140.), gpui::px(600.)));
        cx.run_until_parked();
        let button = cx.debug_bounds("terminal-menu-trigger").unwrap();
        cx.simulate_click(button.center(), Default::default());
        let menu = cx.debug_bounds("terminal-menu-popup").unwrap();
        assert!(
            (button.right() - menu.right()).abs() <= gpui::px(1.),
            "{button:?} {menu:?}"
        );
        assert!(menu.top() >= button.bottom());
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn sidebar_menus_follow_the_trigger_even_when_the_pointer_is_elsewhere(
        app: &mut gpui::TestAppContext,
    ) {
        use gpui::px;
        let mut config = rustterm::config::AppConfig::default();
        config.settings.sidebar_visible = true;
        let (_dir, workspace, cx) = super::super::test_support::workspace(app, config);
        cx.update(|window, _| window.activate_window());
        cx.simulate_resize(gpui::size(px(1160.), px(760.)));
        cx.run_until_parked();
        cx.update(|window, _| assert!(window.is_window_active()));
        for (menu, id) in [
            (Menu::Create, "library-actions"),
            (Menu::ConnectionType, "connection-type-filter"),
        ] {
            workspace.update_in(cx, |ws, window, cx| ws.toggle_menu(menu, window, cx));
            for width in [1160., 990.] {
                cx.simulate_resize(gpui::size(px(width), px(760.)));
                cx.run_until_parked();
                cx.update(|_, cx| assert_eq!(workspace.read(cx).primary.ui.menu.open, Some(menu)));
                let button = cx.debug_bounds(id).unwrap();
                let popup = cx.debug_bounds("workspace-popup").unwrap();
                let measured = cx.update(|_, cx| {
                    workspace.read(cx).primary.ui.menu.button_bounds[menu.button_index().unwrap()]
                });
                assert!(
                    (popup.right() - button.right()).abs() <= px(1.),
                    "{width} {button:?} {popup:?} {measured:?}"
                );
                assert!(popup.top() >= button.bottom());
            }
            if menu == Menu::ConnectionType {
                cx.simulate_resize(gpui::size(px(430.), px(600.)));
                cx.run_until_parked();
                cx.update(|_, cx| assert!(!workspace.read(cx).sidebar_visible));
            } else {
                cx.simulate_keystrokes("escape");
            }
            cx.update(|_, cx| assert!(workspace.read(cx).primary.ui.menu.open.is_none()));
        }
    }

    #[test]
    fn profile_menu_keeps_its_target_across_reordering_and_never_substitutes_another_profile() {
        let target = Profile::local("target", LocalConfig::default());
        let other = Profile::local("other", LocalConfig::default());
        let menu = Menu::Profile(target.id);
        let mut profiles = vec![target.clone(), other];
        profiles.reverse();
        assert_eq!(menu.profile(&profiles).unwrap().id, target.id);

        profiles
            .iter_mut()
            .find(|profile| profile.id == target.id)
            .unwrap()
            .name = "updated".into();
        assert_eq!(menu.profile(&profiles).unwrap().name, "updated");

        profiles.retain(|profile| profile.id != target.id);
        assert!(menu.profile(&profiles).is_none());
        assert!(Menu::File.profile(&profiles).is_none());
    }
}
