use super::{Menu, MenuAction, MenuItem};
use crate::app::pane::Pane;
use crate::app::workspace::targets::PaneProfiles;
use crate::app::workspace::{Tab, Workspace, tab_groups::group_tabs};
use gpui::{App, Context, Pixels, Point, Window};
use rustterm::config::{Connection, Profile, Uuid};
use rustterm::i18n::messages as i18n_key;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Target {
    Tab(usize),
    Group(Uuid),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::app::workspace) struct TabMenu {
    target: Target,
    // Keep the list stable while open; availability is checked again on activation.
    new_session: bool,
    alias_pane: Option<usize>,
    pinned: bool,
}

const fn tab_items(pinned: bool, alias: bool) -> [MenuItem; 6] {
    use MenuAction::*;
    const NEW: MenuItem = MenuItem::new(i18n_key::WORKSPACE_NEW_TAB_SESSION, "", NewTabSession);
    const ALIAS: MenuItem = MenuItem::new(i18n_key::WORKSPACE_SESSION_ALIAS, "", SessionAlias);
    // Keep the optional actions first so each menu can borrow a static slice.
    [
        if alias { NEW } else { ALIAS },
        if alias { ALIAS } else { NEW },
        MenuItem::new(
            if pinned {
                i18n_key::WORKSPACE_UNPIN_TAB
            } else {
                i18n_key::WORKSPACE_PIN_TAB
            },
            "",
            SetTabPinned(!pinned),
        ),
        MenuItem::new(i18n_key::WORKSPACE_CLOSE_TAB, "", CloseTab),
        MenuItem::new(i18n_key::WORKSPACE_CLOSE_OTHER_TABS, "", CloseOtherTabs),
        MenuItem::new(
            i18n_key::WORKSPACE_CLOSE_TABS_TO_RIGHT,
            "",
            CloseTabsToRight,
        ),
    ]
}

impl TabMenu {
    pub(super) fn items(self) -> &'static [MenuItem] {
        use MenuAction::*;
        const TAB: &[MenuItem] = &tab_items(false, false);
        const PINNED: &[MenuItem] = &tab_items(true, false);
        const SSH: &[MenuItem] = &tab_items(false, true);
        const PINNED_SSH: &[MenuItem] = &tab_items(true, true);
        const GROUP: &[MenuItem] = &[
            MenuItem::new(i18n_key::WORKSPACE_NEW_TAB_SESSION, "", NewTabSession),
            MenuItem::new(i18n_key::WORKSPACE_CLOSE_TAB_GROUP, "", CloseTabGroup),
        ];
        let items = match self.target {
            Target::Tab(_) if self.alias_pane.is_some() => {
                if self.pinned {
                    PINNED_SSH
                } else {
                    SSH
                }
            }
            Target::Tab(_) if self.pinned => PINNED,
            Target::Tab(_) => TAB,
            Target::Group(_) => GROUP,
        };
        let skip_alias = matches!(self.target, Target::Tab(_)) && self.alias_pane.is_none();
        &items[usize::from(!self.new_session) + usize::from(skip_alias)..]
    }
}

impl MenuAction {
    pub(super) fn is_tab_action(self) -> bool {
        matches!(
            self,
            Self::NewTabSession
                | Self::SessionAlias
                | Self::SetTabPinned(_)
                | Self::CloseTab
                | Self::CloseOtherTabs
                | Self::CloseTabsToRight
                | Self::CloseTabGroup
        )
    }
}

impl Workspace {
    pub(in crate::app::workspace) fn open_tab_menu(
        &mut self,
        id: usize,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_tab_context(Target::Tab(id), position, window, cx);
    }

    pub(in crate::app::workspace) fn open_tab_group_menu(
        &mut self,
        id: Uuid,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_tab_context(Target::Group(id), position, window, cx);
    }

    fn open_tab_context(
        &mut self,
        target: Target,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tabs = self.window_tabs(window.window_handle().window_id()).0;
        if self.closing
            || self.lock_screen.locked
            || self.modal_in(window).is_some()
            || self.ui_for(window).palette.is_open()
            || self.host_state(window).prompts.is_busy()
            || target_tabs(target, tabs, &self.pane_profiles).is_empty()
        {
            return;
        }
        let context = TabMenu {
            target,
            new_session: self.tab_session_profile(target, tabs, cx).is_some(),
            alias_pane: self.alias_target(target, tabs),
            pinned: matches!(target, Target::Tab(id) if tabs.iter().any(|tab| tab.id == id && tab.pinned)),
        };
        self.dismiss_menu(window, cx);
        self.remember_popup_focus(window, cx);
        self.release_rdp_control(cx);
        // Opening a background tab's menu does not switch tabs or acknowledge output.
        let menu = &mut self.ui_for_mut(window).menu;
        menu.open = Some(Menu::Tab(context));
        menu.anchor = position;
        menu.index = 0;
        menu.scroll.scroll_to_item(0);
        menu.focus.focus(window);
        cx.notify();
    }

    fn alias_target(&self, target: Target, tabs: &[Tab]) -> Option<usize> {
        let Target::Tab(id) = target else {
            return None;
        };
        let pane = tabs.iter().find(|tab| tab.id == id)?.focused;
        (matches!(self.panes.get(&pane), Some(Pane::Terminal(_)))
            && self.session_names.contains(pane))
        .then_some(pane)
    }

    fn tab_session_profile(&self, target: Target, tabs: &[Tab], cx: &App) -> Option<Profile> {
        let tabs = target_tabs(target, tabs, &self.pane_profiles);
        let candidates = tabs
            .iter()
            .flat_map(|tab| tab.layout.leaves())
            .collect::<Vec<_>>();
        // A split tab has no unambiguous connection to duplicate. A group is homogeneous.
        if matches!(target, Target::Tab(_)) && candidates.len() != 1 {
            return None;
        }
        candidates.into_iter().find_map(|id| {
            let Some(Pane::Terminal(view)) = self.panes.get(&id) else {
                return None;
            };
            if self.pane_profiles.previous_target(id) || view.read(cx).is_container() {
                return None;
            }
            let profile = self.profile_for_pane(id, cx)?;
            matches!(
                profile.connection,
                Connection::Local(_) | Connection::Ssh(_)
            )
            .then_some(profile)
        })
    }

    pub(super) fn tab_action_enabled(&self, action: MenuAction, window: &Window, cx: &App) -> bool {
        let Some(Menu::Tab(menu)) = self.menu_in(window).map(Menu::root) else {
            return false;
        };
        if !menu.items().iter().any(|item| item.action == action) {
            return false;
        }
        let tabs = self.window_tabs(window.window_handle().window_id()).0;
        if action == MenuAction::NewTabSession {
            self.tab_session_profile(menu.target, tabs, cx).is_some()
        } else if action == MenuAction::SessionAlias {
            menu.alias_pane.is_some() && menu.alias_pane == self.alias_target(menu.target, tabs)
        } else if let MenuAction::SetTabPinned(pinned) = action {
            target_tabs(menu.target, tabs, &self.pane_profiles)
                .iter()
                .any(|tab| tab.pinned != pinned)
        } else {
            !close_targets(menu.target, action, tabs, &self.pane_profiles).is_empty()
        }
    }

    pub(super) fn tab_menu_action(
        &mut self,
        action: MenuAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(Menu::Tab(menu)) = self.dismiss_menu(window, cx).map(Menu::root) else {
            return;
        };
        let tabs = self.window_tabs(window.window_handle().window_id()).0;
        if action == MenuAction::NewTabSession {
            if let Some(profile) = self.tab_session_profile(menu.target, tabs, cx) {
                self.connect_profile(profile, None, window, cx);
            }
        } else if action == MenuAction::SessionAlias {
            if let Some(pane) = menu.alias_pane
                && self.alias_target(menu.target, tabs) == Some(pane)
            {
                self.edit_session_alias(pane, window, cx);
            }
        } else if let (Target::Tab(id), MenuAction::SetTabPinned(pinned)) = (menu.target, action) {
            self.set_tab_pinned(id, pinned, cx);
        } else {
            // Resolve by stable ID, then freeze pane IDs before the asynchronous
            // confirmation. New tabs opened while confirming must not be closed.
            let ids = close_targets(menu.target, action, tabs, &self.pane_profiles);
            if !ids.is_empty() {
                self.confirm_hosted_close(ids, window, cx);
            }
        }
        cx.notify();
    }
}

fn target_tabs<'a>(target: Target, tabs: &'a [Tab], profiles: &PaneProfiles) -> Vec<&'a Tab> {
    match target {
        Target::Tab(id) => tabs.iter().filter(|tab| tab.id == id).collect(),
        Target::Group(id) => {
            let Some(group) = group_tabs(tabs, profiles)
                .into_iter()
                .find(|group| group.profile == Some(id))
            else {
                return Vec::new();
            };
            tabs.iter()
                .filter(|tab| group.tabs.contains(&tab.id))
                .collect()
        }
    }
}

fn close_targets(
    target: Target,
    action: MenuAction,
    tabs: &[Tab],
    profiles: &PaneProfiles,
) -> Vec<usize> {
    use MenuAction::*;
    if let Target::Group(_) = target {
        return if action == CloseTabGroup {
            target_tabs(target, tabs, profiles)
                .iter()
                .flat_map(|tab| tab.layout.leaves())
                .collect()
        } else {
            Vec::new()
        };
    }
    let Target::Tab(id) = target else {
        return Vec::new();
    };
    let Some(index) = tabs.iter().position(|tab| tab.id == id) else {
        // A stale target must not turn "close others" into "close everything".
        return Vec::new();
    };
    tabs.iter()
        .enumerate()
        .filter(|(candidate, tab)| match action {
            CloseTab => *candidate == index,
            CloseOtherTabs => *candidate != index && !tab.pinned,
            CloseTabsToRight => *candidate > index && !tab.pinned,
            _ => false,
        })
        .flat_map(|(_, tab)| tab.layout.leaves())
        .collect()
}

#[cfg(test)]
mod tests;
