use super::*;
use crate::app::tunnel_panel::{PortSource, TunnelPanel};
use gpui::Task;
use rustterm::{
    config::Connection,
    session::{ForwardRegistry, ForwardSettings},
};

#[derive(Default)]
pub(super) struct Ports {
    pub registry: ForwardRegistry,
    synchronized: HashMap<Uuid, ForwardSettings>,
    poll: Option<Task<()>>,
    status: (usize, usize),
}

impl Workspace {
    pub(super) fn capture_port_settings(&mut self) -> bool {
        let mut changed = false;
        for (id, controller, _) in self.ports.registry.controllers_for_sync() {
            let Some(profile) = self.config.profiles.iter_mut().find(|p| p.id == id) else {
                continue;
            };
            let Connection::Ssh(config) = &mut profile.connection else {
                continue;
            };
            if !self.ports.registry.matches_target(id, config) {
                continue;
            }
            let saved = ForwardSettings {
                rules: config.forwards.clone(),
                automatic: config.auto_forward.clone(),
            };
            if self
                .ports
                .synchronized
                .get(&id)
                .is_none_or(|previous| *previous == saved)
            {
                let runtime = controller.settings();
                changed |= runtime != saved;
                config.forwards = runtime.rules;
                config.auto_forward = runtime.automatic;
            }
        }
        changed
    }

    pub(super) fn start_port_sync(&mut self, cx: &mut Context<Self>) {
        self.ports.poll = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                if this
                    .update(cx, |this, cx| {
                        if this.closing {
                            return false;
                        }
                        // Keep a form's commit snapshot stable. Discovery keeps
                        // running; its next snapshot is merged after the save.
                        if this.modal_saving {
                            return true;
                        }
                        let mut changed = false;
                        let mut visible = false;
                        for (id, controller, retired) in this.ports.registry.controllers_for_sync()
                        {
                            let Some(profile) =
                                this.config.profiles.iter_mut().find(|p| p.id == id)
                            else {
                                this.ports.registry.remove(id);
                                this.ports.synchronized.remove(&id);
                                continue;
                            };
                            let Connection::Ssh(config) = &mut profile.connection else {
                                this.ports.registry.remove(id);
                                this.ports.synchronized.remove(&id);
                                continue;
                            };
                            if !this.ports.registry.matches_target(id, config) {
                                this.ports.registry.remove(id);
                                this.ports.synchronized.remove(&id);
                                visible = true;
                                continue;
                            }
                            let saved = ForwardSettings {
                                rules: config.forwards.clone(),
                                automatic: config.auto_forward.clone(),
                            };
                            let runtime = controller.settings();
                            let previous = this
                                .ports
                                .synchronized
                                .entry(id)
                                .or_insert_with(|| saved.clone());
                            if saved != *previous {
                                // An explicit connection edit wins over an older
                                // runtime snapshot; do not overwrite a form commit.
                                let merged = merge_edits(previous, &saved, runtime);
                                if retired || controller.configure(merged.clone()).is_ok() {
                                    config.forwards = merged.rules.clone();
                                    config.auto_forward = merged.automatic.clone();
                                    *previous = merged;
                                    changed = true;
                                }
                            } else if runtime != *previous {
                                config.forwards = runtime.rules.clone();
                                config.auto_forward = runtime.automatic.clone();
                                *previous = runtime;
                                changed = true;
                            }
                            if retired {
                                this.ports.registry.forget_retired(id, &controller);
                                this.ports.synchronized.remove(&id);
                            }
                        }
                        this.sync_port_panel(None, cx);
                        if changed {
                            this.save(cx);
                        }
                        // Refresh the shared status count without tying discovery
                        // or listener lifetimes to visibility of this panel.
                        let status = (
                            this.ports.registry.connections().len(),
                            this.background_port_count(),
                        );
                        if status != this.ports.status || visible {
                            this.ports.status = status;
                            cx.notify();
                        }
                        true
                    })
                    .ok()
                    != Some(true)
                {
                    break;
                }
            }
        }));
    }

    pub(super) fn active_ports(&self, window: &Window) -> Option<Entity<TunnelPanel>> {
        self.window_dock(window).active_ports().cloned()
    }

    pub(super) fn background_port_count(&self) -> usize {
        self.ports
            .registry
            .connections()
            .iter()
            .map(|(_, controller)| {
                controller
                    .statuses()
                    .iter()
                    .filter(|status| status.enabled)
                    .count()
            })
            .sum()
    }

    pub(super) fn open_all_ports(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.lock_screen.locked || self.modal_in(window).is_some() {
            return;
        }
        self.open_session_tool(SessionTool::Ports, window, cx);
    }

    fn port_sources(&self) -> Vec<PortSource> {
        let active = self.ports.registry.connections();
        if active.is_empty() {
            return Vec::new();
        }
        let profiles = self
            .config
            .profiles
            .iter()
            .map(|p| (p.id, p))
            .collect::<HashMap<_, _>>();
        let mut sources: Vec<_> = active
            .into_iter()
            .map(|(id, controller)| PortSource {
                id,
                name: profiles
                    .get(&id)
                    .map_or_else(|| "SSH".into(), |p| p.name.clone()),
                detail: None,
                controller,
            })
            .collect();
        sources.sort_by(|a, b| a.name.cmp(&b.name));
        let groups = std::cell::LazyCell::new(|| self.tab_group_paths());
        for namesakes in sources
            .chunk_by_mut(|a, b| a.name == b.name)
            .filter(|chunk| chunk.len() > 1)
        {
            for source in namesakes.iter_mut() {
                if let Some(profile) = profiles.get(&source.id) {
                    let target = super::connection_labels::describe(&profile.connection);
                    source.detail = Some(match profile.group.and_then(|id| groups.get(&id)) {
                        Some(group) => format!("{group} · {target}"),
                        None => target,
                    });
                }
            }
            namesakes.sort_by(|a, b| (&a.detail, a.id).cmp(&(&b.detail, b.id)));
        }
        sources
    }

    pub(super) fn sync_port_panel(&mut self, opening: Option<gpui::WindowId>, cx: &mut gpui::App) {
        if !std::iter::once(&self.primary.dock)
            .chain(self.detached.values().map(|host| &host.dock))
            .any(|dock| dock.tool() == Some(SessionTool::Ports))
        {
            return;
        }
        let sources = self.port_sources();
        for host in std::iter::once(&mut self.primary).chain(self.detached.values_mut()) {
            if host.dock.tool() != Some(SessionTool::Ports) {
                continue;
            }
            // SSH can finish connecting after the panel has already shown a fallback.
            let preferred = self
                .pane_profiles
                .current(&host.focused())
                .and_then(|profile| sources.iter().find(|source| source.id == profile.id))
                .map(|source| &source.controller);
            if let Some(panel) = &host.dock.ports {
                let entering = opening == Some(host.state.handle.window_id());
                panel.update(cx, |panel, cx| {
                    panel.update_connections(&sources, preferred, entering, cx)
                });
                if sources.is_empty() && !panel.read(cx).has_editor() {
                    host.dock.ports = None;
                }
            } else if let Some(first) = sources.first() {
                let controller = preferred.unwrap_or(&first.controller);
                host.dock.ports = Some(cx.new(|cx| {
                    TunnelPanel::new(sources.clone(), controller.clone(), host.state.clone(), cx)
                }));
            }
        }
    }
}

fn merge_edits(
    previous: &ForwardSettings,
    saved: &ForwardSettings,
    mut runtime: ForwardSettings,
) -> ForwardSettings {
    if saved.rules != previous.rules {
        runtime.rules = saved.rules.clone();
    }
    if saved.automatic.enabled != previous.automatic.enabled {
        runtime.automatic.enabled = saved.automatic.enabled;
    }
    if saved.automatic.projects != previous.automatic.projects {
        runtime.automatic.projects = saved.automatic.projects.clone();
    }
    if saved.automatic.services != previous.automatic.services {
        runtime.automatic.services = saved.automatic.services.clone();
    }
    runtime
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    fn saved_rules() -> Vec<rustterm::config::PortForward> {
        let mut rules =
            rustterm::config::ssh::parse_forwards("L 127.0.0.1:8080 target:80").unwrap();
        rules[0].enabled = false;
        rules
    }

    #[cfg(target_os = "linux")]
    fn click(cx: &mut gpui::VisualTestContext, button: &'static str) {
        let area = cx.debug_bounds(button).expect(button);
        cx.simulate_click(area.center(), Default::default());
        cx.run_until_parked();
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn ports_distinguish_same_name_hosts_in_different_projects(app: &mut gpui::TestAppContext) {
        use rustterm::config::{Group, Profile};
        let (dir, ws, ref mut cx) = super::super::test_support::workspace(app, Default::default());
        let registry = ws.read_with(cx, |ws, _| ws.ports.registry.clone());
        let ids = [Uuid::new_v4(), Uuid::new_v4()];
        let next_id = std::cell::RefCell::new(ids.into_iter());
        let rules = saved_rules();
        let (_server, mut config, sessions) =
            crate::app::test_ssh::with_options::<2>(dir.path(), "Ready", |options| {
                options.forwarding_registry =
                    Some((registry.clone(), next_id.borrow_mut().next().unwrap()));
                options.forwards = rules.clone();
            });
        config.forwards = rules.clone();
        cx.simulate_resize(gpui::size(gpui::px(1440.), gpui::px(780.)));
        ws.update_in(cx, |ws, window, cx| {
            window.activate_window();
            let company = Group::new("Company");
            let parent = company.id;
            ws.config.groups.push(company);
            for ((id, project), session) in ids.into_iter().zip(["One", "Two"]).zip(sessions) {
                let mut group = Group::new(project);
                group.parent = Some(parent);
                let mut profile = Profile::ssh("Build", config.clone());
                profile.id = id;
                profile.group = Some(group.id);
                ws.config.groups.push(group);
                ws.config.profiles.push(profile.clone());
                let slot = ws.reserve_pane(None, None);
                ws.add_session(profile, Ok(session), slot, window, cx);
            }
            ws.open_all_ports(window, cx);
        });
        cx.run_until_parked();
        for project in ["Two", "One"] {
            assert!(cx.debug_bounds("port-source-detail").is_some());
            cx.update(|window, cx| {
                let panel = ws.read(cx).active_ports(window).unwrap();
                assert!(panel.read(cx).pending_removal().is_none());
                let label = panel.read(cx).selected_source().unwrap().label();
                assert!(label.contains("Build"));
                assert!(label.contains(&format!("Company / {project}")), "{label}");
                assert!(label.contains(&format!("test@{}:{}", config.host, config.port)));
            });
            cx.simulate_keystrokes("enter");
            cx.run_until_parked();
            click(cx, "port-remove");
            assert!(cx.debug_bounds("port-remove-confirm").is_some());
            if project == "Two" {
                click(cx, "ports-source");
                cx.simulate_keystrokes("home enter");
                cx.run_until_parked();
            }
        }
        assert_eq!(registry.get(ids[1]).unwrap().settings().rules, rules);
        // Edits in another window must invalidate a pending confirmation
        // even when the rule UUID stays the same.
        let current = registry.get(ids[0]).unwrap();
        let mut replacement = current.settings();
        replacement.rules[0].destination_port = 8888;
        current.configure(replacement.clone()).unwrap();
        click(cx, "port-remove-confirm");
        assert_eq!(current.settings(), replacement);
        cx.update(|window, cx| {
            let panel = ws.read(cx).active_ports(window).unwrap();
            assert!(panel.read(cx).pending_removal().is_none());
        });
    }

    #[cfg(target_os = "linux")]
    fn open_saved_rule(
        app: &mut gpui::TestAppContext,
    ) -> (
        tempfile::TempDir,
        tokio::runtime::Runtime,
        Entity<Workspace>,
        rustterm::session::ForwardController,
        gpui::VisualTestContext,
    ) {
        use gpui::Focusable;
        use rustterm::config::Profile;
        let (dir, ws, mut cx) = super::super::test_support::workspace(app, Default::default());
        let registry = ws.read_with(&cx, |ws, _| ws.ports.registry.clone());
        let id = Uuid::new_v4();
        let rules = saved_rules();
        let (_server, mut config, [session]) =
            crate::app::test_ssh::with_options::<1>(dir.path(), "Ready", |options| {
                options.forwarding_registry = Some((registry.clone(), id));
                options.forwards = rules.clone();
            });
        config.forwards = rules.clone();
        cx.simulate_resize(gpui::size(gpui::px(1440.), gpui::px(780.)));
        ws.update_in(&mut cx, |ws, window, cx| {
            window.activate_window();
            let mut profile = Profile::ssh("Build", config);
            profile.id = id;
            ws.config.profiles.push(profile.clone());
            let slot = ws.reserve_pane(None, None);
            ws.add_session(profile, Ok(session), slot, window, cx);
            ws.open_all_ports(window, cx);
            ws.active_ports(window)
                .unwrap()
                .focus_handle(cx)
                .focus(window, cx);
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        let controller = registry.get(id).unwrap();
        (dir, _server, ws, controller, cx)
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn ports_keep_the_draft_when_the_ssh_source_is_removed(app: &mut gpui::TestAppContext) {
        let (_dir, _server, ws, controller, ref mut cx) = open_saved_rule(app);
        let rules = controller.settings();
        click(cx, "port-edit");
        cx.simulate_input("Proxy");
        ws.update_in(cx, |ws, window, cx| {
            let id = ws
                .active_ports(window)
                .unwrap()
                .read(cx)
                .selected_source()
                .unwrap()
                .id;
            ws.ports.registry.remove(id);
            ws.sync_port_panel(None, cx);
            assert!(ws.active_ports(window).is_some(), "retain the unsaved form");
            cx.notify();
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("ctrl-a ctrl-c");
        cx.update(|_, cx| {
            assert_eq!(
                cx.read_from_clipboard()
                    .and_then(|item| item.text())
                    .as_deref(),
                Some("Proxy")
            );
        });
        click(cx, "port-editor-save");
        assert_eq!(controller.settings(), rules);
        let cancel = cx.debug_bounds("port-editor-cancel").unwrap();
        let list = cx.debug_bounds("port-editor-panel").unwrap();
        assert!(
            cancel.is_contained_within(&list),
            "{cancel:?} outside {list:?}"
        );
        click(cx, "port-editor-cancel");
        assert!(cx.has_pending_prompt());
        cx.simulate_prompt_answer(rustterm::i18n::tr(
            rustterm::i18n::messages::WORKSPACE_DISCARD_CHANGES,
        ));
        cx.run_until_parked();
        ws.update_in(cx, |ws, window, cx| {
            ws.sync_port_panel(None, cx);
            assert!(ws.active_ports(window).is_none());
        });
    }

    #[cfg(target_os = "linux")]
    fn detach_selected(owner: &Entity<Workspace>, cx: &mut gpui::VisualTestContext) {
        owner.update_in(cx, |ws, window, cx| {
            let tab = ws.primary.selected().unwrap().id;
            ws.move_dragged_tab(tab, None, None, window, cx);
        });
        cx.run_until_parked();
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn detaching_waits_for_an_incoming_port_rule_paste(app: &mut gpui::TestAppContext) {
        let (_dir, _server, owner, controller, ref mut cx) = open_saved_rule(app);
        click(cx, "port-edit");
        let copy = cx.update(|_, cx| crate::app::clipboard::SelectionBuffer::Clipboard.request(cx));
        cx.simulate_keystrokes("ctrl-a ctrl-v");
        assert!(cx.update(|window, cx| owner.read(cx).input_composing(window, cx)));
        detach_selected(&owner, cx);
        assert!(owner.read_with(cx, |ws, _| ws.detached.is_empty()));
        cx.update(|_, cx| copy.publish("Web".into(), cx));
        cx.run_until_parked();
        click(cx, "port-editor-save");
        assert_eq!(controller.settings().rules[0].name, "Web");
        detach_selected(&owner, cx);
        assert_eq!(owner.read_with(cx, |ws, _| ws.detached.len()), 1);
    }

    #[cfg(target_os = "linux")]
    fn cancel_close(cx: &mut gpui::VisualTestContext, expect_draft: bool) {
        use rustterm::i18n::{messages as key, tr};
        cx.run_until_parked();
        let (_, message) = cx.cx.pending_prompt().expect("closing a live SSH session");
        assert_eq!(
            message.contains(tr(key::PORTS_RULE_UNSAVED)),
            expect_draft,
            "{message}"
        );
        cx.cx.simulate_prompt_answer(tr(key::COMMON_CANCEL));
        cx.run_until_parked();
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn quitting_reports_a_hidden_port_draft_only_until_saved(app: &mut gpui::TestAppContext) {
        let (_dir, _server, owner, controller, ref mut cx) = open_saved_rule(app);
        click(cx, "port-edit");
        cx.simulate_keystrokes("ctrl-a");
        cx.simulate_input("Web");
        owner.update_in(cx, |ws, window, cx| ws.close_utility_panel(window, cx));
        cx.run_until_parked();
        assert!(cx.debug_bounds("port-editor-panel").is_none());
        owner.update_in(cx, |ws, window, cx| ws.request_exit(window, cx));
        cancel_close(cx, true);
        owner.update_in(cx, |ws, window, cx| ws.open_all_ports(window, cx));
        cx.run_until_parked();
        click(cx, "port-editor-save");
        assert_eq!(controller.settings().rules[0].name, "Web");
        owner.update_in(cx, |ws, window, cx| ws.request_exit(window, cx));
        cancel_close(cx, false);
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn closing_or_merging_a_detached_window_protects_its_port_draft(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, _server, owner, controller, ref mut main) = open_saved_rule(app);
        detach_selected(&owner, main);
        let handle = owner.read_with(main, |ws, _| {
            ws.detached.values().next().unwrap().state.handle
        });
        let mut cx = gpui::VisualTestContext::from_window(handle, main);
        cx.simulate_resize(gpui::size(gpui::px(1440.), gpui::px(780.)));
        Workspace::in_test_window(&owner, &mut cx, |ws, window, cx| {
            window.activate_window();
            ws.open_all_ports(window, cx);
        });
        cx.run_until_parked();
        click(&mut cx, "port-rule-row-0");
        click(&mut cx, "port-edit");
        cx.simulate_keystrokes("ctrl-a");
        cx.simulate_input("Web");
        Workspace::in_test_window(&owner, &mut cx, |ws, window, cx| {
            ws.request_window_close(window, cx);
        });
        cancel_close(&mut cx, true);
        Workspace::in_test_window(&owner, &mut cx, |ws, window, cx| {
            ws.confirm_close(vec![ws.window_focus(window)], window, cx);
        });
        cancel_close(&mut cx, true);
        Workspace::in_test_window(&owner, &mut cx, |ws, window, cx| {
            ws.close_utility_panel(window, cx);
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("port-editor-panel").is_none());
        let merge = |cx: &mut gpui::VisualTestContext| {
            Workspace::in_test_window(&owner, cx, |ws, window, cx| {
                let tab = ws.host(window).selected().unwrap().id;
                let main = ws.primary.state.handle.window_id();
                ws.move_dragged_tab(tab, Some(main), None, window, cx);
            });
            cx.run_until_parked();
        };
        merge(&mut cx);
        assert_eq!(owner.read_with(main, |ws, _| ws.detached.len()), 1);
        assert!(cx.debug_bounds("port-editor-panel").is_some());
        assert!(cx.debug_bounds("port-error").is_some());
        click(&mut cx, "port-editor-save");
        assert_eq!(controller.settings().rules[0].name, "Web");
        merge(&mut cx);
        assert!(owner.read_with(main, |ws, _| ws.detached.is_empty()));
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn ports_wait_for_a_pending_edit_before_saving_or_closing(app: &mut gpui::TestAppContext) {
        let (_dir, _server, _ws, controller, ref mut cx) = open_saved_rule(app);
        let original = controller.settings();
        click(cx, "port-edit");
        cx.simulate_keystrokes("shift-escape");
        cx.run_until_parked();
        assert!(cx.debug_bounds("port-editor-panel").is_some());
        let copy = cx.update(|_, cx| crate::app::clipboard::SelectionBuffer::Clipboard.request(cx));
        cx.simulate_keystrokes("ctrl-a ctrl-v");
        for button in ["port-editor-save", "port-editor-cancel"] {
            click(cx, button);
            assert!(cx.debug_bounds("port-editor-panel").is_some(), "{button}");
            assert_eq!(controller.settings(), original);
            assert!(!cx.has_pending_prompt());
        }
        cx.update(|_, cx| copy.publish("Web".into(), cx));
        cx.run_until_parked();
        click(cx, "port-editor-save");
        assert_eq!(controller.settings().rules[0].name, "Web");
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn ports_duplicate_listener_focuses_the_port_for_correction(app: &mut gpui::TestAppContext) {
        let (_dir, _server, _ws, controller, ref mut cx) = open_saved_rule(app);
        click(cx, "ports-add");
        cx.simulate_input("Reports");
        click(cx, "port-enabled");
        click(cx, "port-editor-save");
        assert_eq!(controller.settings().rules.len(), 1);
        assert!(cx.debug_bounds("port-editor-panel").is_some());
        assert!(cx.debug_bounds("port-error").is_some());

        cx.simulate_input("8081");
        cx.run_until_parked();
        assert!(cx.debug_bounds("port-error").is_none());
        click(cx, "port-editor-save");
        let rules = controller.settings().rules;
        assert_eq!(
            rules.len(),
            2,
            "the duplicate listener could not be corrected"
        );
        assert_eq!(rules[1].name, "Reports");
        assert_eq!(rules[1].bind_port, 8081);
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn ports_saving_preserves_other_rules_from_another_window(app: &mut gpui::TestAppContext) {
        let (_dir, _server, _ws, controller, ref mut cx) = open_saved_rule(app);
        click(cx, "port-edit");
        cx.simulate_input("Proxy");
        let mut latest = controller.settings();
        let mut other = saved_rules().pop().unwrap();
        other.bind_port = 8081;
        latest.rules.push(other);
        controller.configure(latest.clone()).unwrap();
        click(cx, "port-editor-save");
        latest.rules[0].name = "Proxy".into();
        assert_eq!(controller.settings(), latest);
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn ports_saving_does_not_recreate_a_rule_removed_elsewhere(app: &mut gpui::TestAppContext) {
        let (_dir, _server, _ws, controller, ref mut cx) = open_saved_rule(app);
        click(cx, "port-edit");
        cx.simulate_input("Proxy");
        controller.configure(ForwardSettings::default()).unwrap();
        click(cx, "port-editor-save");
        assert!(controller.settings().rules.is_empty());
        assert!(cx.debug_bounds("port-error").is_some());
        let cancel = cx.debug_bounds("port-editor-cancel").unwrap();
        let list = cx.debug_bounds("port-editor-panel").unwrap();
        assert!(
            cancel.is_contained_within(&list),
            "{cancel:?} outside {list:?}"
        );
        click(cx, "port-editor-cancel");
        assert!(
            cx.cx.pending_prompt().is_some(),
            "keep the draft after conflict"
        );
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn ports_saving_does_not_overwrite_a_retargeted_rule(app: &mut gpui::TestAppContext) {
        let (_dir, _server, _ws, controller, ref mut cx) = open_saved_rule(app);
        click(cx, "port-edit");
        cx.simulate_input("Proxy");
        let mut latest = controller.settings();
        latest.rules[0].destination_port = 8888;
        controller.configure(latest.clone()).unwrap();
        click(cx, "port-editor-save");
        assert_eq!(controller.settings(), latest);
        assert!(cx.debug_bounds("port-error").is_some());
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn ports_action_press_expires_if_another_window_retargets_the_same_rule(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, _server, _ws, controller, ref mut cx) = open_saved_rule(app);
        let edit = cx.debug_bounds("port-edit").unwrap().center();
        cx.simulate_mouse_down(edit, gpui::MouseButton::Left, Default::default());
        let mut latest = controller.settings();
        latest.rules[0].destination_port = 8888;
        // An extra row signals that the controller's new snapshot is visible.
        latest.rules.push(rule_list(2).pop().unwrap());
        controller.configure(latest.clone()).unwrap();
        wait_for_rule(cx, "port-rule-row-1");
        assert!(cx.debug_bounds("port-edit").unwrap().contains(&edit));
        cx.simulate_mouse_up(edit, gpui::MouseButton::Left, Default::default());
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("port-editor-panel").is_none(),
            "a press on the old target opened the replacement target"
        );
        // Changes to other rules must not interrupt an intentional click.
        cx.simulate_mouse_down(edit, gpui::MouseButton::Left, Default::default());
        latest.rules.push(rule_list(3).pop().unwrap());
        controller.configure(latest).unwrap();
        wait_for_rule(cx, "port-rule-row-2");
        cx.simulate_mouse_up(edit, gpui::MouseButton::Left, Default::default());
        cx.run_until_parked();
        assert!(cx.debug_bounds("port-editor-panel").is_some());
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn ports_auto_press_expires_when_another_window_toggles_it(app: &mut gpui::TestAppContext) {
        let (_dir, _server, _ws, controller, ref mut cx) = open_saved_rule(app);
        let point = cx.debug_bounds("ports-auto").unwrap().center();
        cx.simulate_mouse_down(point, gpui::MouseButton::Left, Default::default());
        let mut settings = controller.settings();
        assert!(!settings.automatic.enabled);
        settings.automatic.enabled = true;
        controller.configure(settings).unwrap();
        cx.background_executor
            .advance_clock(Duration::from_millis(500));
        cx.run_until_parked();
        assert!(cx.debug_bounds("ports-auto").unwrap().contains(&point));
        cx.simulate_mouse_up(point, gpui::MouseButton::Left, Default::default());
        cx.run_until_parked();
        assert!(controller.settings().automatic.enabled);

        // A local toggle keeps focus for the next keyboard action.
        click(cx, "ports-auto");
        assert!(!controller.settings().automatic.enabled);
        cx.simulate_keystrokes("space");
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("space").unwrap(),
        });
        cx.run_until_parked();
        assert!(controller.settings().automatic.enabled);
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn ports_toggling_does_not_restore_a_removed_rule(app: &mut gpui::TestAppContext) {
        let (_dir, _server, _ws, controller, ref mut cx) = open_saved_rule(app);
        controller.configure(ForwardSettings::default()).unwrap();
        click(cx, "port-toggle");
        assert!(controller.settings().rules.is_empty());
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn ports_report_a_changed_rule_at_each_step_of_removal(app: &mut gpui::TestAppContext) {
        let (_dir, _server, _ws, controller, ref mut cx) = open_saved_rule(app);
        let mut latest = controller.settings();
        // The visible row can lag behind another window's edit.
        latest.rules[0].destination_port = 8888;
        latest.rules.push(rule_list(2).pop().unwrap());
        controller.configure(latest.clone()).unwrap();
        click(cx, "port-remove");
        assert!(cx.debug_bounds("port-remove-confirm").is_none());
        assert!(cx.debug_bounds("port-error").is_some());

        // Starting again on the updated row clears the previous warning.
        wait_for_rule(cx, "port-rule-row-1");
        click(cx, "port-remove");
        assert!(cx.debug_bounds("port-error").is_none());
        assert!(cx.debug_bounds("port-remove-confirm").is_some());
        latest.rules[0].destination_port = 8889;
        latest.rules.push(rule_list(3).pop().unwrap());
        controller.configure(latest.clone()).unwrap();
        wait_for_rule(cx, "port-rule-row-2");
        assert!(cx.debug_bounds("port-remove-confirm").is_none());
        assert!(cx.debug_bounds("port-error").is_some());

        // Confirmation can also beat the next refresh.
        click(cx, "port-remove");
        assert!(cx.debug_bounds("port-error").is_none());
        latest.rules[0].destination_port = 8890;
        controller.configure(latest.clone()).unwrap();
        click(cx, "port-remove-confirm");
        assert!(cx.debug_bounds("port-remove-confirm").is_none());
        assert!(cx.debug_bounds("port-error").is_some());
        assert_eq!(controller.settings(), latest);
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn switching_windows_interrupts_port_removal_without_losing_the_rule(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, _server, _ws, controller, ref mut cx) = open_saved_rule(app);
        let original = controller.settings();
        click(cx, "port-remove");
        crate::app::interrupt_click(cx, "port-remove-confirm");
        assert_eq!(controller.settings(), original);
        click(cx, "port-remove-confirm");
        assert!(controller.settings().rules.is_empty());
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn switching_windows_interrupts_port_save_and_preserves_the_draft(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, _server, _ws, controller, ref mut cx) = open_saved_rule(app);
        let original = controller.settings();
        click(cx, "port-edit");
        cx.simulate_keystrokes("ctrl-a");
        cx.simulate_input("Web");
        crate::app::interrupt_click(cx, "port-editor-save");
        assert_eq!(controller.settings(), original);
        click(cx, "port-editor-save");
        assert_eq!(controller.settings().rules[0].name, "Web");
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn ports_removing_a_saved_rule_requires_confirmation(app: &mut gpui::TestAppContext) {
        let (_dir, _server, ws, controller, ref mut cx) = open_saved_rule(app);
        let rules = controller.settings().rules;
        click(cx, "port-remove");
        assert_eq!(controller.settings().rules, rules);
        assert!(cx.debug_bounds("port-remove-confirm").is_some());
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        cx.update(|window, cx| {
            let panel = ws.read(cx).active_ports(window).unwrap();
            assert!(panel.read(cx).pending_removal().is_none());
        });
        assert_eq!(controller.settings().rules, rules);
        click(cx, "port-remove");
        click(cx, "port-remove-confirm");
        assert!(controller.settings().rules.is_empty());
    }

    #[cfg(target_os = "linux")]
    fn open_port_sources(
        app: &mut gpui::TestAppContext,
        rules: &[rustterm::config::PortForward],
    ) -> (
        tempfile::TempDir,
        tokio::runtime::Runtime,
        Entity<Workspace>,
        [Uuid; 3],
        gpui::VisualTestContext,
    ) {
        use rustterm::config::{AppConfig, Profile};
        let (dir, ws, mut cx) = super::super::test_support::workspace(app, AppConfig::default());
        let registry = ws.read_with(&cx, |ws, _| ws.ports.registry.clone());
        let ids = [Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4()];
        let next_id = std::cell::RefCell::new(ids.into_iter());
        let (_server, mut config, sessions) =
            crate::app::test_ssh::with_options::<3>(dir.path(), "Ready", |options| {
                options.forwarding_registry =
                    Some((registry.clone(), next_id.borrow_mut().next().unwrap()));
                options.forwards = rules.to_vec();
            });
        config.forwards = rules.to_vec();
        cx.simulate_resize(gpui::size(gpui::px(1440.), gpui::px(780.)));
        ws.update_in(&mut cx, |ws, window, cx| {
            window.activate_window();
            for ((id, name), session) in
                ids.into_iter().zip(["Alpha", "Beta", "Zulu"]).zip(sessions)
            {
                let mut profile = Profile::ssh(name, config.clone());
                profile.id = id;
                ws.config.profiles.push(profile.clone());
                let slot = ws.reserve_pane(None, None);
                ws.add_session(profile, Ok(session), slot, window, cx);
            }
            assert_eq!(registry.connections().len(), 3);
            assert_eq!(
                ws.pane_profiles
                    .current(&ws.window_focus(window))
                    .unwrap()
                    .id,
                ids[2]
            );
            ws.open_all_ports(window, cx);
        });
        cx.run_until_parked();
        (dir, _server, ws, ids, cx)
    }

    #[cfg(target_os = "linux")]
    fn rule_list(count: u16) -> Vec<rustterm::config::PortForward> {
        (0..count)
            .map(|index| {
                let mut rule = saved_rules().remove(0);
                rule.bind_port += index;
                rule
            })
            .collect()
    }

    #[cfg(target_os = "linux")]
    fn scroll_rules(cx: &mut gpui::VisualTestContext) {
        let before = cx.debug_bounds("port-rule-row-9").unwrap();
        let position = cx.debug_bounds("port-rule-row-0").unwrap().center();
        cx.simulate_event(gpui::ScrollEvent {
            position,
            delta: gpui::ScrollDelta::Pixels(gpui::point(gpui::px(0.), gpui::px(-370.))),
            ..Default::default()
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("port-rule-row-9").unwrap().top() < before.top());
    }

    #[cfg(target_os = "linux")]
    fn wait_for_rule(cx: &mut gpui::VisualTestContext, row: &'static str) {
        wait_for_rule_list(cx, |cx| cx.debug_bounds(row).is_some());
    }

    #[cfg(target_os = "linux")]
    fn wait_for_rule_list(
        cx: &mut gpui::VisualTestContext,
        ready: impl Fn(&mut gpui::VisualTestContext) -> bool,
    ) {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !ready(cx) {
            assert!(
                std::time::Instant::now() < deadline,
                "rule list did not refresh"
            );
            std::thread::sleep(Duration::from_millis(5));
            cx.background_executor
                .advance_clock(Duration::from_millis(500));
            cx.run_until_parked();
        }
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn ports_follow_the_selected_rule_when_earlier_rows_disappear(app: &mut gpui::TestAppContext) {
        let (_dir, _server, ws, ids, ref mut cx) = open_port_sources(app, &rule_list(32));
        click(cx, "ports-source");
        cx.simulate_keystrokes("escape home");
        for _ in 0..16 {
            cx.simulate_keystrokes("down");
        }
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("port-rule-row-16").unwrap().bottom()
                <= cx.debug_bounds("ports-panel").unwrap().bottom()
        );
        let controller = ws.read_with(cx, |ws, _| ws.ports.registry.get(ids[2]).unwrap());
        let mut settings = controller.settings();
        settings.rules.drain(..16);
        controller.configure(settings).unwrap();
        wait_for_rule_list(cx, |cx| cx.debug_bounds("port-rule-row-16").is_none());
        let first = cx.debug_bounds("port-rule-row-0").unwrap();
        assert!(
            first.top() >= cx.debug_bounds("ports-source").unwrap().bottom(),
            "selection scrolled out of view"
        );
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(cx.debug_bounds("port-edit").unwrap().top() >= first.bottom());

        // A later refresh must respect a deliberate scroll away from this rule.
        scroll_rules(cx);
        let mut settings = controller.settings();
        settings.rules.pop();
        controller.configure(settings).unwrap();
        wait_for_rule_list(cx, |cx| cx.debug_bounds("port-rule-row-15").is_none());
        assert!(
            cx.debug_bounds("port-rule-row-0").unwrap().bottom()
                < cx.debug_bounds("ports-source").unwrap().bottom()
        );
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn ports_keep_edit_focus_when_an_earlier_rule_disappears(app: &mut gpui::TestAppContext) {
        let mut rules = rule_list(3);
        rules[1].name = "Reports".to_owned();
        let (_dir, _server, ws, ids, ref mut cx) = open_port_sources(app, &rules);
        click(cx, "port-rule-row-1");
        cx.simulate_keystrokes("tab tab tab");
        cx.run_until_parked();
        let controller = ws.read_with(cx, |ws, _| ws.ports.registry.get(ids[2]).unwrap());
        let mut settings = controller.settings();
        settings.rules.remove(0);
        controller.configure(settings).unwrap();
        wait_for_rule_list(cx, |cx| cx.debug_bounds("port-rule-row-2").is_none());
        cx.simulate_keystrokes("enter");
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("enter").unwrap(),
        });
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("port-editor-panel").is_some(),
            "Edit lost focus on refresh"
        );
        cx.simulate_keystrokes("ctrl-a ctrl-c");
        assert_eq!(
            cx.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()))
                .as_deref(),
            Some("Reports")
        );
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn ports_reveal_the_newly_saved_rule_when_the_controller_reports_it(
        app: &mut gpui::TestAppContext,
    ) {
        // Reserve the default port for the new, disabled rule.
        let (_dir, _server, ws, ids, ref mut cx) = open_port_sources(app, &rule_list(25)[1..]);
        click(cx, "ports-add");
        cx.simulate_input("Reports");
        click(cx, "port-enabled");
        click(cx, "port-editor-save");
        let controller = ws.read_with(cx, |ws, _| ws.ports.registry.get(ids[2]).unwrap());
        let settings = controller.settings();
        let added = settings.rules.last().unwrap();
        assert_eq!(added.name, "Reports");
        assert!(!added.enabled);
        wait_for_rule(cx, "port-rule-row-24");
        let row = cx.debug_bounds("port-rule-row-24").unwrap();
        assert!(
            row.bottom() <= cx.debug_bounds("ports-panel").unwrap().bottom(),
            "saved rule below viewport"
        );
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        let row = cx.debug_bounds("port-rule-row-24").unwrap();
        assert!(cx.debug_bounds("port-edit").unwrap().top() >= row.bottom());
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn ports_keep_the_selected_rule_visible_when_the_panel_shrinks(app: &mut gpui::TestAppContext) {
        let (_dir, _server, _ws, _ids, ref mut cx) = open_port_sources(app, &rule_list(24));
        click(cx, "ports-source");
        cx.simulate_keystrokes("escape end");
        cx.run_until_parked();
        cx.simulate_resize(gpui::size(gpui::px(1440.), gpui::px(445.)));
        cx.run_until_parked();
        let row = cx.debug_bounds("port-rule-row-23").unwrap();
        assert!(
            row.bottom() <= cx.debug_bounds("ports-panel").unwrap().bottom(),
            "selection below viewport"
        );
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(cx.debug_bounds("port-edit").is_some());
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn double_clicking_current_source_cannot_edit_an_expanded_rule(app: &mut gpui::TestAppContext) {
        let (_dir, _server, _ws, _ids, ref mut cx) = open_port_sources(app, &saved_rules());
        click(cx, "port-rule-row-0");
        let edit = cx.debug_bounds("port-edit").unwrap();
        click(cx, "ports-source");
        let current = cx.debug_bounds("port-source-row-2").unwrap();
        let point = current.intersect(&edit).center();
        assert!(current.contains(&point) && edit.contains(&point));
        cx.simulate_click(point, Default::default());
        cx.run_until_parked();
        assert!(cx.debug_bounds("port-edit").unwrap().contains(&point));
        crate::app::second_click(cx, point);
        assert!(cx.debug_bounds("port-editor-panel").is_none());
        click(cx, "port-edit");
        assert!(cx.debug_bounds("port-editor-panel").is_some());
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn double_clicking_a_port_source_leaves_its_rules_closed(app: &mut gpui::TestAppContext) {
        let (_dir, _server, ws, ids, ref mut cx) = open_port_sources(app, &saved_rules());
        click(cx, "ports-source");
        let point = cx.debug_bounds("port-source-row-0").unwrap().center();
        click(cx, "port-source-row-0");
        assert!(cx.debug_bounds("port-rule-row-0").unwrap().contains(&point));
        crate::app::second_click(cx, point);
        cx.update(|window, cx| {
            let panel = ws.read(cx).active_ports(window).unwrap();
            assert_eq!(panel.read(cx).selected_source().unwrap().id, ids[0]);
        });
        assert!(cx.debug_bounds("port-toggle").is_none());
        click(cx, "port-rule-row-0");
        assert!(cx.debug_bounds("port-toggle").is_some());
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn ports_chooser_preserves_the_rule_view_until_the_source_changes(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, _server, ws, ids, ref mut cx) = open_port_sources(app, &rule_list(24));
        let selected = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, cx| {
                ws.read(cx)
                    .active_ports(window)
                    .unwrap()
                    .read(cx)
                    .selected_source()
                    .unwrap()
                    .id
            })
        };
        let first = cx.debug_bounds("port-rule-row-0").unwrap();
        click(cx, "port-rule-row-0");
        assert!(cx.debug_bounds("port-edit").is_some());
        scroll_rules(cx);
        let middle = cx.debug_bounds("port-rule-row-9").unwrap();
        for exit in ["escape", "ports-source", "port-source-row-2"] {
            click(cx, "ports-source");
            assert!(cx.debug_bounds("port-source-row-2").is_some());
            if exit == "escape" {
                cx.simulate_keystrokes("escape");
                cx.run_until_parked();
            } else {
                click(cx, exit);
            }
            assert_eq!(selected(cx), ids[2]);
            assert_eq!(
                cx.debug_bounds("port-rule-row-9"),
                Some(middle),
                "{exit} moved the list"
            );
        }
        cx.simulate_keystrokes("home");
        cx.run_until_parked();
        assert!(cx.debug_bounds("port-edit").is_some());
        cx.simulate_keystrokes("end");
        cx.run_until_parked();
        click(cx, "ports-source");
        click(cx, "port-source-row-0");
        assert_eq!(selected(cx), ids[0]);
        assert_eq!(cx.debug_bounds("port-rule-row-0"), Some(first));
        assert!(cx.debug_bounds("port-edit").is_none());
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn ports_tab_reveals_controls_after_scrolling_away_from_the_rule(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, _server, _ws, _ids, ref mut cx) = open_port_sources(app, &rule_list(24));
        click(cx, "port-rule-row-0");
        scroll_rules(cx);
        let visible = |cx: &mut gpui::VisualTestContext, id: &'static str| {
            let control = cx.debug_bounds(id).expect(id);
            control.top() >= cx.debug_bounds("ports-source").unwrap().bottom()
                && control.bottom() <= cx.debug_bounds("ports-panel").unwrap().bottom()
        };
        assert!(!visible(cx, "ports-add"));
        for id in [
            "ports-add",
            "port-toggle",
            "port-edit",
            "port-remove",
            "ports-discover",
            "ports-auto",
        ] {
            cx.simulate_keystrokes("tab");
            cx.run_until_parked();
            assert!(visible(cx, id), "{id} is offscreen after Tab");
            if id == "port-edit" {
                scroll_rules(cx);
                assert!(!visible(cx, id), "focus overrode the wheel gesture");
            }
        }
        cx.simulate_keystrokes("shift-tab shift-tab");
        cx.run_until_parked();
        assert!(visible(cx, "port-remove"));
        cx.simulate_keystrokes("enter");
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("enter").unwrap(),
        });
        cx.run_until_parked();
        assert!(visible(cx, "port-remove-confirm"));
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn ports_enter_reveals_an_offscreen_rule_before_expanding_it(app: &mut gpui::TestAppContext) {
        let (_dir, _server, _ws, _ids, ref mut cx) = open_port_sources(app, &rule_list(24));
        click(cx, "ports-source");
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        scroll_rules(cx);
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("port-edit").is_none(),
            "expanded a hidden rule"
        );
        assert!(
            cx.debug_bounds("port-rule-row-0").unwrap().top()
                >= cx.debug_bounds("ports-source").unwrap().bottom()
        );
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(cx.debug_bounds("port-edit").is_some());
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn ports_rule_press_does_not_follow_a_disconnected_source(app: &mut gpui::TestAppContext) {
        let (_dir, _server, ws, ids, ref mut cx) = open_port_sources(app, &saved_rules());
        click(cx, "ports-source");
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        let row = cx.debug_bounds("port-rule-row-0").unwrap().center();
        cx.simulate_mouse_down(row, gpui::MouseButton::Left, Default::default());
        ws.update_in(cx, |ws, window, cx| {
            ws.ports.registry.remove(ids[2]);
            ws.sync_port_panel(None, cx);
            let panel = ws.active_ports(window).unwrap();
            assert_eq!(panel.read(cx).selected_source().unwrap().id, ids[0]);
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("port-rule-row-0").unwrap().contains(&row));
        cx.simulate_mouse_up(row, gpui::MouseButton::Left, Default::default());
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("port-edit").is_none(),
            "a press on Zulu expanded Alpha's forwarding rule"
        );
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("port-edit").is_none(),
            "Enter expanded a rule on the newly active connection"
        );
        click(cx, "port-rule-row-0");
        assert!(cx.debug_bounds("port-edit").is_some());
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn ports_rule_press_expires_when_another_rule_takes_its_place(app: &mut gpui::TestAppContext) {
        let (_dir, _server, _ws, controller, ref mut cx) = open_saved_rule(app);
        click(cx, "port-rule-row-0");
        let row = cx.debug_bounds("port-rule-row-0").unwrap().center();
        cx.simulate_mouse_down(row, gpui::MouseButton::Left, Default::default());
        let mut settings = controller.settings();
        settings.rules = rule_list(2);
        controller.configure(settings).unwrap();
        wait_for_rule(cx, "port-rule-row-1");
        assert!(cx.debug_bounds("port-rule-row-0").unwrap().contains(&row));
        cx.simulate_mouse_up(row, gpui::MouseButton::Left, Default::default());
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("port-edit").is_none(),
            "expanded a replacement rule"
        );
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("port-edit").is_none(),
            "Enter inherited a replacement rule without selecting it"
        );
        cx.simulate_keystrokes("home enter");
        cx.run_until_parked();
        assert!(cx.debug_bounds("port-edit").is_some());
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn ports_release_cannot_select_a_replacement_source(app: &mut gpui::TestAppContext) {
        let (_dir, _server, ws, ids, ref mut cx) = open_port_sources(app, &[]);
        let selected = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, cx| {
                let panel = ws.read(cx).active_ports(window).unwrap();
                panel.read(cx).selected_source().unwrap().id
            })
        };
        click(cx, "ports-source");
        let first = cx.debug_bounds("port-source-row-0").unwrap().center();
        cx.simulate_mouse_down(first, gpui::MouseButton::Left, Default::default());
        ws.update_in(cx, |ws, _, cx| {
            ws.ports.registry.remove(ids[0]);
            ws.sync_port_panel(None, cx);
        });
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("port-source-row-0")
                .unwrap()
                .contains(&first)
        );
        cx.simulate_mouse_up(first, gpui::MouseButton::Left, Default::default());
        cx.run_until_parked();
        assert_eq!(selected(cx), ids[2], "the press on Alpha selected Beta");
        click(cx, "port-source-row-0");
        assert_eq!(selected(cx), ids[1]);
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn ports_source_press_expires_when_the_same_profile_reconnects(app: &mut gpui::TestAppContext) {
        let (dir, _server, ws, ids, ref mut cx) = open_port_sources(app, &[]);
        click(cx, "ports-source");
        let first = cx.debug_bounds("port-source-row-0").unwrap().center();
        cx.simulate_mouse_down(first, gpui::MouseButton::Left, Default::default());
        let registry = ws.read_with(cx, |ws, _| ws.ports.registry.clone());
        let previous = registry.get(ids[0]).unwrap();
        let (_replacement, _, [_session]) =
            crate::app::test_ssh::with_options::<1>(dir.path(), "Ready", |options| {
                options.forwarding_registry = Some((registry.clone(), ids[0]));
            });
        assert!(!registry.get(ids[0]).unwrap().same_instance(&previous));
        ws.update_in(cx, |ws, _, cx| ws.sync_port_panel(None, cx));
        cx.run_until_parked();
        cx.simulate_mouse_up(first, gpui::MouseButton::Left, Default::default());
        cx.run_until_parked();
        cx.update(|window, cx| {
            let panel = ws.read(cx).active_ports(window).unwrap();
            assert_eq!(
                panel.read(cx).selected_source().unwrap().id,
                ids[2],
                "a new SSH controller inherited the previous click"
            );
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn ports_chooser_keeps_the_highlight_when_the_active_connection_closes(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, _server, ws, ids, ref mut cx) = open_port_sources(app, &saved_rules());
        click(cx, "ports-source");
        cx.simulate_keystrokes("home down");
        ws.update_in(cx, |ws, _, cx| {
            ws.ports.registry.remove(ids[2]);
            ws.sync_port_panel(None, cx);
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        cx.update(|window, cx| {
            let panel = ws.read(cx).active_ports(window).unwrap();
            assert_eq!(panel.read(cx).selected_source().unwrap().name, "Beta");
        });
        assert!(cx.debug_bounds("port-edit").is_none());

        click(cx, "ports-source");
        cx.simulate_keystrokes("home");
        ws.update_in(cx, |ws, _, cx| {
            ws.ports.registry.remove(ids[0]);
            ws.sync_port_panel(None, cx);
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(cx.debug_bounds("port-source-row-0").is_some());
        assert!(cx.debug_bounds("port-edit").is_none());
        cx.simulate_keystrokes("home enter");
        cx.run_until_parked();
        assert!(cx.debug_bounds("port-rule-row-0").is_some());
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn ports_enter_needs_a_new_selection_when_the_highlighted_source_is_gone(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, _server, ws, ids, ref mut cx) = open_port_sources(app, &[]);
        click(cx, "ports-source");
        cx.simulate_keystrokes("home");
        ws.update_in(cx, |ws, _, cx| {
            ws.ports.registry.remove(ids[0]);
            ws.sync_port_panel(None, cx);
        });
        cx.run_until_parked();
        crate::app::repeat_key(cx, "down");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("port-source-row-0").is_some(),
            "Enter silently accepted a different source after Alpha disappeared"
        );
        cx.simulate_keystrokes("home enter");
        cx.run_until_parked();
        cx.update(|window, cx| {
            let panel = ws.read(cx).active_ports(window).unwrap();
            assert_eq!(panel.read(cx).selected_source().unwrap().id, ids[1]);
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn ports_open_on_the_active_ssh_and_keep_a_manual_selection(app: &mut gpui::TestAppContext) {
        let (_dir, _server, ws, ids, ref mut cx) = open_port_sources(app, &[]);
        let registry = ws.read_with(cx, |ws, _| ws.ports.registry.clone());
        let assert_source = |cx: &mut gpui::VisualTestContext, expected: &str| {
            cx.update(|window, cx| {
                let panel = ws.read(cx).active_ports(window).unwrap();
                assert_eq!(panel.read(cx).selected_source().unwrap().label(), expected);
            });
        };
        assert_source(cx, "Zulu");
        // While the foreground SSH reconnects, only the background source is available.
        ws.update_in(cx, |ws, window, cx| {
            let alpha = ws
                .port_sources()
                .into_iter()
                .find(|source| source.id == ids[0])
                .unwrap();
            ws.active_ports(window).unwrap().update(cx, |panel, cx| {
                panel.update_connections(&[alpha], None, false, cx);
            });
        });
        cx.run_until_parked();
        assert_source(cx, "Alpha");
        ws.update_in(cx, |ws, _, cx| ws.sync_port_panel(None, cx));
        cx.run_until_parked();
        assert_source(cx, "Zulu");
        let choose_alpha = |cx: &mut gpui::VisualTestContext| {
            let source = cx.debug_bounds("ports-source").unwrap();
            cx.simulate_click(source.center(), Default::default());
            cx.simulate_keystrokes("home enter");
            cx.run_until_parked();
            assert_source(cx, "Alpha");
        };
        choose_alpha(cx);
        ws.update_in(cx, |ws, _, cx| ws.sync_port_panel(None, cx));
        cx.run_until_parked();
        assert_source(cx, "Alpha");
        ws.update_in(cx, |ws, window, cx| {
            ws.close_utility_panel(window, cx);
            ws.open_all_ports(window, cx);
        });
        cx.run_until_parked();
        assert_source(cx, "Zulu");
        choose_alpha(cx);
        registry.remove(ids[0]);
        ws.update_in(cx, |ws, _, cx| ws.sync_port_panel(None, cx));
        cx.run_until_parked();
        assert_source(cx, "Zulu");
    }

    #[test]
    fn editing_manual_rules_does_not_discard_newly_discovered_policies() {
        let previous = ForwardSettings {
            rules: Vec::new(),
            automatic: Default::default(),
        };
        let mut saved = previous.clone();
        saved.rules =
            rustterm::config::ssh::parse_forwards("L 127.0.0.1:3000 target:3000").unwrap();
        let mut runtime = previous.clone();
        runtime.automatic.projects.push("new-project".into());
        let merged = merge_edits(&previous, &saved, runtime);
        assert_eq!(merged.rules, saved.rules);
        assert_eq!(merged.automatic.projects, ["new-project"]);
    }
}
