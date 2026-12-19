use super::*;
use gpui::{ClipboardItem, Pixels, Point};

#[derive(Clone, Copy, PartialEq)]
pub(super) enum FileMenu {
    Panel,
    Listing {
        generation: usize,
        position: Point<Pixels>,
    },
}

impl FileMenu {
    pub(super) fn is_current(self, view: &FileTransferView) -> bool {
        match self {
            Self::Panel => true,
            Self::Listing { generation, .. } => {
                generation == view.generation && view.unavailable_reason(true).is_none()
            }
        }
    }
}

fn select_context_target(
    index: Option<usize>,
    selected: &mut BTreeSet<usize>,
    anchor: &mut Option<usize>,
) {
    if index.is_some_and(|i| selected.contains(&i)) {
        return;
    }
    selected.clear();
    selected.extend(index);
    *anchor = index;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FileAction {
    Travel(NavigationDirection),
    Upload,
    NewFolder,
    Preview,
    Download,
    CopyPath,
    Rename,
    Delete,
    Disconnect,
}

impl FileAction {
    const HISTORY: [NavigationDirection; 2] =
        [NavigationDirection::Back, NavigationDirection::Forward];
    const DIRECTORY_ACTIONS: [Self; 2] = [Self::Upload, Self::NewFolder];
    const LIST_SHORTCUTS: &[(Self, &str)] = &[(Self::Preview, "F4")];

    pub(super) fn for_list_key(key: &str) -> Option<Self> {
        Self::LIST_SHORTCUTS
            .iter()
            .find(|(_, shortcut)| key.eq_ignore_ascii_case(shortcut))
            .map(|(action, _)| *action)
    }

    fn shortcut(self) -> Option<&'static str> {
        Self::LIST_SHORTCUTS
            .iter()
            .find(|(action, _)| *action == self)
            .map(|(_, shortcut)| *shortcut)
    }

    fn for_selection<'a>(mut selected: impl Iterator<Item = &'a SftpEntry>) -> Vec<Self> {
        let Some(first) = selected.next() else {
            return Self::DIRECTORY_ACTIONS.to_vec();
        };
        let mut rest = selected.peekable();
        let single = rest.peek().is_none();
        let mut actions = Vec::with_capacity(5);
        if single && !first.is_dir && !first.is_symlink {
            actions.push(Self::Preview);
        }
        if !first.is_symlink && rest.all(|entry| !entry.is_symlink) {
            actions.push(Self::Download);
        }
        actions.push(Self::CopyPath);
        if single {
            actions.push(Self::Rename);
        }
        actions.push(Self::Delete);
        actions
    }

    fn item(self) -> (Icon, &'static str) {
        match self {
            Self::Travel(NavigationDirection::Back) => (Icon::ChevronLeft, i18n_key::SFTP_BACK),
            Self::Travel(NavigationDirection::Forward) => {
                (Icon::ChevronRight, i18n_key::SFTP_FORWARD)
            }
            Self::Upload => (Icon::Upload, i18n_key::TERMINAL_UPLOAD),
            Self::NewFolder => (Icon::Folder, i18n_key::TERMINAL_NEW_FOLDER),
            Self::Preview => (Icon::Eye, i18n_key::SFTP_PREVIEW),
            Self::Download => (Icon::Download, i18n_key::TERMINAL_DOWNLOAD),
            Self::CopyPath => (Icon::Copy, i18n_key::SFTP_COPY_REMOTE_PATH),
            Self::Rename => (Icon::Edit, i18n_key::TERMINAL_RENAME),
            Self::Delete => (Icon::Trash, i18n_key::COMMON_DELETE),
            Self::Disconnect => (
                Icon::Disconnect,
                i18n_key::WORKSPACE_DISCONNECT_FILE_SESSION,
            ),
        }
    }

    pub(super) fn activate(
        self,
        view: &mut FileTransferView,
        window: &mut Window,
        cx: &mut Context<FileTransferView>,
    ) {
        match self {
            Self::Travel(direction) => view.travel(direction, cx),
            Self::Upload => view.choose_upload(window, cx),
            Self::NewFolder => view.begin_name(false, window, cx),
            Self::Preview => view.preview_selected(cx),
            Self::Download => view.download_entries(view.selected_entries(), window, cx),
            Self::CopyPath => copy_remote_paths(&view.entries, &view.selected, cx),
            Self::Rename => view.begin_name(true, window, cx),
            Self::Delete => view.confirm_delete(window, cx),
            Self::Disconnect => view.request_close(window, cx),
        }
    }
}

fn copy_remote_paths(entries: &[SftpEntry], selected: &BTreeSet<usize>, cx: &mut App) {
    let mut paths = String::new();
    for &index in selected {
        let Some(entry) = entries.get(index) else {
            return;
        };
        if !paths.is_empty() {
            paths.push('\n');
        }
        paths.push_str(&entry.path);
    }
    if !paths.is_empty() {
        crate::app::clipboard::write(cx, ClipboardItem::new_string(paths));
    }
}

impl FileTransferView {
    pub(super) fn history_buttons(&self, cx: &Context<Self>) -> [gpui::Stateful<gpui::Div>; 2] {
        FileAction::HISTORY.map(|direction| {
            let (icon, label) = FileAction::Travel(direction).item();
            let enabled = self.unavailable_reason(true).is_none()
                && self.history.destination(direction).is_some();
            ui::icon_button_enabled(label, icon, label, enabled)
                .on_click(cx.listener(move |this, _, _, cx| this.travel(direction, cx)))
        })
    }

    pub(super) fn open_listing_menu(
        &mut self,
        index: Option<usize>,
        generation: usize,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let menu = FileMenu::Listing {
            generation,
            position,
        };
        if index.is_some_and(|i| i >= self.entries.len()) || !menu.is_current(self) {
            return;
        }
        self.clear_file_search(cx);
        select_context_target(index, &mut self.selected, &mut self.anchor);
        self.cursor = index;
        self.menu = Some(menu);
        self.actions_focus.focus(window);
        cx.notify();
    }

    fn action_row(
        &self,
        menu: FileMenu,
        action: FileAction,
        reason: Option<&'static str>,
        cx: &Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let (icon, label) = action.item();
        ui::popup::row(label, reason.is_none(), false)
            .tab_index(0)
            .tab_stop(reason.is_none())
            .focus(|s| s.bg(rgb(ui::colors().selected)))
            .child(ui::icon(icon).size(px(14.)))
            .child(div().flex_1().child(tr(label)))
            .when_some(action.shortcut(), |row, shortcut| {
                row.child(
                    div()
                        .text_size(px(11.))
                        .text_color(rgb(ui::colors().muted))
                        .child(shortcut),
                )
            })
            .when_some(reason, |row, reason| {
                row.tooltip(move |_, cx| cx.new(|_| ui::Tooltip(tr(reason).into())).into())
            })
            .when(reason.is_none(), |row| {
                row.when(matches!(action, FileAction::Delete), |row| {
                    row.text_color(rgb(ui::colors().danger))
                })
                .on_click(cx.listener(move |this, _, window, cx| {
                    if this.menu != Some(menu) {
                        return;
                    }
                    this.menu = None;
                    this.focus(window, cx);
                    if menu.is_current(this) {
                        action.activate(this, window, cx);
                    }
                    cx.notify();
                }))
            })
    }

    pub(super) fn render_file_actions(
        &self,
        menu: FileMenu,
        rendering: ui::RenderPolicy,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let surface = ui::popup::surface(rendering, "file-actions-menu")
            .track_focus(&self.actions_focus)
            .tab_group()
            .min_h_0()
            .overflow_y_scroll();
        let separator = || {
            div()
                .my_1()
                .border_t_1()
                .border_color(rgb(ui::colors().border))
        };
        if let FileMenu::Listing { position, .. } = menu {
            let actions = FileAction::for_selection(
                self.selected.iter().filter_map(|i| self.entries.get(*i)),
            );
            let height = ui::popup::PADDING * 2. + ui::metrics::ROW * actions.len() as f32;
            let bounds = ui::popup::fit(
                position,
                gpui::size(px(204.), px(height)),
                self.scroll.0.borrow().base_handle.bounds(),
            );
            let popup = surface
                .w(bounds.size.width)
                .max_h(bounds.size.height)
                .children(
                    actions
                        .into_iter()
                        .map(|action| self.action_row(menu, action, None, cx)),
                )
                .on_mouse_down_out(cx.listener(|this, _, window, cx| {
                    this.menu = None;
                    this.focus(window, cx);
                    cx.notify();
                }));
            return gpui::anchored()
                .position(bounds.origin)
                .child(popup)
                .into_any_element();
        }

        let unavailable = self.unavailable_reason(true);
        let Some(panel) = self.menu_panel else {
            return div().into_any_element();
        };
        let area = ui::popup::in_pane(
            self.menu_button,
            None,
            panel,
            gpui::size(px(276.), panel.size.height),
        );
        let popup = surface
            .absolute()
            .left(area.left())
            .top(area.top())
            .w(area.size.width)
            .max_h(area.size.height)
            .when(!self.wide, |popup| {
                popup.children(
                    FileAction::HISTORY
                        .into_iter()
                        .filter(|direction| self.history.destination(*direction).is_some())
                        .map(|direction| {
                            self.action_row(menu, FileAction::Travel(direction), unavailable, cx)
                        }),
                )
            })
            .children(
                FileAction::DIRECTORY_ACTIONS
                    .into_iter()
                    .map(|action| self.action_row(menu, action, unavailable, cx)),
            )
            .child(separator())
            .child(self.action_row(menu, FileAction::Disconnect, None, cx));
        div()
            .absolute()
            .inset_0()
            .occlude()
            .on_any_mouse_down(cx.listener(|this, _, window, cx| {
                this.menu = None;
                this.focus(window, cx);
                cx.stop_propagation();
                cx.notify();
            }))
            .child(popup)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn right_click_preserves_a_selected_group_or_targets_only_the_clicked_row() {
        let mut selected = BTreeSet::from([2, 4, 5]);
        let mut anchor = Some(2);
        select_context_target(Some(4), &mut selected, &mut anchor);
        assert_eq!(selected, BTreeSet::from([2, 4, 5]));
        assert_eq!(anchor, Some(2));
        select_context_target(Some(3), &mut selected, &mut anchor);
        assert_eq!(selected, BTreeSet::from([3]));
        assert_eq!(anchor, Some(3));
        select_context_target(None, &mut selected, &mut anchor);
        assert!(selected.is_empty());
        assert_eq!(anchor, None);
    }

    #[test]
    fn context_menu_offers_actions_for_the_chosen_entries() {
        use FileAction::{CopyPath, Delete, Download, Preview, Rename};
        let file = SftpEntry {
            name: "a.txt".into(),
            path: "/a.txt".into(),
            is_dir: false,
            is_symlink: false,
            size: 0,
            modified: None,
        };
        let dir = SftpEntry {
            is_dir: true,
            ..file.clone()
        };
        let link = SftpEntry {
            is_symlink: true,
            ..file.clone()
        };
        assert_eq!(
            FileAction::for_selection([&file].into_iter()),
            [Preview, Download, CopyPath, Rename, Delete]
        );
        assert_eq!(
            FileAction::for_selection([&dir].into_iter()),
            [Download, CopyPath, Rename, Delete]
        );
        assert_eq!(
            FileAction::for_selection([&link].into_iter()),
            [CopyPath, Rename, Delete]
        );
        assert_eq!(
            FileAction::for_selection([&file, &dir].into_iter()),
            [Download, CopyPath, Delete]
        );
        assert_eq!(
            FileAction::for_selection([&file, &link].into_iter()),
            [CopyPath, Delete]
        );
    }

    #[gpui::test]
    fn copying_remote_paths_preserves_names_and_rejects_stale_selections(
        app: &mut gpui::TestAppContext,
    ) {
        let entries = ["日志 note.txt", "folder 'one'", "a\nb"].map(|name| SftpEntry {
            name: name.into(),
            path: format!("/srv/{name}"),
            is_dir: false,
            is_symlink: false,
            size: 0,
            modified: None,
        });
        app.update(|cx| {
            let text = |cx: &App| cx.read_from_clipboard().and_then(|item| item.text());
            copy_remote_paths(&entries, &BTreeSet::from([1, 0]), cx);
            assert_eq!(
                text(cx).as_deref(),
                Some("/srv/日志 note.txt\n/srv/folder 'one'")
            );
            copy_remote_paths(&entries, &BTreeSet::from([2]), cx);
            assert_eq!(text(cx).as_deref(), Some("/srv/a\nb"));
            for indices in [BTreeSet::new(), BTreeSet::from([0, entries.len()])] {
                copy_remote_paths(&entries, &indices, cx);
                assert_eq!(text(cx).as_deref(), Some("/srv/a\nb"));
            }
        });
    }

    #[test]
    fn directory_context_offers_upload_and_new_folder() {
        assert_eq!(
            FileAction::for_selection([].into_iter()),
            [FileAction::Upload, FileAction::NewFolder]
        );
    }

    #[test]
    fn list_keys_do_not_rename_or_delete_remote_entries() {
        assert_eq!(FileAction::for_list_key("delete"), None);
        assert_eq!(FileAction::for_list_key("backspace"), None);
        assert_eq!(FileAction::for_list_key("f2"), None);
        assert_eq!(FileAction::for_list_key("f4"), Some(FileAction::Preview));
    }
}
