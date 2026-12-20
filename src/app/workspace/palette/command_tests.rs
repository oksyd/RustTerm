use super::super::test_support::workspace;
use super::*;

fn saved() -> QuickCommand {
    QuickCommand {
        id: Uuid::new_v4(),
        name: "List".into(),
        command: "ls".into(),
    }
}

fn start_editor(ws: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>, id: Uuid) {
    window.activate_window();
    ws.toggle_palette(PaletteScope::Commands, window, cx);
    ws.edit_quick_command(Some(id), String::new(), window, cx);
}

#[gpui::test]
fn quick_command_dismissal_only_warns_about_real_edits(app: &mut gpui::TestAppContext) {
    let (_dir, owner, cx) = workspace(app, AppConfig::default());
    let cmd = saved();
    owner.update_in(cx, |ws, window, cx| {
        ws.config.quick_commands = vec![cmd.clone()];
        start_editor(ws, window, cx, cmd.id);
        ws.primary
            .ui
            .palette
            .command
            .update(cx, |input, cx| input.set_value("ls -l", cx));
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(cx.cx.has_pending_prompt());
    cx.cx
        .simulate_prompt_answer(tr(i18n_key::WORKSPACE_KEEP_EDITING));
    cx.run_until_parked();
    owner.update_in(cx, |ws, window, cx| {
        assert_eq!(ws.primary.ui.palette.command.read(cx).value(), "ls -l");
        ws.toggle_palette(PaletteScope::Commands, window, cx);
    });
    cx.run_until_parked();
    cx.cx
        .simulate_prompt_answer(tr(i18n_key::WORKSPACE_DISCARD_CHANGES));
    cx.run_until_parked();
    owner.update_in(cx, |ws, window, cx| {
        assert!(!ws.primary.ui.palette.is_open());
        assert_eq!(
            ws.config.quick_commands.as_slice(),
            std::slice::from_ref(&cmd)
        );
        start_editor(ws, window, cx, cmd.id);
        ws.primary.ui.palette.name.update(cx, |input, cx| {
            input.set_value("another name", cx);
            input.set_value("List", cx);
        });
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(!cx.cx.has_pending_prompt());
    owner.read_with(cx, |ws, _| assert!(!ws.primary.ui.palette.is_open()));
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn quick_command_another_window_can_save_a_copy_without_overwriting(
    app: &mut gpui::TestAppContext,
) {
    let (_dir, owner, cx) = workspace(app, AppConfig::default());
    let cmd = saved();
    let handle = owner.update_in(cx, |ws, window, cx| {
        ws.config.quick_commands = vec![cmd.clone()];
        let first = ws.primary.focused();
        ws.open_profile(
            rustterm::config::Profile::local("second", Default::default()),
            None,
            window,
            cx,
        );
        ws.move_dragged_tab(ws.primary.tabs[0].id, None, None, window, cx);
        start_editor(ws, window, cx, cmd.id);
        ws.primary
            .ui
            .palette
            .command
            .update(cx, |input, cx| input.set_value("ls -a", cx));
        ws.pane_window(first).unwrap()
    });
    let mut other = gpui::VisualTestContext::from_window(handle, cx);
    owner.update_in(&mut other, |ws, window, cx| {
        start_editor(ws, window, cx, cmd.id);
        ws.ui_for(window)
            .palette
            .command
            .update(cx, |input, cx| input.set_value("ls -l", cx));
        ws.save_quick_command(window, cx);
    });
    cx.run_until_parked();
    owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
        assert_eq!(ws.config.quick_commands[0].command, "ls -l");
        ws.save_quick_command(window, cx);
        assert_eq!(ws.config.quick_commands[0].command, "ls -l");
        assert!(ws.primary.ui.palette.is_open());
        assert_eq!(ws.primary.ui.palette.command.read(cx).value(), "ls -a");
    });
    cx.run_until_parked();
    let copy = cx.debug_bounds("save-command-copy").unwrap();
    cx.simulate_click(copy.center(), Default::default());
    cx.run_until_parked();
    owner.read_with(cx, |ws, _| {
        assert!(!ws.primary.ui.palette.is_open());
        let commands = &ws.config.quick_commands;
        assert_eq!(commands.len(), 2);
        assert_eq!(commands[0].id, cmd.id);
        assert_eq!(commands[0].command, "ls -l");
        assert_ne!(commands[1].id, cmd.id);
        assert_eq!(commands[1].name, "List (2)");
        assert_eq!(commands[1].command, "ls -a");
    });
}

#[gpui::test]
fn quick_command_remote_removal_preserves_local_draft(app: &mut gpui::TestAppContext) {
    let (_dir, owner, cx) = workspace(app, AppConfig::default());
    let cmd = saved();
    owner.update_in(cx, |ws, window, cx| {
        ws.config.quick_commands = vec![cmd.clone()];
        start_editor(ws, window, cx, cmd.id);
        ws.primary
            .ui
            .palette
            .name
            .update(cx, |input, cx| input.set_value("Mine", cx));
        ws.config.quick_commands.clear();
        ws.save_quick_command(window, cx);
        assert!(ws.primary.ui.palette.is_open());
        assert_eq!(ws.primary.ui.palette.name.read(cx).value(), "Mine");
        assert!(ws.config.quick_commands.is_empty());
    });
}

#[gpui::test]
fn quick_command_delete_rechecks_the_original_after_confirmation(app: &mut gpui::TestAppContext) {
    let (_dir, owner, cx) = workspace(app, AppConfig::default());
    let cmd = saved();
    owner.update_in(cx, |ws, window, cx| {
        ws.config.quick_commands = vec![cmd.clone()];
        start_editor(ws, window, cx, cmd.id);
    });
    cx.run_until_parked();
    let delete = cx.debug_bounds("delete-saved-command").unwrap().center();
    cx.simulate_click(delete, Default::default());
    cx.run_until_parked();
    assert!(cx.cx.has_pending_prompt());
    cx.cx.simulate_prompt_answer(tr(i18n_key::COMMON_CANCEL));
    cx.run_until_parked();
    owner.read_with(cx, |ws, _| assert_eq!(ws.config.quick_commands.len(), 1));
    cx.simulate_click(delete, Default::default());
    cx.run_until_parked();
    owner.update(cx, |ws, _| {
        ws.config.quick_commands[0].command = "changed".into()
    });
    cx.cx.simulate_prompt_answer(tr(i18n_key::COMMON_DELETE));
    cx.run_until_parked();
    owner.read_with(cx, |ws, _| {
        assert_eq!(ws.config.quick_commands[0].command, "changed");
        assert!(ws.primary.ui.palette.is_open());
    });
    // Test the replacement action. GPUI keeps old debug rectangles around.
    let copy = cx.debug_bounds("save-command-copy").unwrap();
    cx.simulate_click(copy.center(), Default::default());
    cx.run_until_parked();
    owner.read_with(cx, |ws, _| {
        assert_eq!(ws.config.quick_commands.len(), 2);
        assert_eq!(ws.config.quick_commands[0].command, "changed");
        assert_eq!(ws.config.quick_commands[1].command, cmd.command);
    });
}

#[gpui::test]
fn quick_command_lock_does_not_discard_the_open_editor(app: &mut gpui::TestAppContext) {
    let (_dir, owner, cx) = workspace(app, AppConfig::default());
    owner.update_in(cx, |ws, window, cx| {
        ws.toggle_palette(PaletteScope::Commands, window, cx);
        ws.edit_quick_command(None, String::new(), window, cx);
        ws.primary
            .ui
            .palette
            .command
            .update(cx, |input, cx| input.set_value("draft", cx));
        ws.primary.ui.suspend();
        assert!(ws.primary.ui.palette.is_open());
        assert_eq!(ws.primary.ui.palette.command.read(cx).value(), "draft");
    });
}

#[gpui::test]
fn quick_command_delete_confirms_and_only_removes_the_selected_command(
    app: &mut gpui::TestAppContext,
) {
    let (_dir, owner, cx) = workspace(app, AppConfig::default());
    let cmd = saved();
    let other = saved();
    owner.update_in(cx, |ws, window, cx| {
        ws.config.quick_commands = vec![cmd.clone(), other.clone()];
        start_editor(ws, window, cx, cmd.id);
    });
    cx.run_until_parked();
    let delete = cx.debug_bounds("delete-saved-command").unwrap().center();
    cx.simulate_click(delete, Default::default());
    cx.run_until_parked();
    assert!(cx.cx.has_pending_prompt());
    cx.cx.simulate_prompt_answer(tr(i18n_key::COMMON_DELETE));
    cx.run_until_parked();
    owner.read_with(cx, |ws, _| {
        assert_eq!(ws.config.quick_commands, [other]);
        assert!(!ws.primary.ui.palette.is_open());
    });
}

#[gpui::test]
fn quick_command_draft_is_included_in_the_quit_warning(app: &mut gpui::TestAppContext) {
    let (_dir, owner, cx) = workspace(app, AppConfig::default());
    owner.update_in(cx, |ws, window, cx| {
        window.activate_window();
        ws.toggle_palette(PaletteScope::Commands, window, cx);
        ws.edit_quick_command(None, "ls".into(), window, cx);
    });
    cx.run_until_parked();
    cx.simulate_input("list");
    cx.run_until_parked();
    owner.update_in(cx, |ws, window, cx| {
        assert_eq!(ws.primary.ui.palette.name.read(cx).value(), "list");
        ws.request_exit(window, cx);
    });
    cx.run_until_parked();
    let (_, message) = cx.cx.pending_prompt().expect("unsaved command");
    assert!(
        message.contains(tr(i18n_key::WORKSPACE_SAVED_COMMAND)),
        "{message}"
    );
    cx.cx.simulate_prompt_answer(tr(i18n_key::COMMON_CANCEL));
    cx.run_until_parked();
    owner.read_with(cx, |ws, cx| {
        assert_eq!(ws.primary.ui.palette.name.read(cx).value(), "list");
        assert!(ws.primary.ui.palette.is_open());
    });
}
