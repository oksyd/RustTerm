use super::*;
use gpui::{ClipboardItem, KeyboardButton, Pixels, Point, ScrollHandle};

pub(super) struct OpenMenu {
    pub target: FileMenu,
    selected: Option<FileAction>,
    pressed: Option<KeyboardButton>,
    scroll: ScrollHandle,
}

impl OpenMenu {
    fn selected_index(&self, actions: &[FileAction]) -> Option<usize> {
        actions.iter().position(|&a| Some(a) == self.selected)
    }
}

fn activation_key(stroke: &gpui::Keystroke) -> Option<KeyboardButton> {
    match stroke.key.as_str() {
        "enter" | "return" => Some(KeyboardButton::Enter),
        "space" => Some(KeyboardButton::Space),
        _ => None,
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum FileMenu {
    Panel {
        generation: usize,
    },
    Listing {
        generation: usize,
        position: Point<Pixels>,
    },
}

impl FileMenu {
    pub(super) fn is_current(self, view: &FileTransferView) -> bool {
        match self {
            Self::Panel { generation } => generation == view.generation,
            Self::Listing { generation, .. } => {
                generation == view.generation && view.listing_unavailable().is_none()
            }
        }
    }

    fn actions(self, view: &FileTransferView) -> Vec<FileAction> {
        match self {
            Self::Listing { .. } => {
                FileAction::for_selection(view.selected.iter().filter_map(|i| view.entries.get(*i)))
            }
            Self::Panel { .. } => FileAction::HISTORY
                .into_iter()
                .filter(|direction| !view.wide && view.history.destination(*direction).is_some())
                .map(FileAction::Travel)
                .chain(FileAction::DIRECTORY_ACTIONS)
                .chain([FileAction::Disconnect])
                .collect(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FileAction {
    Travel(NavigationDirection),
    Upload,
    UploadIntoFolder,
    NewFolder,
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

    fn unavailable(self, view: &FileTransferView, cx: &App) -> Option<&'static str> {
        match self {
            Self::Disconnect => None,
            Self::Travel(_) => view.busy_or_unavailable(),
            Self::Upload | Self::NewFolder
                if view.editing_path(cx)
                    && view.path_input.read(cx).accepted_value()
                        != Some(view.directory.as_str()) =>
            {
                Some(i18n_key::PICKER_CONFIRM_PATH_FIRST)
            }
            _ => view.listing_unavailable(),
        }
    }

    fn for_selection<'a>(mut selected: impl Iterator<Item = &'a SftpEntry>) -> Vec<Self> {
        let Some(first) = selected.next() else {
            return Self::DIRECTORY_ACTIONS.to_vec();
        };
        let mut rest = selected.peekable();
        let single = rest.peek().is_none();
        let mut actions = Vec::with_capacity(5);
        if !first.is_symlink && rest.all(|entry| !entry.is_symlink) {
            actions.push(Self::Download);
            if single && first.is_dir {
                actions.push(Self::UploadIntoFolder);
            }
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
            Self::UploadIntoFolder => (Icon::Upload, i18n_key::SFTP_UPLOAD_INTO_FOLDER),
            Self::NewFolder => (Icon::Folder, i18n_key::TERMINAL_NEW_FOLDER),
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

    fn activate(
        self,
        view: &mut FileTransferView,
        window: &mut Window,
        cx: &mut Context<FileTransferView>,
    ) {
        match self {
            Self::Travel(direction) => view.travel(direction, window, cx),
            Self::Upload => view.choose_upload(view.directory.clone(), window, cx),
            Self::UploadIntoFolder => {
                if let Some(folder) = view.selected.first().and_then(|&i| view.entries.get(i)) {
                    view.choose_upload(folder.path.clone(), window, cx);
                }
            }
            Self::NewFolder => view.begin_name(false, window, cx),
            Self::Download => view.download_selection(window, cx),
            Self::CopyPath => view.copy_paths(cx),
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
    fn copy_paths(&mut self, cx: &mut Context<Self>) {
        if self.check_selection(SelectionAction::CopyPaths, cx) {
            copy_remote_paths(&self.entries, &self.selected, cx);
        }
    }

    pub(super) fn copy_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(menu) = &self.menu {
            if matches!(menu.target, FileMenu::Listing { .. }) && !self.selected.is_empty() {
                self.activate_action(menu.target, FileAction::CopyPath, window, cx);
            }
        } else if self.listing_unavailable().is_none() {
            self.copy_paths(cx);
        }
    }

    pub(super) fn history_buttons(&self, cx: &Context<Self>) -> [gpui::Stateful<gpui::Div>; 2] {
        FileAction::HISTORY.map(|direction| {
            let action = FileAction::Travel(direction);
            let (icon, label) = action.item();
            let enabled = self.history_destination(direction, cx).is_some();
            ui::icon_button_enabled(label, icon, label, enabled).on_click(
                cx.listener(move |this, _, window, cx| this.travel(direction, window, cx)),
            )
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
        // As with Enter, a search result is an explicit target. The previous
        // selection belongs to the list that Escape would have restored.
        if self.search.is_previewing() || index.is_none_or(|row| !self.selected.contains(&row)) {
            self.select_only(index);
        }
        self.finish_file_search(cx);
        self.open_menu(menu, window, cx);
    }

    pub(super) fn panel_menu_open(&self) -> bool {
        self.menu
            .as_ref()
            .is_some_and(|menu| matches!(menu.target, FileMenu::Panel { .. }))
    }

    pub(super) fn open_panel_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_pending_input(cx) {
            return;
        }
        self.open_menu(
            FileMenu::Panel {
                generation: self.generation,
            },
            window,
            cx,
        );
    }

    fn open_menu(&mut self, target: FileMenu, window: &mut Window, cx: &mut Context<Self>) {
        let selected = target
            .actions(self)
            .first()
            .copied()
            .filter(|action| action.unavailable(self, cx).is_none());
        self.menu = Some(OpenMenu {
            target,
            selected,
            pressed: None,
            scroll: ScrollHandle::new(),
        });
        self.actions_focus.focus(window, cx);
        cx.notify();
    }

    pub(super) fn dismiss_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.menu.take().is_none() {
            return;
        }
        // Alt+Tab blurs the menu without moving logical focus. Respect an
        // explicit move to another control when dismissing the same menu.
        if self.actions_focus.is_focused(window) {
            if self.editing_path(cx) {
                self.path_input.read(cx).focus_handle().focus(window, cx);
            } else {
                self.focus_handle(cx).focus(window, cx);
            }
        } else if !self.search.query.read(cx).focus_handle().is_focused(window) {
            self.cancel_file_search(cx);
        }
        cx.notify();
    }

    fn ensure_menu_selection_visible(&self, cx: &mut Context<Self>) -> bool {
        let Some(menu) = &self.menu else {
            return false;
        };
        menu.selected_index(&menu.target.actions(self))
            .is_some_and(|row| ui::popup::ensure_selection_visible(&menu.scroll, row, cx))
    }

    fn activate_action(
        &mut self,
        target: FileMenu,
        action: FileAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.menu.as_ref().is_none_or(|menu| menu.target != target) {
            return;
        }
        let available = target.is_current(self)
            && action.unavailable(self, cx).is_none()
            && target.actions(self).contains(&action);
        if available {
            self.cancel_path_edit(cx);
        }
        self.dismiss_menu(window, cx);
        if available {
            action.activate(self, window, cx);
        }
    }

    pub(super) fn menu_key_down(
        &mut self,
        target: FileMenu,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.prevent_default();
        cx.stop_propagation();
        if ui::popup::command_key(event) == Some("escape") {
            self.dismiss_menu(window, cx);
            return;
        }
        if let Some(button) = activation_key(&event.keystroke) {
            if !event.is_held {
                let ready =
                    !event.keystroke.modifiers.modified() && self.ensure_menu_selection_visible(cx);
                if let Some(menu) = &mut self.menu {
                    // Overlapping Enter and Space cancel the press on both releases.
                    menu.pressed = (ready && menu.pressed.is_none()).then_some(button);
                }
            }
            return;
        }
        let actions = target.actions(self);
        let enabled: Vec<_> = actions
            .iter()
            .map(|action| action.unavailable(self, cx).is_none())
            .collect();
        let Some(menu) = &mut self.menu else { return };
        menu.pressed = None;
        let current = menu.selected_index(&actions).unwrap_or(usize::MAX);
        if let Some(index) = ui::popup::next_index(event, current, &enabled) {
            menu.selected = actions.get(index).copied();
            menu.scroll.scroll_to_item(index);
            cx.notify();
        }
    }

    fn menu_key_up(
        &mut self,
        event: &gpui::KeyUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(button) = activation_key(&event.keystroke) else {
            return;
        };
        window.prevent_default();
        cx.stop_propagation();
        if let Some(menu) = &mut self.menu
            && menu.pressed.take() == Some(button)
            && let Some(action) = menu.selected
            && !event.keystroke.modifiers.modified()
            && window.is_window_active()
            && self.actions_focus.is_focused(window)
        {
            let target = menu.target;
            if self.ensure_menu_selection_visible(cx) {
                self.activate_action(target, action, window, cx);
            }
        }
    }

    fn action_row(
        &self,
        menu: &OpenMenu,
        action: FileAction,
        cx: &Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let (icon, label) = action.item();
        let target = menu.target;
        let reason = action.unavailable(self, cx);
        ui::popup::row(label, reason.is_none(), menu.selected == Some(action))
            .when(action == FileAction::Disconnect, |row| {
                row.mt_1()
                    .border_t_1()
                    .border_color(rgb(ui::colors().border))
            })
            .child(ui::icon(icon).size(px(14.)))
            .child(div().flex_1().min_w_0().truncate().child(tr(label)))
            .when(action == FileAction::CopyPath, |row| {
                row.child(
                    div()
                        .text_size(px(11.))
                        .text_color(rgb(ui::colors().muted))
                        .child("Ctrl+C"),
                )
            })
            .when_some(reason, |row, reason| {
                row.tooltip(move |_, cx| cx.new(|_| ui::Tooltip(tr(reason).into())).into())
            })
            .when(reason.is_none(), |row| {
                row.when(matches!(action, FileAction::Delete), |row| {
                    row.text_color(rgb(ui::colors().danger))
                })
                .on_mouse_move(ui::popup::select_on_hover(cx, move |this, _, cx| {
                    if let Some(menu) = &mut this.menu
                        && menu.target == target
                        && menu.selected != Some(action)
                    {
                        menu.pressed = None;
                        menu.selected = Some(action);
                        cx.notify();
                    }
                }))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.activate_action(target, action, window, cx)
                }))
            })
    }

    pub(super) fn render_file_actions(
        &self,
        menu: &OpenMenu,
        rendering: ui::RenderPolicy,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let actions = menu.target.actions(self);
        let index = menu.selected_index(&actions);
        let items = div()
            .when_some(index, |list, index| {
                ui::keep_selection_visible(list, &menu.scroll, index, cx)
            })
            .id("file-action-rows")
            .flex()
            .flex_col()
            .track_scroll(&menu.scroll)
            .min_h_0()
            .overflow_y_scroll()
            .children(
                actions
                    .iter()
                    .map(|&action| self.action_row(menu, action, cx)),
            );
        let surface = ui::popup::surface(rendering, "file-actions-menu")
            .track_focus(&self.actions_focus)
            .map(ui::popup::cancel_on_interrupt(cx, |this, _| {
                if let Some(menu) = &mut this.menu {
                    menu.pressed = None;
                }
            }))
            .on_key_up(cx.listener(Self::menu_key_up))
            .min_h_0()
            .child(items);
        if let FileMenu::Listing { position, .. } = menu.target {
            let height = ui::popup::PADDING * 2. + ui::metrics::ROW * actions.len() as f32;
            let bounds = ui::popup::fit(
                position,
                gpui::size(px(204.), px(height)),
                self.scroll.0.borrow().base_handle.bounds(),
            );
            let popup = surface
                .w(bounds.size.width)
                .max_h(bounds.size.height)
                .on_mouse_down_out(cx.listener(|this, event, window, cx| {
                    this.dismiss_menu(window, cx);
                    ui::popup::consume_dismiss_click(event, window, cx);
                }));
            return gpui::anchored()
                .position(bounds.origin)
                .child(popup)
                .into_any_element();
        }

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
            .max_h(area.size.height);
        div()
            .absolute()
            .inset_0()
            .occlude()
            .on_any_mouse_down(cx.listener(|this, _, window, cx| {
                this.dismiss_menu(window, cx);
                cx.stop_propagation();
            }))
            .child(popup)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn file_menu_click_cancels_a_held_rename(app: &mut gpui::TestAppContext) {
        use crate::app::workspace::test_support;
        let (dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
        let (_server, files) = test_support::open_files(&ws, dir.path(), cx);
        super::super::interaction_tests::select_report(&files, cx);
        cx.simulate_keystrokes("shift-f10");
        cx.run_until_parked();
        let copy = files.read_with(cx, |view, _| {
            let menu = view.menu.as_ref().unwrap();
            let index = menu
                .target
                .actions(view)
                .iter()
                .position(|a| *a == FileAction::CopyPath)
                .unwrap();
            (menu.scroll.bounds_for_item(index).unwrap() + menu.scroll.offset()).center()
        });
        cx.simulate_event(gpui::MouseMoveEvent {
            position: copy,
            ..Default::default()
        });
        cx.simulate_keystrokes("end up enter");
        cx.simulate_mouse_down(copy, MouseButton::Left, Default::default());
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("enter").unwrap(),
        });
        cx.simulate_mouse_up(copy, MouseButton::Left, Default::default());
        cx.run_until_parked();
        files.read_with(cx, |view, _| {
            assert!(
                view.editor.is_none(),
                "Enter started Rename during Copy Path"
            )
        });
        assert_eq!(
            cx.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()))
                .as_deref(),
            Some("/data/report.txt")
        );
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn sftp_menu_reveals_an_offscreen_action_before_accepting_enter(
        app: &mut gpui::TestAppContext,
    ) {
        use crate::app::workspace::test_support;
        let (dir, ws, ref mut cx) = test_support::workspace(app, Default::default());
        let (_server, files) = test_support::open_files(&ws, dir.path(), cx);
        super::super::interaction_tests::select_report(&files, cx);
        let height = files.read_with(cx, |view, _| {
            view.scroll.0.borrow().base_handle.bounds().size.height
        });
        let resize = |cx: &mut gpui::VisualTestContext, rows: f32| {
            cx.simulate_resize(gpui::size(
                px(1480.),
                px(780.) - height + px(ui::metrics::ROW * rows),
            ));
            cx.run_until_parked();
        };
        resize(cx, 2.5);
        cx.simulate_keystrokes("shift-f10 end up");
        cx.run_until_parked();
        let (scroll, rename) = files.read_with(cx, |view, _| {
            let menu = view.menu.as_ref().unwrap();
            assert_eq!(menu.selected, Some(FileAction::Rename));
            (
                menu.scroll.clone(),
                menu.selected_index(&menu.target.actions(view)).unwrap(),
            )
        });
        let rename_visible = || {
            ui::fully_visible(
                scroll.bounds_for_item(rename).unwrap() + scroll.offset(),
                scroll.bounds(),
            )
        };
        let release = |cx: &mut gpui::VisualTestContext| {
            cx.simulate_event(gpui::KeyUpEvent {
                keystroke: gpui::Keystroke::parse("enter").unwrap(),
            });
            cx.run_until_parked();
        };
        for (distance, still_visible) in [(5., true), (400., false)] {
            assert!(rename_visible());
            let before = scroll.offset();
            cx.simulate_keystrokes("enter");
            cx.simulate_event(gpui::ScrollEvent {
                position: scroll.bounds().center(),
                delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(distance))),
                ..Default::default()
            });
            cx.run_until_parked();
            let reading = scroll.offset();
            assert!(reading.y > before.y);
            assert_eq!(rename_visible(), still_visible);
            release(cx);
            assert_eq!(scroll.offset(), reading, "release undid manual scrolling");
            files.read_with(cx, |view, _| {
                assert!(view.editor.is_none(), "wheel gesture activated Rename");
                assert!(view.menu.is_some());
            });
        }
        let previous = scroll.bounds().size.height;
        // The popup uses the listing bounds from the preceding frame.
        resize(cx, 2.25);
        resize(cx, 2.);
        assert!(scroll.bounds().size.height < previous);
        assert_eq!(scroll.offset().y, px(0.), "resize undid manual scrolling");
        cx.simulate_keystrokes("enter");
        release(cx);
        assert!(rename_visible());
        files.read_with(cx, |view, _| {
            assert!(view.editor.is_none(), "activated an offscreen Rename");
            assert!(view.menu.is_some());
        });
        cx.simulate_keystrokes("enter");
        release(cx);
        files.read_with(cx, |view, _| {
            assert!(view.editor.is_some() && view.menu.is_none())
        });
    }

    #[test]
    fn context_menu_offers_actions_for_the_chosen_entries() {
        use FileAction::{CopyPath, Delete, Download, Rename, UploadIntoFolder};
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
        let dir_link = SftpEntry {
            is_symlink: true,
            ..dir.clone()
        };
        assert_eq!(
            FileAction::for_selection([&dir].into_iter()),
            [Download, UploadIntoFolder, CopyPath, Rename, Delete]
        );
        assert_eq!(
            FileAction::for_selection([&file].into_iter()),
            [Download, CopyPath, Rename, Delete]
        );
        for entry in [&link, &dir_link] {
            assert_eq!(
                FileAction::for_selection([entry].into_iter()),
                [CopyPath, Rename, Delete]
            );
        }
        for entries in [[&dir, &file], [&file, &dir]] {
            assert_eq!(
                FileAction::for_selection(entries.into_iter()),
                [Download, CopyPath, Delete]
            );
        }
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
}
