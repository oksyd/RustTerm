use rustterm::i18n::messages as i18n_key;
mod auth_prompt;
mod clipboard;
mod command_view;
mod connection_kind;
mod connection_progress;
mod data_workspace;
mod database_view;
mod diagnostics;
mod download_location;
mod elasticsearch_view;
mod file_transfer;
mod forms;
mod input_capture;
#[cfg(windows)]
mod instance_activation;
mod interaction;
mod json_view;
mod layout;
mod local_picker;
mod pane;
mod port_editor;
mod pve_console;
mod pve_view;
mod rdp_view;
mod redis_view;
mod resize;
mod resource_monitor;
mod resource_view;
mod route_labels;
mod startup_error;
mod terminal_view;
#[cfg(all(test, target_os = "linux"))]
mod test_ssh;
mod text_input;
mod transfer;
mod tunnel_panel;
mod ui;
mod updates;
#[cfg(target_os = "linux")]
mod wayland_bitmap;
mod window_controls;
mod window_frame;
mod window_placement;
mod window_visibility;
mod workspace;
#[cfg(target_os = "linux")]
use rustterm::x11_connection;

use anyhow::{Context as _, Result, bail};
use gpui::{App, AppContext, Bounds, TitlebarOptions, WindowBounds, WindowOptions, px, size};
use rustterm::config::{AppPaths, ConfigLock, Connection, LocalConfig, Profile};
use rustterm::i18n::{set_language, tr};
use rustterm::trf;
use rustterm::update::Installation;
use std::{cell::RefCell, path::PathBuf, rc::Rc};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UpdateAction {
    ApplyPortable,
    Restart,
}

impl UpdateAction {
    fn on_close(portable: bool, restart_requested: bool) -> Option<Self> {
        if restart_requested {
            Some(Self::Restart)
        } else {
            portable.then_some(Self::ApplyPortable)
        }
    }
}

type ExitUpdate = Rc<RefCell<Option<(UpdateAction, Installation)>>>;

pub struct Startup {
    workspace: (
        rustterm::config::WorkspaceState,
        rustterm::config::WorkspaceStatus,
    ),
    profile: Profile,
    panes: usize,
    restore: bool,
    rdp_file: Option<PathBuf>,
    exit_update: ExitUpdate,
}

fn is_rdp_file(path: &std::path::Path) -> bool {
    path.extension()
        .is_some_and(|s| s.eq_ignore_ascii_case("rdp"))
}

struct Options {
    rdp_file: Option<PathBuf>,
    activate_existing: bool,
    panes: usize,
    font: Option<String>,
    font_size: Option<f32>,
    shell: Option<String>,
    args: Vec<String>,
    config_dir: Option<PathBuf>,
}
impl Options {
    fn should_restore_workspace(&self) -> bool {
        self.rdp_file.is_none() && self.shell.is_none() && self.args.is_empty() && self.panes == 1
    }

    fn parse(args: impl IntoIterator<Item = String>) -> Result<Option<Self>> {
        let mut options = Self {
            rdp_file: None,
            activate_existing: true,
            panes: 1,
            font: None,
            font_size: None,
            shell: None,
            args: Vec::new(),
            config_dir: None,
        };
        let mut args = args.into_iter();
        while let Some(arg) = args.next() {
            // A shortcut can specify its profile. Other startup arguments must
            // still be honored or reported, even when their value is the default.
            options.activate_existing &= arg == "--config-dir";
            match arg.as_str() {
                "--help" | "-h" => return Ok(None),
                "--panes" => {
                    options.panes = args
                        .next()
                        .context(tr(i18n_key::COMMON_PANES_REQUIRES_1_OR_4))?
                        .parse()?;
                    if !matches!(options.panes, 1 | 4) {
                        bail!(tr(i18n_key::COMMON_PANES_ACCEPTS_ONLY_1_OR_4));
                    }
                }
                "--font" => {
                    options.font = Some(
                        args.next()
                            .context(tr(i18n_key::COMMON_FONT_REQUIRES_A_VALUE))?,
                    )
                }
                "--font-size" => {
                    let value: f32 = args
                        .next()
                        .context(tr(i18n_key::COMMON_FONT_SIZE_REQUIRES_A_VALUE))?
                        .parse()?;
                    if !(8.0..=40.0).contains(&value) {
                        bail!(tr(i18n_key::COMMON_FONT_SIZE_MUST_BE_BETWEEN_8_AND_40));
                    }
                    options.font_size = Some(value);
                }
                "--shell" => {
                    options.shell = Some(
                        args.next()
                            .context(tr(i18n_key::COMMON_SHELL_REQUIRES_A_VALUE))?,
                    )
                }
                "--config-dir" => {
                    options.config_dir = Some(PathBuf::from(
                        args.next()
                            .context(tr(i18n_key::COMMON_CONFIG_DIR_REQUIRES_A_VALUE))?,
                    ))
                }
                "--" => {
                    options.args = args.collect();
                    break;
                }
                _ if !arg.starts_with('-')
                    && options.rdp_file.is_none()
                    && is_rdp_file(std::path::Path::new(&arg)) =>
                {
                    options.rdp_file = Some(PathBuf::from(arg));
                }
                _ => bail!(trf!(
                    i18n_key::COMMON_UNKNOWN_ARGUMENT_ARG_USE_HELP_FOR_USAGE,
                    arg = arg
                )),
            }
        }
        if options.rdp_file.is_some()
            && (options.shell.is_some() || !options.args.is_empty() || options.panes != 1)
        {
            bail!(tr(i18n_key::RDP_FILE_ARGUMENTS));
        }
        Ok(Some(options))
    }
}
pub(crate) fn run() -> Result<()> {
    #[cfg(windows)]
    if rustterm::update::run_update_helper()? {
        return Ok(());
    }
    if std::env::args_os().skip(1).collect::<Vec<_>>() == ["--credential-worker"] {
        return rustterm::config::run_credential_worker().map_err(Into::into);
    }
    let mut context = startup_error::StartupContext::default();
    let result = run_application(&mut context);
    if let Err(error) = &result {
        startup_error::report(error, &context);
    }
    result
}

fn workspace_window_options(bounds: Bounds<gpui::Pixels>) -> WindowOptions {
    WindowOptions {
        app_id: Some("io.rustterm.RustTerm".into()),
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        window_decorations: Some(gpui::WindowDecorations::Client),
        window_background: gpui::WindowBackgroundAppearance::Transparent,
        titlebar: Some(TitlebarOptions {
            title: Some("RustTerm".into()),
            // Windows uses this flag instead of window_decorations.
            appears_transparent: cfg!(target_os = "windows"),
            ..Default::default()
        }),
        window_min_size: Some(size(px(700.), px(460.))),
        ..Default::default()
    }
}

fn desktop_application() -> (gpui::Application, Option<gpui::WindowingRequest>) {
    // GPUI panics if initial display attachment fails. Its asynchronous
    // windowing request returns that error to our startup dialog instead.
    // An inherited Wayland socket can only be consumed at initialization.
    #[cfg(target_os = "linux")]
    if std::env::var_os("WAYLAND_SOCKET").is_none() && std::env::var_os("GPUI_HEADLESS").is_none() {
        let display = gpui::GraphicalEnvironment {
            activation_token: std::env::var("XDG_ACTIVATION_TOKEN").ok(),
            ..gpui::GraphicalEnvironment::detect()
        };
        return (
            gpui_platform::application().with_windowing(gpui::WindowingRequest::Headless),
            Some(gpui::WindowingRequest::Windowed(display)),
        );
    }
    (gpui_platform::application(), None)
}

fn run_application(context: &mut startup_error::StartupContext) -> Result<()> {
    if std::env::args().skip(1).eq(["--version"]) {
        println!("RustTerm {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    #[cfg(windows)]
    {
        if rustterm::update::recover_interrupted_update()? {
            return Ok(());
        }
        rustterm::update::cleanup_completed_updates();
    }
    let Some(options) = Options::parse(std::env::args().skip(1))? else {
        println!("{}", tr(i18n_key::COMMON_CLI_HELP));
        return Ok(());
    };
    let restore = options.should_restore_workspace();
    let paths = AppPaths::discover(options.config_dir.clone())?;
    context.paths = Some(paths.clone());
    let restart_directory = options.config_dir.as_ref().map(|_| paths.config.clone());
    let lock = ConfigLock::acquire(&paths.config);
    #[cfg(windows)]
    let lock = if options.activate_existing
        && matches!(lock, Err(rustterm::config::ConfigError::AlreadyRunning))
    {
        if instance_activation::activate(&paths.config) {
            return Ok(());
        }
        // The original process may have exited while its window was starting.
        ConfigLock::acquire(&paths.config)
    } else {
        lock
    };
    let lock = lock?;
    rustterm::session::VpnRoute::configure_device_storage(&paths)?;
    // Load failures also need diagnostics, before a GPUI window exists.
    context.logs_ready = paths.prepare_logs().is_ok();
    let mut config = paths.load_config()?;
    set_language(config.settings.language);
    #[cfg(target_os = "linux")]
    if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
        bail!(tr(
            i18n_key::COMMON_NO_X11_WAYLAND_SESSION_START_RUSTTERM_FROM_THE_UBUNTU_DESKTOP
        ));
    }
    config.settings.theme.upgrade_legacy_default();
    if let Some(font) = options.font {
        config.settings.font_family = font;
    }
    if let Some(size) = options.font_size {
        config.settings.font_size = size;
    }
    config.validate()?;
    if !paths.config.join("config.toml").exists() {
        paths.save_config(&config)?;
    }
    let initial = if let Some(shell) = options.shell {
        Profile::local(
            tr(i18n_key::COMMON_TEMPORARY_LOCAL_TERMINAL),
            LocalConfig {
                shell,
                args: options.args,
                ..LocalConfig::default()
            },
        )
    } else {
        let mut profile = config
            .profiles
            .iter()
            .find(|p| matches!(p.connection, Connection::Local(_)))
            .cloned()
            .unwrap_or_else(|| {
                Profile::local(tr(i18n_key::COMMON_LOCAL_TERMINAL), LocalConfig::default())
            });
        if !options.args.is_empty()
            && let Connection::Local(local) = &mut profile.connection
        {
            local.args = options.args;
            profile.id = rustterm::config::Uuid::new_v4();
        }
        profile
    };
    let exit_update = ExitUpdate::default();
    let workspace = paths.load_workspace();
    let saved_window = workspace.0.snapshot.main_placement().cloned();
    let startup = Startup {
        workspace,
        profile: initial,
        panes: options.panes,
        rdp_file: options.rdp_file,
        restore,
        exit_update: exit_update.clone(),
    };
    // GPUI consumes Wayland startup variables before any worker threads may run.
    let (application, display) = desktop_application();
    let logs = paths.logs();
    diagnostics::record(&logs, "application-start", 0);
    diagnostics::record(
        &logs,
        if std::env::var_os("WAYLAND_DISPLAY").is_some() {
            "backend-wayland"
        } else {
            "backend-x11"
        },
        0,
    );
    let startup_error = Rc::new(RefCell::new(None));
    let window_error = startup_error.clone();
    let open_window = move |cx: &mut App| {
        ui::set_theme(config.settings.app_theme, cx);
        ui::set_file_icon_theme(config.settings.sftp_icon_theme, cx);
        ui::prompt::install(cx);
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit()
            }
        })
        .detach();
        let bounds = Bounds::centered(
            None,
            size(
                px(config.settings.window_width),
                px(config.settings.window_height),
            ),
            cx,
        );
        let options = window_placement::options(bounds, saved_window.as_ref(), cx);
        cx.open_window(options, move |window, cx| {
            #[cfg(windows)]
            if let Some(placement) = saved_window {
                window_placement::restore(placement, window, cx);
            }
            cx.new(|cx| workspace::Workspace::new(config, paths, lock, startup, window, cx))
        })
    };
    application.with_assets(ui::Assets).run(move |cx| {
        // GPUI hides the platform cursor before dispatching a key. Restoring
        // its local arrow on motion would overwrite the remote native shape.
        cx.set_cursor_hide_mode(gpui::CursorHideMode::Never);
        let attach = display.map(|request| cx.request_windowing(request));
        cx.spawn(async move |cx| {
            let result = async {
                if let Some(attach) = attach {
                    attach.await?;
                }
                cx.update(open_window).await
            }
            .await;
            match result {
                Ok(_) => cx.update(|cx| cx.activate(true)),
                Err(error) => {
                    *window_error.borrow_mut() = Some(error.to_string());
                    cx.update(|cx| cx.quit());
                }
            }
        })
        .detach();
    });
    if let Some(error) = startup_error.borrow_mut().take() {
        bail!(trf!(
            i18n_key::COMMON_COULD_NOT_CREATE_WINDOW_ERROR,
            error = error
        ));
    }
    if let Some((action, installation)) = exit_update.take() {
        if action == UpdateAction::ApplyPortable {
            #[cfg(windows)]
            installation.apply_portable_on_exit()?;
            return Ok(());
        }
        #[cfg(windows)]
        if installation.is_portable() {
            return installation.restart_portable(restart_directory.as_deref());
        }
        let mut command = std::process::Command::new(installation.executable());
        if let Some(directory) = restart_directory {
            command.arg("--config-dir").arg(directory);
        }
        #[cfg(windows)]
        {
            command.spawn().context("Could not restart RustTerm")?;
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            return Err(command.exec()).context("Could not restart RustTerm");
        }
    }
    Ok(())
}
// Own the test context. GPUI's borrowed add_window_view keeps the app
// alive until TestAppContext::quit, leaving old sessions in the history budget.
#[cfg(test)]
fn test_window<V: gpui::Render + 'static>(
    app: &mut gpui::TestAppContext,
    build: impl FnOnce(&mut gpui::Window, &mut gpui::Context<V>) -> V,
) -> (gpui::Entity<V>, gpui::VisualTestContext) {
    let handle = app.add_window(build);
    let view = handle.root(app).unwrap();
    let cx = gpui::VisualTestContext::from_window(handle.into(), app);
    cx.run_until_parked();
    (view, cx)
}

#[cfg(test)]
fn switch_windows(cx: &mut gpui::VisualTestContext) {
    cx.deactivate_window();
    cx.run_until_parked();
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
}

#[cfg(test)]
fn interrupt_click(cx: &mut gpui::VisualTestContext, selector: &'static str) {
    let point = cx.debug_bounds(selector).unwrap().center();
    cx.simulate_mouse_down(point, gpui::MouseButton::Left, Default::default());
    switch_windows(cx);
    cx.simulate_mouse_up(point, gpui::MouseButton::Left, Default::default());
    cx.run_until_parked();
}

#[cfg(test)]
fn interrupt_space_with_click(cx: &mut gpui::VisualTestContext, selector: &'static str) {
    cx.simulate_keystrokes("space");
    let point = cx.debug_bounds(selector).expect(selector).center();
    cx.simulate_mouse_down(point, gpui::MouseButton::Left, Default::default());
    cx.simulate_event(gpui::KeyUpEvent {
        keystroke: gpui::Keystroke::parse("space").unwrap(),
    });
    cx.simulate_mouse_up(point, gpui::MouseButton::Left, Default::default());
    cx.run_until_parked();
}

#[cfg(test)]
fn second_click(cx: &mut gpui::VisualTestContext, position: gpui::Point<gpui::Pixels>) {
    cx.simulate_event(gpui::MouseDownEvent {
        position,
        button: gpui::MouseButton::Left,
        modifiers: Default::default(),
        click_count: 2,
        first_mouse: false,
    });
    cx.simulate_event(gpui::MouseUpEvent {
        position,
        button: gpui::MouseButton::Left,
        modifiers: Default::default(),
        click_count: 2,
    });
    cx.run_until_parked();
}

#[cfg(test)]
fn repeat_key(cx: &mut gpui::VisualTestContext, key: &'static str) {
    cx.simulate_event(gpui::KeyDownEvent {
        keystroke: gpui::Keystroke::parse(key).unwrap(),
        is_held: true,
        prefer_character_input: false,
    });
    cx.run_until_parked();
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn portable_updates_are_applied_on_quit_and_relaunch_only_on_request() {
        assert_eq!(
            UpdateAction::on_close(true, false),
            Some(UpdateAction::ApplyPortable)
        );
        assert_eq!(
            UpdateAction::on_close(true, true),
            Some(UpdateAction::Restart)
        );
        assert_eq!(UpdateAction::on_close(false, false), None);
        assert_eq!(
            UpdateAction::on_close(false, true),
            Some(UpdateAction::Restart)
        );
    }

    #[test]
    fn rejects_invalid_options() {
        for args in [
            vec!["--panes", "3"],
            vec!["--font-size", "NaN"],
            vec!["--shell"],
        ] {
            assert!(Options::parse(args.into_iter().map(String::from)).is_err());
        }
    }
    #[test]
    fn help_needs_no_configuration() {
        assert!(Options::parse(["--help".into()]).unwrap().is_none());
    }
    #[test]
    fn only_an_ordinary_launch_can_activate_an_existing_workspace() {
        for (args, expected) in [
            (vec![], true),
            (vec!["--config-dir", "profile"], true),
            (vec!["--shell", "cmd.exe"], false),
            (vec!["--", "/c", "echo hello"], false),
            (vec!["--panes", "4"], false),
            (vec!["--panes", "1"], false),
            (vec!["--"], false),
            (vec!["--font", "Consolas"], false),
            (vec!["--font-size", "16"], false),
        ] {
            let options = Options::parse(args.iter().copied().map(str::to_owned))
                .unwrap()
                .unwrap();
            assert_eq!(options.activate_existing, expected, "{args:?}");
        }
    }
    #[test]
    fn shell_arguments_are_not_interpreted() {
        let o = Options::parse(
            ["--shell", "/bin/sh", "--", "-c", "echo '$HOME'"]
                .into_iter()
                .map(String::from),
        )
        .unwrap()
        .unwrap();
        assert_eq!(o.args, ["-c", "echo '$HOME'"]);
    }
    #[test]
    fn rdp_file_argument_opens_a_single_draft_after_unlock() {
        let file = "团队.RDP";
        let options = Options::parse([file.to_owned()]).unwrap().unwrap();
        assert!(!options.should_restore_workspace());
        assert!(!options.activate_existing);
        assert_eq!(options.rdp_file, Some(PathBuf::from(file)));
        for args in [
            vec![file, file],
            vec!["--shell", "sh", file],
            vec![file, "--", "-c"],
        ] {
            assert!(Options::parse(args.into_iter().map(str::to_owned)).is_err());
        }
    }

    #[test]
    fn explicit_shell_intent_disables_workspace_restore() {
        for args in [
            vec!["--", "-c", "printf hi"],
            vec!["--shell", "/bin/bash"],
            vec!["--panes", "4"],
        ] {
            let options = Options::parse(args.into_iter().map(str::to_owned))
                .unwrap()
                .unwrap();
            assert!(!options.should_restore_workspace());
        }
        for args in [
            vec![],
            vec!["--panes", "1"],
            vec!["--font-size", "16"],
            vec!["--"],
        ] {
            let options = Options::parse(args.into_iter().map(str::to_owned))
                .unwrap()
                .unwrap();
            assert!(options.should_restore_workspace());
        }
    }
}
