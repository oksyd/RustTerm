use rustterm::i18n::messages as i18n_key;
mod availability;
mod render;
mod search;

pub(super) use search::MenuSearch;
mod tabs;

use super::sidebar::LibraryItem;
use super::targets::DesktopTarget;
use super::{Modal, Workspace};
use crate::app::connection_kind::ConnectionKind;
use crate::app::forms::SettingsSection;
use crate::app::layout::Axis;
use crate::app::pane::{Pane, PaneCommand, PaneEvent, SessionTool};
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
    Child(ChildMenu),
    ConnectionType,
    Tabs(gpui::WindowId),
    Transfers(gpui::WindowId),
    Notices(gpui::WindowId),
    Create,
    Profile(Uuid),
    Group(Uuid),
    Tab(tabs::TabMenu),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ChildMenu {
    NewConnection,
    RecentlyClosed(Option<tabs::TabMenu>),
}

impl ChildMenu {
    fn parent(self) -> Menu {
        match self {
            Self::NewConnection | Self::RecentlyClosed(None) => Menu::File,
            Self::RecentlyClosed(Some(context)) => Menu::Tab(context),
        }
    }
}
pub(super) const APPLICATION_MENUS: [(Menu, &str); 5] = [
    (Menu::File, i18n_key::COMMON_FILE),
    (Menu::Edit, i18n_key::COMMON_EDIT),
    (Menu::View, i18n_key::WORKSPACE_VIEW),
    (Menu::Session, i18n_key::WORKSPACE_CONNECTIONS),
    (Menu::Help, i18n_key::COMMON_HELP),
];

impl DesktopTarget {
    fn element_id(self, action: &str) -> gpui::ElementId {
        gpui::ElementId::NamedInteger(
            format!("{action}-{}", self.epoch).into(),
            self.view.as_u64(),
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MenuAction {
    FilterType(Option<ConnectionKind>),
    ActivateTab { tab: usize, pane: usize },
    ShowTransfers(super::transfers::TransferTarget),
    ReviewRdpFiles,
    ShowNotice { id: u64, pane: Option<usize> },
    Palette,
    QuickOpen,
    Forwards,
    Session(PaneCommand),
    ReopenClosedTab(usize),
    OpenChild(ChildMenu),
    NewProfile(ConnectionKind),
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
    NextTab,
    Sidebar,
    LineNumbers,
    LineTimestamps,
    Highlight,
    Disconnect,
    TerminalConnection(crate::app::terminal_view::ConnectionTarget),
    DisconnectDesktop(DesktopTarget),
    ReconnectDesktop(DesktopTarget),
    Trust,
    Help,
    EditProfile,
    OpenProfile,
    OpenProfileRight,
    OpenProfileBelow,
    ReviewTunnelUsers,
    DeleteProfile,
    NewTabSession,
    SessionAlias,
    SetTabPinned(bool),
    CloseTab,
    CloseOtherTabs,
    CloseTabsToRight,
    CloseTabGroup,
}

// The index is scoped to the current rows. Commands remain bound to stable tab and pane IDs.
#[derive(Clone, PartialEq, Eq)]
struct TabRow {
    index: usize,
    database: super::connection_labels::SessionDatabase,
    group_line: Option<usize>,
    directory_line: Option<usize>,
}

#[derive(Clone, PartialEq, Eq)]
enum RowContext {
    Plain,
    Tab(TabRow),
    File(String),
}

#[derive(Clone, PartialEq, Eq)]
struct MenuItem {
    label: std::borrow::Cow<'static, str>,
    details: Vec<String>,
    context: RowContext,
    shortcut: &'static str,
    action: MenuAction,
}
impl MenuItem {
    fn tab(&self) -> Option<&TabRow> {
        match &self.context {
            RowContext::Tab(tab) => Some(tab),
            _ => None,
        }
    }

    const fn session(label: &'static str, command: PaneCommand) -> Self {
        Self::new(label, "", MenuAction::Session(command))
    }

    fn bind_connection(&mut self, pane: &Pane, cx: &App) {
        *self = match pane {
            Pane::Terminal(view) => {
                let (target, command) = view.read(cx).connection_command();
                Self::new(
                    command.label,
                    command.shortcut,
                    MenuAction::TerminalConnection(target),
                )
            }
            Pane::Rdp(view) => {
                let target = DesktopTarget::new(view, cx);
                if view.read(cx).is_running() {
                    Self::new(
                        i18n_key::COMMON_DISCONNECT,
                        "",
                        MenuAction::DisconnectDesktop(target),
                    )
                } else {
                    Self::new(
                        i18n_key::COMMON_RECONNECT,
                        "",
                        MenuAction::ReconnectDesktop(target),
                    )
                }
            }
            _ => return,
        };
    }

    fn binding<'a>(&self, config: &'a rustterm::config::Settings) -> &'a str {
        use rustterm::config::ShortcutAction;
        match self.action {
            MenuAction::Session(command) => command.shortcut(),
            MenuAction::Palette => config.shortcuts.label(ShortcutAction::Palette),
            MenuAction::QuickOpen => config.shortcuts.label(ShortcutAction::QuickOpen),
            MenuAction::Sidebar => config.shortcuts.label(ShortcutAction::Sidebar),
            MenuAction::Search => config.shortcuts.label(ShortcutAction::Search),
            MenuAction::Files => {
                rustterm::config::ShortcutChord::fixed_label(i18n_key::WORKSPACE_SFTP_FILE_MANAGER)
            }
            MenuAction::Copy
            | MenuAction::Paste
            | MenuAction::NextTab
            | MenuAction::Settings
            | MenuAction::Lock => rustterm::config::ShortcutChord::fixed_label(&self.label),
            _ => self.shortcut,
        }
    }

    const fn new(label: &'static str, shortcut: &'static str, action: MenuAction) -> Self {
        Self {
            label: std::borrow::Cow::Borrowed(label),
            details: Vec::new(),
            context: RowContext::Plain,
            shortcut,
            action,
        }
    }
}
const BUTTON_MENUS: [Menu; 2] = [Menu::Create, Menu::ConnectionType];
// Only the open window-local menu measures its trigger.
const WINDOW_BUTTON_INDEX: usize = APPLICATION_MENUS.len() + BUTTON_MENUS.len();
pub(super) const MENU_BUTTON_COUNT: usize = WINDOW_BUTTON_INDEX + 1;

impl Menu {
    fn root(self) -> Self {
        match self {
            Self::Child(child) => child.parent(),
            other => other,
        }
    }

    fn host_id(self) -> Option<gpui::WindowId> {
        match self {
            Self::Tabs(id) | Self::Transfers(id) | Self::Notices(id) => Some(id),
            _ => None,
        }
    }

    pub(super) fn category(self) -> Option<Self> {
        match self {
            Self::Child(child) => child.parent().category(),
            Self::File => Some(Self::File),
            Self::Edit | Self::View | Self::Session | Self::Help => Some(self),
            Self::Create
            | Self::Profile(_)
            | Self::Group(_)
            | Self::Tab(_)
            | Self::ConnectionType
            | Self::Tabs(_)
            | Self::Transfers(_)
            | Self::Notices(_) => None,
        }
    }

    pub(super) fn category_index(self) -> Option<usize> {
        let category = self.category()?;
        APPLICATION_MENUS
            .iter()
            .position(|(menu, _)| *menu == category)
    }

    fn button_index(self) -> Option<usize> {
        if self.host_id().is_some() {
            return Some(WINDOW_BUTTON_INDEX);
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
            Self::ConnectionType
            | Self::Create
            | Self::Child(ChildMenu::NewConnection)
            | Self::Tabs(_)
            | Self::Transfers(_)
            | Self::Notices(_)
            | Self::Child(ChildMenu::RecentlyClosed(_)) => &[],
            Self::Tab(menu) => menu.items(),
            Self::File => {
                const {
                    &[
                        MenuItem::session(
                            i18n_key::WORKSPACE_NEW_LOCAL_TERMINAL,
                            PaneCommand::NewTab,
                        ),
                        MenuItem::new(
                            i18n_key::COMMON_NEW_CONNECTION,
                            "",
                            OpenChild(ChildMenu::NewConnection),
                        ),
                        MenuItem::new(i18n_key::WORKSPACE_QUICK_OPEN_CONNECTION, "", QuickOpen),
                        MenuItem::new(i18n_key::RDP_FILE_IMPORT, "", ImportRdp),
                        MenuItem::new(i18n_key::WORKSPACE_NEW_GROUP, "", NewGroup),
                        MenuItem::new(i18n_key::COMMON_SETTINGS_DIALOG, "", Settings),
                        MenuItem::new(i18n_key::WORKSPACE_COMMAND_PALETTE, "", Palette),
                        MenuItem::new(i18n_key::SETTINGS_LOCK_RUSTTERM, "", Lock),
                        MenuItem::new(i18n_key::WORKSPACE_QUIT, "", Quit),
                    ]
                }
            }
            Self::Edit => {
                const {
                    &[
                        MenuItem::new(i18n_key::WORKSPACE_COPY_SELECTION, "", Copy),
                        MenuItem::new(i18n_key::COMMON_PASTE, "", Paste),
                        MenuItem::new(i18n_key::REDIS_SEARCH_CURRENT_PANE, "", Search),
                        MenuItem::new(i18n_key::WORKSPACE_FILTER_CONNECTION_PROFILES, "", Filter),
                    ]
                }
            }
            Self::View => {
                const {
                    &[
                        MenuItem::new(i18n_key::WORKSPACE_SHOW_CONNECTION_SIDEBAR, "", Sidebar),
                        MenuItem::session(i18n_key::WORKSPACE_ZOOM_CURRENT_PANE, PaneCommand::Zoom),
                        MenuItem::session(
                            i18n_key::WORKSPACE_DUPLICATE_CONNECTION_TO_THE_RIGHT,
                            PaneCommand::Split(Axis::Horizontal),
                        ),
                        MenuItem::session(
                            i18n_key::WORKSPACE_DUPLICATE_CONNECTION_BELOW,
                            PaneCommand::Split(Axis::Vertical),
                        ),
                        MenuItem::session(i18n_key::WORKSPACE_NEXT_PANE, PaneCommand::NextPane),
                        MenuItem::new(i18n_key::WORKSPACE_NEXT_TAB, "", NextTab),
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
                        MenuItem::new(i18n_key::SFTP_FILE_MANAGER_DIALOG, "", Files),
                        MenuItem::new(i18n_key::CONNECTIONS_MANAGE_PORT_FORWARDS, "", Forwards),
                        MenuItem::new(
                            i18n_key::WORKSPACE_DISCONNECT_RECONNECT_CURRENT_PANE,
                            "",
                            Disconnect,
                        ),
                        MenuItem::session(
                            i18n_key::WORKSPACE_CLOSE_CURRENT_PANE,
                            PaneCommand::Close,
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
                        MenuItem::new(i18n_key::WORKSPACE_ABOUT_RUSTTERM, "", Help),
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
    pub(super) fn palette_commands(&self) -> Vec<(MenuAction, &'static str, &str)> {
        use MenuAction::*;
        [Menu::File, Menu::Edit, Menu::View, Menu::Session]
            .into_iter()
            .flat_map(Menu::items)
            .filter(|item| {
                matches!(
                    item.action,
                    QuickOpen
                        | Settings
                        | Lock
                        | Search
                        | Files
                        | Forwards
                        | Session(
                            PaneCommand::NewTab
                                | PaneCommand::Split(_)
                                | PaneCommand::Zoom
                                | PaneCommand::NextPane
                        )
                )
            })
            .map(|item| {
                (
                    item.action,
                    item.label.as_ref(),
                    item.binding(&self.config.settings),
                )
            })
            .collect()
    }

    fn tab_menu_entries(&self, host: gpui::WindowId, searching: bool, cx: &App) -> Vec<MenuItem> {
        let tabs = self.window_tabs(host).0;
        let routes = crate::app::route_labels::RouteLabels::new(&self.config);
        let groups = std::cell::LazyCell::new(|| self.tab_group_paths());
        let row = |index: usize, pane, label: String, detailed: bool| {
            let details = self.tab_details(pane, detailed.then(|| &*groups), &routes, cx);
            MenuItem {
                label: label.into(),
                details: details.lines,
                context: RowContext::Tab(TabRow {
                    index,
                    database: details.database,
                    group_line: details.group_line,
                    directory_line: details.directory_line,
                }),
                shortcut: "",
                action: MenuAction::ActivateTab {
                    tab: tabs[index].id,
                    pane,
                },
            }
        };
        // Search the split tree in layout order, including panes hidden by zoom
        // or a narrow window. Browsing still takes exactly one row per tab.
        if searching {
            return tabs
                .iter()
                .enumerate()
                .flat_map(|(index, tab)| {
                    tab.layout.pane_ids().map(move |pane| {
                        let label = self
                            .pane_display_name(pane)
                            .unwrap_or_else(|| tab.title.clone());
                        row(index, pane, label, true)
                    })
                })
                .collect();
        }
        let names: Vec<_> = tabs
            .iter()
            .map(|tab| self.workspace_tab_title(tab))
            .collect();
        let mut counts = std::collections::HashMap::new();
        for name in &names {
            *counts.entry(name).or_insert(0usize) += 1;
        }
        tabs.iter()
            .zip(&names)
            .enumerate()
            .map(|(index, (tab, name))| {
                let detailed = counts.get(name).is_some_and(|count| *count > 1);
                row(index, tab.focused, name.clone(), detailed)
            })
            .collect()
    }

    fn menu_items(&self, menu: Menu, cx: &App) -> Vec<MenuItem> {
        self.menu_rows(menu, false, cx)
    }

    fn menu_rows(&self, menu: Menu, searching: bool, cx: &App) -> Vec<MenuItem> {
        match menu {
            Menu::Session => {
                let mut items = menu.items().to_vec();
                if let Some(pane) = self.panes.get(&self.primary.focused())
                    && let Some(item) = items
                        .iter_mut()
                        .find(|item| item.action == MenuAction::Disconnect)
                {
                    item.bind_connection(pane, cx);
                }
                items
            }
            Menu::File | Menu::Tab(_) => {
                let mut items = menu.items().to_vec();
                if let Some((id, _)) = self.last_closed_tab() {
                    let index = items
                        .iter()
                        .position(|item| item.action == MenuAction::ImportRdp)
                        .unwrap_or(items.len());
                    items.insert(
                        index,
                        MenuItem::new(
                            i18n_key::WORKSPACE_REOPEN_CLOSED_TAB,
                            "",
                            MenuAction::ReopenClosedTab(id),
                        ),
                    );
                    if self.recent_tabs(false).len() > 1 {
                        let tab = if let Menu::Tab(context) = menu {
                            Some(context)
                        } else {
                            None
                        };
                        items.insert(
                            index + 1,
                            MenuItem::new(
                                i18n_key::WORKSPACE_RECENTLY_CLOSED,
                                "",
                                MenuAction::OpenChild(ChildMenu::RecentlyClosed(tab)),
                            ),
                        );
                    }
                }
                items
            }
            Menu::Child(ChildMenu::RecentlyClosed(_)) => self
                .recent_tabs(searching)
                .map(|(id, label, details)| MenuItem {
                    label: label.into(),
                    details,
                    context: RowContext::Plain,
                    shortcut: "",
                    action: MenuAction::ReopenClosedTab(id),
                })
                .collect(),
            Menu::Create | Menu::Child(ChildMenu::NewConnection) => ConnectionKind::ALL
                .into_iter()
                .map(|kind| MenuItem::new(kind.label(), "", MenuAction::NewProfile(kind)))
                .collect(),
            Menu::ConnectionType => {
                std::iter::once(MenuItem::new(
                    i18n_key::WORKSPACE_ALL_TYPES,
                    "",
                    MenuAction::FilterType(None),
                ))
                .chain(ConnectionKind::ALL.into_iter().map(|kind| {
                    MenuItem::new(kind.label(), "", MenuAction::FilterType(Some(kind)))
                }))
                .collect()
            }
            Menu::Notices(host) => self
                .notice_entries(host)
                .map(|(id, pane, caption)| MenuItem {
                    label: caption.into(),
                    details: Vec::new(),
                    context: RowContext::Plain,
                    shortcut: "",
                    action: MenuAction::ShowNotice { id, pane },
                })
                .collect(),
            Menu::Transfers(host) => self
                .background_transfers(host, cx)
                .into_iter()
                .map(|entry| {
                    let (context, details) = match entry.file {
                        Some(file) => (RowContext::File(file.name), file.paths.into()),
                        None => (RowContext::Plain, Vec::new()),
                    };
                    MenuItem {
                        label: entry.label.into(),
                        details,
                        context,
                        shortcut: "",
                        action: MenuAction::ShowTransfers(entry.target),
                    }
                })
                .chain(super::transfers::storage_label(cx).map(|label| MenuItem {
                    label: label.into(),
                    details: Vec::new(),
                    context: RowContext::Plain,
                    shortcut: "",
                    action: MenuAction::ReviewRdpFiles,
                }))
                .collect(),
            Menu::Tabs(host) => self.tab_menu_entries(host, searching, cx),
            Menu::Profile(id) => {
                let mut items = menu.items().to_vec();
                let Some(delete) = items
                    .iter()
                    .position(|i| i.action == MenuAction::DeleteProfile)
                else {
                    return items;
                };
                match menu.profile(&self.config.profiles).map(|p| &p.connection) {
                    Some(Connection::Rdp(_)) => items.insert(
                        delete,
                        MenuItem::new(i18n_key::RDP_FILE_EXPORT, "", MenuAction::ExportRdp),
                    ),
                    Some(Connection::Ssh(_)) if self.config.uses_ssh_profile(id) => {
                        items[delete] = MenuItem::new(
                            i18n_key::WORKSPACE_TUNNEL_USERS,
                            "",
                            MenuAction::ReviewTunnelUsers,
                        );
                    }
                    _ => {}
                }
                items
            }
            _ => menu.items().to_vec(),
        }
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
        self.primary.ui.menu.focus.focus(window, cx);
        window.refresh();
    }

    pub(super) fn application_menu(&self) -> Option<Menu> {
        self.primary.ui.menu.open.and_then(Menu::category)
    }

    pub(super) fn menu_button_bounds(&self, menu: Menu, cx: &Context<Self>) -> gpui::Canvas<()> {
        ui::popup::measure_button(cx, move |this, bounds| {
            let state = if let Some(id) = menu.host_id() {
                let Some(host) = this.host_by_id_mut(id) else {
                    return false;
                };
                if host.ui.menu.open != Some(menu) {
                    return false;
                }
                &mut host.ui.menu
            } else {
                &mut this.primary.ui.menu
            };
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

    fn return_to_parent_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Menu::Child(child)) = self.menu_in(window) else {
            return;
        };
        let parent = child.parent();
        let index = self
            .menu_items(parent, cx)
            .iter()
            .position(|item| item.action == MenuAction::OpenChild(child))
            .unwrap_or_default();
        let state = &mut self.ui_for_mut(window).menu;
        state.open = Some(parent);
        state.select(index, MenuAction::OpenChild(child));
        state.scroll.scroll_to_item(index);
        state.focus_popup(window, cx);
        window.refresh();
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
        self.primary.ui.menu.focus.focus(window, cx);
        window.refresh();
    }
    pub(super) fn menu_in(&self, window: &Window) -> Option<Menu> {
        self.ui_for(window).menu.open
    }

    pub(super) fn dismiss_menu(&mut self, window: &mut Window, cx: &mut App) -> Option<Menu> {
        let menu = self.menu_in(window)?;
        self.ui_for_mut(window).menu.close();
        self.restore_popup_focus(window, cx);
        Some(menu)
    }

    pub(super) fn toggle_menu(&mut self, menu: Menu, window: &mut Window, cx: &mut Context<Self>) {
        if self.closing
            || self.lock_screen.locked
            || self.modal_in(window).is_some()
            || self.host_state(window).prompts.is_busy()
            || self.input_composing(window, cx)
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
            if menu.host_id().is_some()
                && let Some(index) = menu.button_index()
            {
                self.ui_for_mut(window).menu.button_bounds[index] = None;
            }
            if menu.category().is_some() && self.application_menu().is_none() {
                self.ui_for_mut(window).menu.button_bounds[..APPLICATION_MENUS.len()].fill(None);
            }
            self.ui_for_mut(window).menu.open = Some(menu);
            let items = self.menu_items(menu, cx);
            let current = match menu {
                Menu::Tabs(host) => Some(self.window_tabs(host).1),
                Menu::ConnectionType => items
                    .iter()
                    .position(|item| item.action == MenuAction::FilterType(self.connection_type)),
                _ => None,
            };
            let index = current.unwrap_or_else(|| {
                items
                    .iter()
                    .position(|item| self.action_enabled(item.action, window, cx))
                    .unwrap_or(0)
            });
            let state = &mut self.ui_for_mut(window).menu;
            if let Some(item) = items.get(index) {
                state.select(index, item.action);
            }
            state.scroll.scroll_to_item(current.unwrap_or(0));
            state.focus_popup(window, cx);
        }
        window.refresh();
    }
    fn align_live_menu(
        &mut self,
        menu: Menu,
        items: &[MenuItem],
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        // The parent is also rendered behind a submenu, but only the active
        // menu owns the selection.
        let Some((host, sessions)) = self.host_and_sessions(window.window_handle().window_id())
        else {
            return false;
        };
        let state = &mut host.ui.menu;
        if state.open != Some(menu) {
            return true;
        }
        let minimum = match menu {
            Menu::Session | Menu::File | Menu::Tab(_) if state.tracked.is_some() => 1,
            Menu::Tabs(_) | Menu::Transfers(_) => 1,
            Menu::Notices(_) | Menu::Child(ChildMenu::RecentlyClosed(_)) => 2,
            _ => return true,
        };
        let was_searching = state.match_indices().is_some();
        if items.len() >= minimum
            && let Some(index) = state.tracked_index(menu, items, &sessions, cx)
        {
            // Search owns the initial reveal and restores the old offset on
            // clear. Only follow a matching row reordered within the same list.
            if state.index != index
                && was_searching == state.match_indices().is_some()
                && state.matches_row(index)
            {
                state.scroll_for(menu).scroll_to_item(index);
            }
            state.select(index, items[index].action);
            return true;
        }
        // Keep keyboard focus here if the recent tab disappeared. The old
        // position anchors navigation, but its replacement isn't selected.
        if matches!(menu, Menu::File | Menu::Tab(_)) {
            return true;
        }
        self.dismiss_menu(window, cx);
        false
    }

    fn dismiss_list_item(
        &mut self,
        action: MenuAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let MenuAction::ShowNotice { id, .. } = action else {
            return;
        };
        let menu = Menu::Notices(window.window_handle().window_id());
        if self.menu_in(window) != Some(menu) || !self.action_enabled(action, window, cx) {
            return;
        }
        let items = self.menu_items(menu, cx);
        let Some(index) = items.iter().position(|item| item.action == action) else {
            return;
        };
        self.notices.dismiss(id);
        let state = &mut self.ui_for_mut(window).menu;
        if items.len() <= 2 {
            self.dismiss_menu(window, cx);
        } else if state.tracked == Some(action) {
            // Only a deliberate dismissal may transfer selection to a neighbour.
            if let Some(next) = items.get(index + 1) {
                state.select(index, next.action);
            } else if let Some(previous) = index.checked_sub(1) {
                state.select(previous, items[previous].action);
            }
        }
        cx.notify();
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
        let state = &self.ui_for(window).menu;
        if !state.focus.contains_focused(window, cx) {
            return false;
        }
        let key = event.keystroke.key.as_str();
        if state
            .search
            .as_ref()
            .is_some_and(|search| search.edits_text(event, cx))
        {
            // Keep the native text input and IME in charge of edits.
            return true;
        }
        let copy_notice = matches!(menu, Menu::Notices(_))
            && crate::app::clipboard::copy_shortcut(
                &event.keystroke,
                event.keystroke.modifiers == gpui::Modifiers::secondary_key(cx),
            );
        if !copy_notice && !ui::popup::accepts_modifiers(&event.keystroke) {
            return false;
        }
        if let Some(search) = &state.search
            && ui::speed_search::handle_rejected_key(&search.input, event, window, cx)
        {
            return true;
        }
        let items = self.menu_rows(menu, state.searching(window, cx), cx);
        if !self.align_live_menu(menu, &items, window, cx) {
            cx.stop_propagation();
            window.prevent_default();
            window.refresh();
            return true;
        }
        self.ui_for_mut(window).menu.index = self
            .ui_for(window)
            .menu
            .index
            .min(items.len().saturating_sub(1));
        let state = &self.ui_for(window).menu;
        let selected = items.get(state.index).filter(|item| {
            state.selected(state.index, item.action) && state.matches_row(state.index)
        });
        match key {
            "escape" if state.search.as_ref().is_some_and(|s| s.clear(cx)) => {}
            "escape" | "left" if matches!(menu, Menu::Child(_)) => {
                self.return_to_parent_menu(window, cx);
            }
            "escape" => {
                self.dismiss_menu(window, cx);
            }
            key @ ("up" | "down" | "tab" | "home" | "end" | "pageup" | "page-up" | "pagedown"
            | "page-down") => {
                let enabled = items.iter().enumerate().map(|(i, item)| {
                    state.matches_row(i) && self.action_enabled(item.action, window, cx)
                });
                let next = if matches!(key, "pageup" | "page-up" | "pagedown" | "page-down") {
                    // The menu can mix single-line tabs and taller rows with connection details.
                    let scroll = state.scroll_for(menu);
                    let page = scroll.bottom_item().saturating_sub(scroll.top_item());
                    let choices: Vec<_> = enabled
                        .enumerate()
                        .filter_map(|(index, enabled)| enabled.then_some(index))
                        .collect();
                    ui::speed_search::destination(key, &choices, Some(state.index), page)
                } else {
                    ui::popup::next_index(event, state.index, &enabled.collect::<Vec<_>>())
                };
                if let Some(index) = next {
                    let state = &mut self.ui_for_mut(window).menu;
                    state.select(index, items[index].action);
                    state.scroll_for(menu).scroll_to_item(index);
                }
            }
            "right"
                if let Some(item) = selected
                    && matches!(item.action, MenuAction::OpenChild(_)) =>
            {
                self.menu_action(item.action, window, cx);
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
            _ if copy_notice || matches!(key, "enter" | "return" | "space") => {
                if !event.is_held
                    && let Some(item) = selected
                    && state.scroll_for(menu).ensure_visible(state.index, window)
                {
                    if copy_notice {
                        crate::app::clipboard::write(
                            cx,
                            gpui::ClipboardItem::new_string(item.label.to_string()),
                        );
                    } else {
                        self.menu_action(item.action, window, cx);
                    }
                }
            }
            _ => {}
        }
        cx.stop_propagation();
        window.prevent_default();
        window.refresh();
        true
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
            window.refresh();
            return;
        }
        if let MenuAction::OpenChild(child) = action {
            let menu = Menu::Child(child);
            if self.menu_in(window) != Some(menu)
                && let Some(first) = self.menu_items(menu, cx).first()
            {
                let state = &mut self.ui_for_mut(window).menu;
                state.open = Some(menu);
                state.select(0, first.action);
                state.submenu_scroll.scroll_to_item(0);
                state.focus_popup(window, cx);
                window.refresh();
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
        if matches!(
            action,
            Copy | Paste
                | Search
                | Disconnect
                | TerminalConnection(_)
                | DisconnectDesktop(_)
                | ReconnectDesktop(_)
                | Session(PaneCommand::Close)
        ) {
            self.restore_focus(window, cx);
        }
        let focused = self.window_focus(window);
        match action {
            FilterType(kind) => {
                self.apply_connection_filter(kind, cx);
                self.session_filter
                    .read(cx)
                    .focus_handle()
                    .focus(window, cx);
            }
            ShowTransfers(id) => self.show_transfers(id, window, cx),
            ReviewRdpFiles => self.review_rdp_files(window, cx),
            ShowNotice { id, .. } => self.reveal_notice(id, window, cx),
            ActivateTab { tab, pane } => {
                if self
                    .host(window)
                    .tabs
                    .iter()
                    .any(|t| t.id == tab && t.layout.contains(pane))
                {
                    self.focus_pane(pane, window, cx);
                }
            }
            NewTabSession | SessionAlias | SetTabPinned(_) | CloseTab | CloseOtherTabs
            | CloseTabsToRight | CloseTabGroup => {
                return;
            }
            OpenChild(_) => return,
            Palette => {
                return self.toggle_palette(super::palette::PaletteScope::Commands, window, cx);
            }
            QuickOpen => {
                return self.toggle_palette(super::palette::PaletteScope::Connections, window, cx);
            }
            Forwards => self.open_all_ports(window, cx),
            EditProfile | OpenProfile | OpenProfileRight | OpenProfileBelow | ReviewTunnelUsers
            | DeleteProfile => {
                let Some(profile) = profile else { return };
                match action {
                    EditProfile => {
                        self.edit_profile(profile.into(), window, cx);
                    }
                    OpenProfile => self.open_or_focus_profile(profile, window, cx),
                    OpenProfileRight => {
                        self.connect_profile(profile, Some(Axis::Horizontal), window, cx)
                    }
                    OpenProfileBelow => {
                        self.connect_profile(profile, Some(Axis::Vertical), window, cx)
                    }
                    ReviewTunnelUsers => self.review_tunnel_users(profile.id, window, cx),
                    DeleteProfile => self.delete_profile(profile.id, window, cx),
                    _ => return,
                }
            }
            Session(command) => self.pane_event(&command.event(focused), window, cx),
            ReopenClosedTab(id) => self.reopen_closed_tab(id, window, cx),
            NewProfile(kind) => self.edit_profile(kind.into(), window, cx),
            ImportRdp => self.pick_rdp_file(None, window, cx),
            ExportRdp => {
                if let Some(profile) = profile {
                    self.pick_rdp_file(Some(profile), window, cx)
                }
            }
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
                    self.reveal_library_item(LibraryItem::Group(Some(id)));
                    self.save(cx);
                }
            }
            Settings => self.open_general_settings(window, cx),
            Updates => self.open_settings(SettingsSection::Updates, window, cx),
            Lock => self.in_workspace_window(
                self.primary.state.handle,
                window,
                cx,
                Self::lock_workspace,
            ),
            Quit => {
                self.request_exit(window, cx);
            }
            Files => self.open_session_tool(SessionTool::Files, window, cx),
            Search => {
                if let Some(pane) = self.panes.get(&focused) {
                    pane.open_search(window, cx);
                }
            }
            DisconnectDesktop(_) | ReconnectDesktop(_) => {
                if let Some(Pane::Rdp(view)) = self.panes.get(&focused) {
                    view.update(cx, |view, cx| {
                        if matches!(action, DisconnectDesktop(_)) {
                            view.request_disconnect(window, cx);
                        } else {
                            view.request_reconnect(cx);
                        }
                    });
                }
            }
            TerminalConnection(target) => {
                if let Some(Pane::Terminal(view)) = self.panes.get(&focused) {
                    view.update(cx, |view, cx| {
                        view.run_connection_action(target, window, cx)
                    });
                }
            }
            Copy | Paste | Disconnect => match self.panes.get(&focused) {
                Some(Pane::Pending(view)) => {
                    if matches!(action, Disconnect) && !view.read(cx).scheduled() {
                        self.pane_event(&PaneEvent::Reconnect(focused), window, cx);
                    }
                }
                Some(Pane::Terminal(pane)) => pane.update(cx, |p, cx| match action {
                    Copy => p.copy_selection(cx),
                    Paste => p.paste(window, cx),
                    _ => {}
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
                Some(Pane::Rdp(_)) | None => {}
            },
            Filter => {
                if !self.sidebar_visible {
                    self.toggle_sidebar(window, cx);
                }
                self.session_filter
                    .read(cx)
                    .focus_handle()
                    .focus(window, cx);
            }
            Sidebar => self.toggle_sidebar(window, cx),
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
            Trust => self.open_trust(window, cx),
            Help => {
                self.remember_popup_focus(window, cx);
                self.primary.ui.dialog.modal = Some(Modal::Help);
            }
        }
        if matches!(action, FilterType(_) | Filter | Sidebar) {
            window.refresh();
        } else {
            cx.notify();
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use rustterm::config::LocalConfig;

    #[gpui::test]
    fn session_menu_disconnect_does_not_follow_a_replaced_terminal_run(
        app: &mut gpui::TestAppContext,
    ) {
        use crate::app::terminal_view::ready_terminal_pair;

        let (_dir, owner, ref mut cx) =
            super::super::test_support::workspace(app, Default::default());
        let (first, _first_peer) = ready_terminal_pair();
        let (second, _second_peer) = ready_terminal_pair();
        owner.update_in(cx, |ws, window, cx| {
            let slot = ws.reserve_pane(None, None);
            ws.add_session(
                Profile::local("build", LocalConfig::default()),
                Ok(first),
                slot,
                window,
                cx,
            );
            let Pane::Terminal(terminal) = &ws.panes[&ws.primary.focused()] else {
                panic!("expected a terminal");
            };
            let connection_item = |ws: &Workspace, cx: &App| {
                ws.menu_items(Menu::Session, cx)
                    .into_iter()
                    .find(|item| matches!(item.action, MenuAction::TerminalConnection(_)))
                    .unwrap()
            };
            let original = connection_item(ws, cx);
            assert_eq!(original.label, i18n_key::COMMON_DISCONNECT);
            assert!(ws.action_enabled(original.action, window, cx));
            terminal.update(cx, |view, cx| view.reconnect(second, cx));
            let resume = connection_item(ws, cx);
            assert_eq!(resume.label, i18n_key::TERMINAL_RETURN_TO_LIVE_CONNECTION);
            assert!(!ws.action_enabled(original.action, window, cx));
            ws.menu_action(resume.action, window, cx);
            let current = connection_item(ws, cx);
            assert_eq!(current.label, original.label);
            assert!(ws.action_enabled(current.action, window, cx));
            assert!(!ws.action_enabled(original.action, window, cx));
            assert!(!ws.action_enabled(resume.action, window, cx));
        });
    }

    #[cfg(target_os = "linux")]
    fn desktop_profile(port: u16) -> Profile {
        Profile::rdp(
            "Desktop",
            rustterm::config::RdpConfig {
                host: "127.0.0.1".into(),
                port,
                username: "test".into(),
                ..Default::default()
            },
        )
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn session_menu_cannot_disconnect_a_redirected_desktop(app: &mut gpui::TestAppContext) {
        let (_dir, owner, ref mut cx) =
            super::super::test_support::workspace(app, Default::default());
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let profile = desktop_profile(listener.local_addr().unwrap().port());
        let desktop = owner.update_in(cx, |ws, window, cx| {
            window.activate_window();
            ws.open_test_desktop(&profile, None, window, cx)
        });
        cx.run_until_parked();
        owner.update_in(cx, |ws, window, cx| {
            let _frames = desktop.update(cx, |v, _| v.simulate_desktop());
            let disconnect = |ws: &Workspace, cx: &App| {
                ws.menu_items(Menu::Session, cx)
                    .into_iter()
                    .find(|item| matches!(item.action, MenuAction::DisconnectDesktop(_)))
                    .unwrap()
                    .action
            };
            let old = disconnect(ws, cx);
            assert!(ws.action_enabled(old, window, cx));
            desktop.update(cx, |v, cx| v.simulate_redirection(window, cx));
            ws.menu_action(old, window, cx);
            assert!(
                desktop.read(cx).is_running(),
                "old workspace action disconnected a new desktop"
            );
            ws.menu_action(disconnect(ws, cx), window, cx);
            assert!(!desktop.read(cx).is_running());
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn session_menu_binds_rdp_to_the_original_desktop_and_intent(app: &mut gpui::TestAppContext) {
        let (_dir, owner, ref mut cx) =
            super::super::test_support::workspace(app, Default::default());
        let profile = desktop_profile(3389);
        owner.update_in(cx, |ws, window, cx| {
            let first = ws.open_test_desktop(&profile, None, window, cx);
            let _frames = first.update(cx, |v, _| v.simulate_desktop());
            let first = DesktopTarget::new(&first, cx);
            let disconnect = MenuAction::DisconnectDesktop(first);
            let reconnect = MenuAction::ReconnectDesktop(first);
            let offers = |ws: &Workspace, action, cx: &App| {
                ws.menu_items(Menu::Session, cx)
                    .iter()
                    .any(|item| item.action == action)
            };
            assert!(offers(ws, disconnect, cx));
            assert!(!ws.action_enabled(reconnect, window, cx));
            ws.menu_action(disconnect, window, cx);
            assert!(offers(ws, reconnect, cx));
            assert!(!ws.action_enabled(disconnect, window, cx));
            let second = ws.open_test_desktop(&profile, Some(ws.primary.focused()), window, cx);
            let _other_frames = second.update(cx, |v, _| v.simulate_desktop());
            ws.menu_action(disconnect, window, cx);
            assert!(second.read(cx).is_running());
            let target = DesktopTarget::new(&second, cx);
            assert!(offers(ws, MenuAction::DisconnectDesktop(target), cx));
            second.update(cx, |v, cx| v.disconnect_if_running(cx));
            assert!(!ws.action_enabled(reconnect, window, cx));
            assert!(ws.action_enabled(MenuAction::ReconnectDesktop(target), window, cx));
        });
    }

    #[gpui::test]
    fn recently_closed_pages_over_tall_rows_without_reopening_them(app: &mut gpui::TestAppContext) {
        use gpui::{px, size};
        let (_dir, owner, ref mut cx) =
            super::super::test_support::workspace(app, Default::default());
        cx.simulate_resize(size(px(1280.), px(190.)));
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        owner.update_in(cx, |ws, window, cx| {
            let mut panes = Vec::new();
            for i in 0..7 {
                let profile = Profile::ssh(
                    "Build",
                    rustterm::config::SshConfig {
                        host: format!("build-{i}.example"),
                        ..Default::default()
                    },
                );
                ws.config.profiles.push(profile.clone());
                let slot = ws.reserve_pane(None, None);
                ws.add_session(profile, Err(anyhow::anyhow!("offline")), slot, window, cx);
                panes.push(slot.id);
            }
            ws.remove_hosted_panes(&panes, window, cx);
            ws.open_tab_menu(
                ws.primary.tabs[0].id,
                gpui::point(px(30.), px(50.)),
                window,
                cx,
            );
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("end right");
        cx.run_until_parked();
        assert!(owner.read_with(cx, |ws, _| matches!(
            ws.primary.ui.menu.open,
            Some(Menu::Child(ChildMenu::RecentlyClosed(_)))
        )));
        cx.simulate_keystrokes("pagedown");
        cx.run_until_parked();
        owner.read_with(cx, |ws, _| {
            let menu = &ws.primary.ui.menu;
            let scroll = &menu.submenu_scroll;
            let row = scroll.bounds_for_item(0).unwrap().size.height;
            let page = (f32::from(scroll.bounds().size.height) / f32::from(row)).floor() as usize;
            assert!((2..6).contains(&page));
            assert_eq!(menu.index, page);
            assert_eq!(ws.primary.tabs.len(), 1);
            assert!(ui::fully_visible(
                scroll.bounds_for_item(page).unwrap() + scroll.offset(),
                scroll.bounds()
            ));
        });
        let before_search = owner.read_with(cx, |ws, _| {
            let menu = &ws.primary.ui.menu;
            (menu.tracked, menu.submenu_scroll.offset())
        });
        cx.simulate_input("build-5.example");
        cx.run_until_parked();
        owner.read_with(cx, |ws, _| {
            assert_eq!(ws.primary.ui.menu.index, 1);
            assert_eq!(ws.primary.tabs.len(), 1);
        });
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        owner.read_with(cx, |ws, _| {
            let menu = &ws.primary.ui.menu;
            assert!(matches!(
                menu.open,
                Some(Menu::Child(ChildMenu::RecentlyClosed(_)))
            ));
            assert_eq!((menu.tracked, menu.submenu_scroll.offset()), before_search);
        });
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        owner.read_with(cx, |ws, _| {
            assert!(matches!(ws.primary.ui.menu.open, Some(Menu::Tab(_))))
        });
    }

    #[gpui::test]
    fn recently_closed_menu_distinguishes_duplicate_names_without_expanding_unique_rows(
        app: &mut gpui::TestAppContext,
    ) {
        use rustterm::config::{Group, SshConfig};
        let (_dir, owner, ref mut cx) =
            super::super::test_support::workspace(app, Default::default());
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        owner.update_in(cx, |ws, window, cx| {
            let mut panes = Vec::new();
            for (name, project) in [("Build", "East"), ("Build", "West"), ("Audit", "Archive")] {
                let mut profile = Profile::ssh(
                    name,
                    SshConfig {
                        host: format!("{}.example", project.to_lowercase()),
                        ..Default::default()
                    },
                );
                let group = Group::new(project);
                profile.group = Some(group.id);
                ws.config.groups.push(group);
                ws.config.profiles.push(profile.clone());
                let slot = ws.reserve_pane(None, None);
                ws.add_session(profile, Err(anyhow::anyhow!("offline")), slot, window, cx);
                panes.push(ws.primary.focused());
            }
            ws.session_names.set_alias(panes[2], "Logs");
            ws.remove_hosted_panes(&panes, window, cx);
            let items = ws.menu_items(Menu::Child(ChildMenu::RecentlyClosed(None)), cx);
            assert_eq!(items.len(), 3);
            assert_eq!(items[0].label, "Logs · SSH");
            assert!(items[0].details.is_empty());
            for (item, group) in items[1..].iter().zip(["West", "East"]) {
                assert_eq!(item.label, "Build");
                assert!(item.details.iter().any(|d| d.starts_with("SSH · ")));
                assert!(
                    item.details.iter().any(|d| d == group),
                    "{:?}",
                    item.details
                );
                assert!(
                    item.details
                        .iter()
                        .any(|d| d.contains(&format!("{}.example", group.to_lowercase())))
                );
            }
            ws.open_tab_menu(
                ws.primary.tabs[0].id,
                gpui::point(gpui::px(30.), gpui::px(50.)),
                window,
                cx,
            );
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("end right");
        cx.run_until_parked();
        cx.simulate_keystrokes("end");
        cx.run_until_parked();
        assert_eq!(owner.read_with(cx, |ws, _| ws.primary.ui.menu.index), 2);
        for query in [
            "archive.example",
            "audit",
            "archive.example logs",
            "audit ssh",
        ] {
            cx.simulate_keystrokes("ctrl-a");
            cx.simulate_input(query);
            cx.run_until_parked();
            owner.read_with(cx, |ws, _| {
                assert_eq!(
                    ws.primary.ui.menu.match_indices(),
                    Some([0].as_slice()),
                    "{query}"
                );
                assert_eq!(ws.primary.ui.menu.index, 0);
            });
        }
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn same_name_tabs_keep_short_labels_and_show_distinct_context_in_overflow(
        app: &mut gpui::TestAppContext,
    ) {
        use super::super::test_support::workspace;
        use gpui::px;
        use rustterm::config::{Group, Profile};
        let (dir, owner, ref mut cx) = workspace(app, Default::default());
        let (_server, config, sessions) = crate::app::test_ssh::with_session_outputs(
            dir.path(),
            [("/srv/one", "Ready"), ("/srv/two", "Ready")],
            |_| {},
        );
        cx.simulate_resize(gpui::size(px(500.), px(390.)));
        let tabs = owner.update_in(cx, |ws, window, cx| {
            window.activate_window();
            let root = Group::new("Company");
            let parent = Some(root.id);
            ws.config.groups.push(root);
            let mut ids = Vec::new();
            for (session, project) in sessions.into_iter().zip(["One", "Two"]) {
                let mut group = Group::new(project);
                group.parent = parent;
                let mut profile = Profile::ssh("Build", config.clone());
                profile.group = Some(group.id);
                ws.config.groups.push(group);
                ws.config.profiles.push(profile.clone());
                let slot = ws.reserve_pane(None, None);
                ws.add_session(profile, Ok(session), slot, window, cx);
                let tab = &ws.primary.tabs[ws.primary.active];
                assert_eq!(ws.workspace_tab_title(tab), "Build");
                ids.push(tab.id);
            }
            ids
        });
        cx.run_until_parked();
        let trigger = cx.debug_bounds("all-workspace-tabs").unwrap();
        cx.simulate_click(trigger.center(), Default::default());
        cx.run_until_parked();
        owner.read_with(cx, |ws, cx| {
            let menu = ws.primary.ui.menu.open.unwrap();
            assert!(matches!(menu, Menu::Tabs(_)));
            let entries = ws.menu_items(menu, cx);
            for (id, project) in tabs.iter().zip(["One", "Two"]) {
                let item = entries
                    .iter()
                    .find(|item| matches!(item.action, MenuAction::ActivateTab { tab, .. } if tab == *id))
                    .unwrap();
                assert_eq!(item.label, "Build");
                let tooltip = ws.tab_tooltip(*id, cx).unwrap();
                for expected in [
                    format!("Company / {project}"),
                    format!("SSH · test@{}:{}", config.host, config.port),
                    format!("/srv/{}", project.to_lowercase()),
                ] {
                    assert!(
                        item.details.contains(&expected),
                        "{expected} missing from {:?}",
                        item.details
                    );
                    assert!(
                        tooltip.contains(&expected),
                        "{expected} missing from {tooltip}"
                    );
                }
            }
        });
        owner.read_with(cx, |ws, _| {
            let scroll = &ws.primary.ui.menu.scroll;
            assert_eq!(
                scroll.bounds_for_item(0).unwrap().size.height,
                px(ui::metrics::ROW)
            );
            for i in 1..=2 {
                assert!(scroll.bounds_for_item(i).unwrap().size.height > px(ui::metrics::ROW));
            }
        });
    }

    #[test]
    fn about_menu_matches_the_dialog_title() {
        let item = Menu::Help
            .items()
            .iter()
            .find(|item| item.action == MenuAction::Help)
            .unwrap();
        assert_eq!(item.label, i18n_key::WORKSPACE_ABOUT_RUSTTERM);
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn shared_actions_explain_empty_copy_and_block_zoom_behind_tools(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, owner, ref mut cx) =
            super::super::test_support::workspace(app, Default::default());
        cx.simulate_resize(gpui::size(gpui::px(1500.), gpui::px(760.)));
        cx.run_until_parked();
        owner.update_in(cx, |ws, window, cx| {
            assert_eq!(
                ws.action_disabled_reason(MenuAction::Copy, window, cx),
                Some(i18n_key::TERMINAL_NO_SELECTION)
            );
            ws.split(Axis::Horizontal, window, cx);
            assert!(ws.primary.selected().unwrap().layout.is_split());
            ws.primary.dock.overlay = true;
            ws.pane_event(&PaneEvent::Zoom, window, cx);
            assert!(!ws.primary.selected().unwrap().zoomed);
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn shared_actions_respect_pane_space_and_count(app: &mut gpui::TestAppContext) {
        let (_dir, owner, ref mut cx) =
            super::super::test_support::workspace(app, Default::default());
        cx.simulate_resize(gpui::size(gpui::px(410.), gpui::px(560.)));
        cx.run_until_parked();
        owner.update_in(cx, |ws, window, cx| {
            assert!(!ws.action_enabled(
                MenuAction::Session(PaneCommand::Split(Axis::Horizontal)),
                window,
                cx
            ));
            assert!(!ws.action_enabled(MenuAction::Session(PaneCommand::NextPane), window, cx));
            assert!(!ws.action_enabled(MenuAction::Session(PaneCommand::Zoom), window, cx));
            ws.menu_action(
                MenuAction::Session(PaneCommand::Split(Axis::Horizontal)),
                window,
                cx,
            );
            assert!(ws.notices.latest().is_none());
        });
        cx.simulate_resize(gpui::size(gpui::px(1600.), gpui::px(880.)));
        cx.run_until_parked();
        owner.update_in(cx, |ws, window, cx| {
            assert!(ws.action_enabled(
                MenuAction::Session(PaneCommand::Split(Axis::Horizontal)),
                window,
                cx
            ));
            ws.menu_action(
                MenuAction::Session(PaneCommand::Split(Axis::Horizontal)),
                window,
                cx,
            );
            assert!(ws.action_enabled(MenuAction::Session(PaneCommand::NextPane), window, cx));
            assert!(ws.action_enabled(MenuAction::Session(PaneCommand::Zoom), window, cx));
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn split_availability_and_placement_agree_at_the_exact_divider_width(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, owner, ref mut cx) =
            super::super::test_support::workspace(app, Default::default());
        cx.simulate_resize(gpui::size(gpui::px(500.), gpui::px(610.)));
        cx.run_until_parked();
        let exact = owner.update_in(cx, |ws, window, cx| {
            let minimum = ws.panes[&ws.window_focus(window)].minimum_size(cx).0;
            let border = f32::from(window.viewport_size().width) - ws.primary.ui.area.0;
            border + minimum * 2. + crate::app::layout::WorkspaceLayout::DIVIDER_WIDTH
        });
        let split = MenuAction::Session(PaneCommand::Split(Axis::Horizontal));
        for (width, fits) in [(exact - 1., false), (exact, true)] {
            cx.simulate_resize(gpui::size(gpui::px(width), gpui::px(610.)));
            cx.run_until_parked();
            owner.update_in(cx, |ws, window, cx| {
                assert_eq!(ws.action_enabled(split, window, cx), fits, "{width}");
                ws.menu_action(split, window, cx);
                assert_eq!(ws.primary.selected().unwrap().layout.is_split(), fits);
                assert!(ws.notices.latest().is_none());
            });
        }
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn removed_target_blocks_duplication_but_not_an_explicit_new_neighbour(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, owner, ref mut cx) =
            super::super::test_support::workspace(app, Default::default());
        cx.simulate_resize(gpui::size(gpui::px(1280.), gpui::px(660.)));
        cx.run_until_parked();
        owner.update_in(cx, |ws, window, cx| {
            let id = ws.window_focus(window);
            let old = ws.pane_profiles.get(&id).unwrap().clone();
            ws.pane_profiles.bind(id, old.clone(), &[old]);
            ws.pane_profiles.refresh(&[]);
            let right = Axis::Horizontal;
            assert_eq!(
                ws.action_disabled_reason(
                    MenuAction::Session(PaneCommand::Split(right)),
                    window,
                    cx
                ),
                Some(i18n_key::WORKSPACE_TARGET_REMOVED)
            );
            let other = Profile::local(
                "Another",
                LocalConfig {
                    shell: "/bin/true".into(),
                    ..Default::default()
                },
            );
            assert_eq!(ws.profile_split_disabled(&other, right, window, cx), None);
            ws.connect_profile(other, Some(right), window, cx);
            assert!(ws.primary.selected().unwrap().layout.is_split());
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn disabled_zoom_explains_the_split_requirement_and_does_not_run(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, owner, ref mut cx) =
            super::super::test_support::workspace(app, Default::default());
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
            assert!(!ws.primary.selected().unwrap().zoomed);
            assert_eq!(ws.primary.ui.menu.open, Some(Menu::View));
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn terminal_actions_align_with_the_menu_button_instead_of_the_pane_edge(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, _workspace, ref mut cx) =
            super::super::test_support::workspace(app, Default::default());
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
    fn connection_filter_keeps_the_highlight_ready_for_enter_on_resize(
        app: &mut gpui::TestAppContext,
    ) {
        use gpui::{px, size};
        let mut config = rustterm::config::AppConfig::default();
        config.settings.sidebar_visible = true;
        let (_dir, owner, ref mut cx) = super::super::test_support::workspace(app, config);
        cx.update(|window, _| window.activate_window());
        cx.simulate_resize(size(px(1160.), px(760.)));
        cx.run_until_parked();
        let button = cx.debug_bounds("connection-type-filter").unwrap();
        cx.simulate_click(button.center(), Default::default());
        cx.simulate_keystrokes("end");
        cx.run_until_parked();
        cx.simulate_resize(size(px(1160.), px(245.)));
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        owner.read_with(cx, |ws, _| {
            assert_eq!(ws.connection_type, ConnectionKind::ALL.last().copied());
            assert!(ws.primary.ui.menu.open.is_none());
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn sidebar_menus_follow_the_trigger_even_when_the_pointer_is_elsewhere(
        app: &mut gpui::TestAppContext,
    ) {
        use gpui::px;
        let mut config = rustterm::config::AppConfig::default();
        config.settings.sidebar_visible = true;
        let (_dir, workspace, ref mut cx) = super::super::test_support::workspace(app, config);
        cx.update(|window, _| window.activate_window());
        cx.simulate_resize(gpui::size(px(1160.), px(760.)));
        cx.run_until_parked();
        cx.update(|window, _| assert!(window.is_window_active()));
        for (menu, id) in [
            (Menu::Create, "add-connection"),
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

    #[gpui::test]
    fn referenced_tunnel_menu_offers_review_instead_of_delete(app: &mut gpui::TestAppContext) {
        let config = super::super::test_support::routed_desktops();
        let id = config.profiles[2].id;
        let (_dir, owner, ref mut cx) = super::super::test_support::workspace(app, config);
        owner.update_in(cx, |ws, window, cx| {
            ws.open_profile_menu(id, Default::default(), window, cx);
            let items = ws.menu_items(Menu::Profile(id), cx);
            assert!(
                !items
                    .iter()
                    .any(|item| item.action == MenuAction::DeleteProfile)
            );
            ws.menu_action(items.last().unwrap().action, window, cx);
            assert!(ws.ui_for(window).palette.is_open());
            ws.config.profiles.pop();
            assert!(
                ws.menu_items(Menu::Profile(id), cx)
                    .iter()
                    .any(|item| item.action == MenuAction::DeleteProfile)
            );
        });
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
