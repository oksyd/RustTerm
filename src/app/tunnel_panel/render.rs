use super::*;
use crate::app::forms::FocusRow;
use gpui::{Div, FontWeight};

fn forward_route(rule: &PortForward, bound: Option<std::net::SocketAddr>) -> String {
    use rustterm::config::ssh::endpoint;
    let listener = endpoint(
        &rule.bind_host,
        bound.map_or(rule.bind_port, |addr| addr.port()),
    );
    if rule.kind == ForwardKind::Dynamic {
        listener
    } else {
        format!(
            "{listener} → {}",
            endpoint(&rule.destination_host, rule.destination_port)
        )
    }
}

fn qr_image(text: &str) -> Option<Arc<RenderImage>> {
    let qr = qrcodegen::QrCode::encode_text(text, qrcodegen::QrCodeEcc::Medium).ok()?;
    let side = (qr.size() + 8) as u32;
    let buffer = image::RgbaImage::from_fn(side * 5, side * 5, |x, y| {
        let dark = qr.get_module((x / 5) as i32 - 4, (y / 5) as i32 - 4);
        image::Rgba(if dark {
            [0, 0, 0, 255]
        } else {
            [255, 255, 255, 255]
        })
    });
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(buffer)])))
}

impl PortSource {
    fn content(&self) -> Div {
        div()
            .min_w_0()
            .flex_1()
            .line_height(px(16.))
            .child(div().truncate().child(self.name.clone()))
            .when_some(self.detail.as_ref(), |row, detail| {
                row.child(
                    div()
                        .debug_selector(|| "port-source-detail".into())
                        .truncate()
                        .text_size(px(11.))
                        .text_color(rgb(ui::colors().muted))
                        .child(detail.clone()),
                )
            })
    }
}

impl Render for TunnelPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut panel = div()
            .id(ui::press_scope("ports-panel", window, cx))
            .debug_selector(|| "ports-panel".into())
            .track_focus(&self.focus)
            .size_full()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .text_size(px(12.))
            .text_color(rgb(ui::colors().text))
            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                if this.list_key(event, window, cx) {
                    window.prevent_default();
                    cx.stop_propagation();
                    return;
                }
                if event.keystroke.key != "escape"
                    || this.state.is_locked()
                    || this.has_pending_input(cx)
                {
                    return;
                }
                if ui::popup::command_key(event).is_none() {
                    cx.stop_propagation();
                    return;
                }
                if let Some(editor) = &this.editor {
                    editor.update(cx, |editor, cx| editor.cancel(window, cx));
                } else if this.picker.is_some() {
                    this.toggle_picker(window, cx);
                } else if this.detail.take().is_some() || this.expanded.take().is_some() {
                    this.focus_rules(window, cx);
                    cx.notify();
                } else {
                    return;
                }
                cx.stop_propagation();
            }));
        if let Some(source) = self.selected_source() {
            let can_choose =
                self.picker.is_some() || (self.connections.len() > 1 && self.editor.is_none());
            panel = panel.child(
                ui::dock_toolbar().child(
                    div()
                        .id("ports-source")
                        .debug_selector(|| "ports-source".into())
                        .h(px(if source.detail.is_some() { 36. } else { 30. }))
                        .px_2()
                        .min_w_0()
                        .flex_1()
                        .flex()
                        .items_center()
                        .gap_2()
                        .rounded(px(4.))
                        .child(ui::icon(ui::Icon::Ssh))
                        .child(source.content())
                        .tooltip(ui::hint(format!(
                            "{}\n{}",
                            source.label(),
                            tr(key::PORTS_BACKGROUND)
                        )))
                        .when(can_choose, |d| {
                            d.bg(rgb(ui::colors().input))
                                .tab_index(0)
                                .cursor_pointer()
                                .hover(|s| s.bg(rgb(ui::colors().hover)))
                                .focus(|s| s.bg(rgb(ui::colors().selected)))
                                .child(ui::icon(if self.picker.is_some() {
                                    ui::Icon::ChevronUp
                                } else {
                                    ui::Icon::ChevronDown
                                }))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    if !this.state.is_locked() {
                                        this.toggle_picker(window, cx);
                                    }
                                }))
                        }),
                ),
            );
        }
        if self.connections.is_empty() {
            if self.editor.is_none() {
                return panel.child(ui::empty_state(ui::Icon::Link, tr(key::WORKSPACE_NO_PORTS)));
            }
            panel = panel.child(ui::feedback(tr(key::PORTS_SOURCE_UNAVAILABLE), true));
        } else if self.picker.is_none()
            && let Some(error) = &self.error
        {
            panel = panel
                .child(ui::feedback(error.clone(), true).debug_selector(|| "port-error".into()));
        }
        if let Some(editor) = &self.editor {
            return panel.child(editor.clone());
        }
        let revision = self.source_revision;
        let scroll = self.list_scroll();
        let (selected, _) = self.list_position();
        let mut list = div()
            .when_some(selected, |list, index| {
                // Both lists start with a section heading.
                ui::keep_selection_visible(list, scroll, index + 1, cx)
            })
            .id(if self.picker.is_some() {
                ("port-sources", revision)
            } else {
                ("port-rules", revision)
            })
            .flex_1()
            .min_h_0()
            .min_w_0()
            .overflow_y_scroll()
            // Source rows and rule actions share this space. A second press
            // must not focus or activate the control that just appeared.
            .capture_any_mouse_down(|event, window, cx| {
                if event.button == gpui::MouseButton::Left && event.click_count > 1 {
                    window.prevent_default();
                    cx.stop_propagation();
                }
            })
            .track_focus(&self.list_focus);
        if let Some(picker) = &self.picker {
            list = list
                .child(ui::dock_section(
                    tr(key::PORTS_CONNECTION),
                    self.connections.len(),
                ))
                .children(self.connections.iter().enumerate().map(|(index, source)| {
                    ui::popup::row(
                        ("ports-connection", index),
                        true,
                        picker.cursor == Some(index) && self.list_focus.is_focused(window),
                    )
                    .debug_selector(move || format!("port-source-row-{index}"))
                    .when(source.detail.is_some(), |row| row.h(px(42.)))
                    .tooltip(ui::hint(source.label()))
                    .child(source.content())
                    .when(self.selected_connection == index, |d| {
                        d.child(ui::icon(ui::Icon::Check))
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if this.picker.is_some()
                            && !this.state.is_locked()
                            && this.source_revision == revision
                        {
                            this.choose_source(index, window, cx);
                        }
                    }))
                }));
        } else {
            list = list
                .child(
                    ui::dock_section(tr(key::PORTS_RULES), self.statuses.len())
                        .child(
                            ui::icon_button("ports-add", ui::Icon::Plus, key::PORTS_ADD)
                                .debug_selector(|| "ports-add".into())
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.edit(None, None, window, cx)
                                })),
                        )
                        .map(|row| self.focus_row("ports-rules-heading", row)),
                )
                .when(self.statuses.is_empty(), |d| {
                    d.child(ui::empty_state(ui::Icon::Link, tr(key::PORTS_EMPTY)))
                })
                .children(
                    self.statuses
                        .iter()
                        .enumerate()
                        .map(|(index, status)| self.rule_row(index, status, window, cx)),
                )
                .child(self.services(cx));
            for error in [&self.discovery.error, &self.discovery.docker_error]
                .into_iter()
                .flatten()
            {
                list = list.child(ui::feedback(error.clone(), true));
            }
        }
        panel.child(ui::scrollable(list, Some(scroll.clone())))
    }
}

impl TunnelPanel {
    fn focus_row(&self, id: impl Into<gpui::ElementId>, row: impl IntoElement) -> FocusRow {
        FocusRow::new(id, row, self.rules_scroll.clone())
    }

    fn rule_row(
        &self,
        index: usize,
        status: &ForwardStatus,
        window: &Window,
        cx: &Context<Self>,
    ) -> gpui::Stateful<Div> {
        let (state, color) = match &status.state {
            ForwardState::Starting => (key::CONNECTIONS_STARTING, ui::colors().muted),
            ForwardState::Running => (key::PORTS_LISTENING, ui::colors().success),
            ForwardState::Stopping => (key::CONNECTIONS_STOPPING, ui::colors().muted),
            ForwardState::Stopped => (key::COMMON_STOPPED, ui::colors().muted),
            ForwardState::Waiting => (key::PORTS_WAITING, ui::colors().warning),
            ForwardState::Failed(_) => (key::PORTS_FAILED, ui::colors().danger),
        };
        let kind = match status.rule.kind {
            ForwardKind::Local => key::PORTS_LOCAL,
            ForwardKind::Remote => key::PORTS_REMOTE,
            ForwardKind::Dynamic => key::PORTS_DYNAMIC,
        };
        let name = if status.rule.name.is_empty() {
            tr(kind)
        } else {
            &status.rule.name
        };
        let route = forward_route(&status.rule, status.local_address);
        let description = format!("{} · {route}", tr(kind));
        let id = status.rule.id;
        let expanded = self.expanded == Some(id);
        div()
            .id(id)
            .min_w_0()
            .border_b_1()
            .border_color(rgb(ui::colors().border))
            .child(
                div()
                    .id("port-rule")
                    .debug_selector(move || format!("port-rule-row-{index}"))
                    .min_w_0()
                    .px_3()
                    .py_2()
                    .flex()
                    .items_center()
                    .gap_2()
                    .cursor_pointer()
                    .when(
                        expanded
                            || self.rule_cursor == Some(id) && self.list_focus.is_focused(window),
                        |d| d.bg(rgb(ui::colors().selected)),
                    )
                    .hover(|s| s.bg(rgb(ui::colors().hover)))
                    .child(
                        ui::icon(if expanded {
                            ui::Icon::ChevronDown
                        } else {
                            ui::Icon::ChevronRight
                        })
                        .size(px(12.)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .truncate()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(name.to_owned()),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(11.))
                                    .text_color(rgb(ui::colors().muted))
                                    .child(if status.rule.name.is_empty() {
                                        route
                                    } else {
                                        description.clone()
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(11.))
                            .text_color(rgb(color))
                            .child(tr(state)),
                    )
                    .tooltip(move |_, cx| cx.new(|_| ui::Tooltip(description.clone())).into())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.toggle_rule_details(id, window, cx)
                    })),
            )
            .when(expanded, |row| {
                if self.pending_removal() == Some(&status.rule) {
                    return row.child(
                        self.focus_row("port-removal", self.removal_confirmation(status, cx)),
                    );
                }
                let mut row = row;
                if let Some((url, _, _)) = address(status) {
                    row = row.child(
                        div()
                            .px_3()
                            .py_1()
                            .text_color(rgb(ui::colors().muted))
                            .child(url.clone()),
                    );
                    if let Some(RuleDetail::Qr(shown, image)) = &self.detail
                        && shown == &url
                    {
                        row = row.child(
                            div()
                                .px_3()
                                .py_2()
                                .child(img(image.clone()).size(px(image.size(0).width.0 as f32)))
                                .child(div().text_size(px(11.)).child(tr(key::PORTS_QR_HINT))),
                        );
                    }
                }
                row.child(self.focus_row("port-rule-actions", self.rule_actions(status, cx)))
            })
            .when_some(status.target_error.as_ref(), |d, error| {
                d.child(ui::feedback(
                    format!("{}: {error}", tr(key::PORTS_TARGET_UNAVAILABLE)),
                    true,
                ))
            })
            .when_some(
                if let ForwardState::Failed(e) = &status.state {
                    Some(e)
                } else {
                    None
                },
                |d, error| d.child(ui::feedback(error.clone(), true)),
            )
    }

    fn removal_confirmation(&self, status: &ForwardStatus, cx: &Context<Self>) -> Div {
        let route = forward_route(&status.rule, status.local_address);
        div()
            .min_w_0()
            .px_3()
            .py_2()
            .child(tr(key::PORTS_REMOVE_CONFIRM))
            .child(
                div()
                    .id("port-remove-route")
                    .truncate()
                    .text_size(px(11.))
                    .text_color(rgb(ui::colors().muted))
                    .tooltip(ui::hint(route.clone()))
                    .child(route),
            )
            .child(
                div()
                    .mt_1()
                    .flex()
                    .flex_wrap()
                    .justify_end()
                    .gap_1()
                    .child(
                        ui::text_button(
                            "port-remove-confirm",
                            key::PORTS_REMOVE,
                            ui::ButtonStyle::Danger,
                        )
                        .debug_selector(|| "port-remove-confirm".into())
                        .on_click(
                            cx.listener(|this, _, window, cx| {
                                this.finish_removal(true, window, cx)
                            }),
                        ),
                    )
                    .child(
                        ui::text_button(
                            "port-remove-cancel",
                            key::COMMON_CANCEL,
                            ui::ButtonStyle::Neutral,
                        )
                        .on_click(
                            cx.listener(|this, _, window, cx| {
                                this.finish_removal(false, window, cx)
                            }),
                        ),
                    ),
            )
    }

    fn rule_actions(&self, status: &ForwardStatus, cx: &Context<Self>) -> impl IntoElement {
        let id = status.rule.id;
        let toggle = status.clone();
        let edit = status.clone();
        let mut actions = div()
            .id(("port-actions", self.actions_revision))
            .flex()
            .flex_wrap()
            .items_center()
            .px_3()
            .pb_1()
            .gap_1()
            .child(
                ui::icon_button(
                    "port-toggle",
                    if status.enabled {
                        ui::Icon::Stop
                    } else {
                        ui::Icon::Resume
                    },
                    if status.enabled {
                        key::PORTS_STOP
                    } else {
                        key::PORTS_START
                    },
                )
                .debug_selector(|| "port-toggle".into())
                .on_click(cx.listener(move |this, _, _, cx| this.toggle(&toggle, cx))),
            )
            .child(
                ui::icon_button("port-edit", ui::Icon::Edit, key::PORTS_EDIT)
                    .debug_selector(|| "port-edit".into())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let service = edit
                            .service
                            .as_ref()
                            .and_then(|id| {
                                this.discovery.services.iter().find(|s| &s.identity == id)
                            })
                            .cloned()
                            .or_else(|| {
                                edit.service.clone().map(|identity| DiscoveredService {
                                    identity,
                                    name: edit.rule.name.clone(),
                                    project: None,
                                    host: edit.rule.destination_host.clone(),
                                    port: edit.rule.destination_port,
                                    owned: false,
                                    published: edit.available,
                                })
                            });
                        if edit.service.is_none() || service.is_some() {
                            this.edit(Some(edit.rule.clone()), service, window, cx);
                        }
                    })),
            );
        if matches!(status.state, ForwardState::Failed(_)) {
            actions = actions.child(
                ui::icon_button("port-retry", ui::Icon::Refresh, key::PORTS_RETRY).on_click(
                    cx.listener(move |this, _, _, cx| {
                        if !this.state.is_locked() {
                            this.error =
                                this.controller.retry_rule(id).err().map(|e| e.to_string());
                            cx.notify();
                        }
                    }),
                ),
            );
        }
        if let Some((url, browser, lan)) = address(status) {
            actions = actions.child(
                ui::icon_button("port-copy", ui::Icon::Copy, key::PORTS_COPY)
                    .on_click(cx.listener(move |this, _, _, cx| this.copy_listener(id, cx))),
            );
            if browser {
                let open = url.clone();
                actions = actions.child(
                    ui::icon_button("port-open", ui::Icon::Link, key::PORTS_OPEN).on_click(
                        cx.listener(move |this, _, _, cx| {
                            if !this.state.is_locked() {
                                cx.open_url(&open);
                            }
                        }),
                    ),
                );
            }
            if browser && lan {
                actions = actions.child(
                    ui::text_button("port-qr", key::PORTS_QR, ui::ButtonStyle::Neutral).on_click(
                        cx.listener(move |this, _, _, cx| {
                            if !this.state.is_locked() {
                                this.detail = if this.detail.is_some() {
                                    None
                                } else {
                                    qr_image(&url).map(|image| RuleDetail::Qr(url.clone(), image))
                                };
                                cx.notify();
                            }
                        }),
                    ),
                );
            }
        }
        if status.service.is_none() {
            let remove = status.rule.clone();
            actions = actions.child(div().flex_1()).child(
                ui::icon_button("port-remove", ui::Icon::Trash, key::PORTS_REMOVE)
                    .debug_selector(|| "port-remove".into())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.request_removal(&remove, window, cx)
                    })),
            );
        }
        actions
    }

    fn services(&self, cx: &Context<Self>) -> Div {
        let available = |service: &DiscoveredService| {
            !self.statuses.iter().any(|status| {
                status.service.as_ref() == Some(&service.identity)
                    || status.rule.kind == ForwardKind::Local
                        && status.rule.destination_host == service.host
                        && status.rule.destination_port == service.port
            })
        };
        let count = self
            .discovery
            .services
            .iter()
            .filter(|s| available(s))
            .count();
        let allowed = self.controller.protection().allows_enhancements();
        let mut body = div().min_w_0().child(
            ui::dock_section(tr(key::PORTS_CANDIDATES), count)
                .child(
                    ui::icon_button_with_reason(
                        "ports-discover",
                        ui::Icon::Refresh,
                        key::PORTS_REFRESH,
                        (!allowed)
                            .then_some(key::CONNECTIONS_PRODUCTION_PORTS_DISABLED)
                            .or(self.discovery.scanning.then_some(key::PORTS_DISCOVERY_BUSY)),
                    )
                    .debug_selector(|| "ports-discover".into())
                    .on_click(cx.listener(|this, _, _, cx| {
                        if !this.state.is_locked() {
                            this.error = this.controller.refresh().err().map(|e| e.to_string());
                            cx.notify();
                        }
                    })),
                )
                .map(|row| self.focus_row("ports-discovery-heading", row)),
        );
        if !allowed {
            return body.child(ui::feedback(
                tr(key::CONNECTIONS_PRODUCTION_PORTS_DISABLED),
                false,
            ));
        }
        let automatic = self.settings.automatic.enabled;
        body = body.child(
            ui::toggle_row("ports-auto", tr(key::PORTS_AUTO), None::<String>, automatic)
                .id(("ports-auto", self.automatic_revision))
                .mx_3()
                .min_h(px(38.))
                .py_1()
                .tooltip(|_, cx| {
                    cx.new(|_| {
                        ui::Tooltip(format!(
                            "{} {}",
                            tr(key::PORTS_AUTO_HINT),
                            tr(key::PORTS_LOCAL_DEFAULT)
                        ))
                    })
                    .into()
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    let mut settings = this.controller.settings();
                    settings.automatic.enabled = !automatic;
                    this.apply(settings, cx);
                }))
                .map(|row| self.focus_row("ports-auto-row", row)),
        );
        let mut last_project = None;
        for (index, service) in self.discovery.services.iter().enumerate() {
            if service.project.as_ref() != last_project {
                last_project = service.project.as_ref();
                if let Some(project) = last_project {
                    let project = project.clone();
                    let enabled = self.settings.automatic.projects.contains(&project);
                    body = body.child(
                        div()
                            .px_3()
                            .pt_2()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(ui::icon(ui::Icon::Folder).size(px(13.)))
                            .child(
                                div()
                                    .id(("project-name", index))
                                    .min_w_0()
                                    .flex_1()
                                    .truncate()
                                    .tooltip(ui::hint(project.clone()))
                                    .child(project.clone()),
                            )
                            .child(
                                ui::icon_button(
                                    format!("port-project-{enabled}-{project}"),
                                    if enabled {
                                        ui::Icon::Stop
                                    } else {
                                        ui::Icon::Resume
                                    },
                                    if enabled {
                                        key::PORTS_PROJECT_STOP
                                    } else {
                                        key::PORTS_PROJECT_AUTO
                                    },
                                )
                                .debug_selector(move || format!("port-project-{index}"))
                                .on_click(cx.listener(
                                    move |this, _, _, cx| this.project(&project, !enabled, cx),
                                )),
                            )
                            .map(|row| self.focus_row(("port-project-row", index), row)),
                    );
                }
            }
            if !available(service) {
                continue;
            }
            let start = service.clone();
            body = body.child(
                div()
                    .px_3()
                    .py_1()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .id(("service-summary", index))
                            .tooltip(ui::hint(format!(
                                "{}\n{}",
                                service.name,
                                rustterm::config::ssh::endpoint(&service.host, service.port)
                            )))
                            .child(div().truncate().child(service.name.clone()))
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(rgb(ui::colors().muted))
                                    .child(rustterm::config::ssh::endpoint(
                                        &service.host,
                                        service.port,
                                    )),
                            ),
                    )
                    .child(if service.published {
                        // A refresh can replace the service or remap its published port.
                        ui::icon_button(
                            format!("{}@{}:{}", service.key(), service.host, service.port),
                            ui::Icon::Plus,
                            key::PORTS_START,
                        )
                        .debug_selector(move || format!("port-discovered-{index}"))
                        .on_click(cx.listener(move |this, _, _, cx| this.forward(&start, cx)))
                        .into_any_element()
                    } else {
                        div()
                            .text_size(px(11.))
                            .text_color(rgb(ui::colors().muted))
                            .child(tr(key::PORTS_UNPUBLISHED))
                            .into_any_element()
                    })
                    .map(|row| self.focus_row(("port-service-row", index), row)),
            );
        }
        body
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use rustterm::config::ssh::parse_forwards;

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn new_connection_keeps_the_highlighted_source_in_view(app: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let paths = rustterm::config::AppPaths::discover(Some(dir.path().into())).unwrap();
        let (_server, _, sessions) = crate::app::test_ssh::with_output::<3>(dir.path(), "Ready");
        let mut sources: Vec<_> = sessions
            .iter()
            .zip(["Alpha", "Beta", "Zulu"])
            .map(|(session, name)| PortSource {
                id: Uuid::new_v4(),
                name: name.into(),
                detail: None,
                controller: session.forwarding().unwrap(),
            })
            .collect();
        let (panel, ref mut cx) = crate::app::test_window(app, |window, cx| {
            window.activate_window();
            TunnelPanel::new(
                sources[1..].to_vec(),
                sources[1].controller.clone(),
                WindowState::new(window, &paths),
                cx,
            )
        });
        cx.simulate_resize(gpui::size(px(340.), px(140.)));
        cx.run_until_parked();
        let source = cx.debug_bounds("ports-source").unwrap();
        cx.simulate_click(source.center(), Default::default());
        cx.simulate_keystrokes("down");
        cx.run_until_parked();
        let bottom = cx.debug_bounds("ports-panel").unwrap().bottom();
        assert!(cx.debug_bounds("port-source-row-1").unwrap().bottom() <= bottom);

        panel.update(cx, |panel, cx| {
            panel.update_connections(&sources, None, false, cx)
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("port-source-row-2").unwrap().bottom() <= bottom);
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        panel.read_with(cx, |panel, _| {
            assert_eq!(panel.selected_source().unwrap().name, "Zulu");
        });

        cx.simulate_click(source.center(), Default::default());
        cx.run_until_parked();
        let middle = cx.debug_bounds("port-source-row-1").unwrap().center();
        cx.simulate_event(gpui::ScrollEvent {
            position: middle,
            delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(250.))),
            ..Default::default()
        });
        cx.run_until_parked();
        let zulu = cx.debug_bounds("port-source-row-2").unwrap();
        assert!(zulu.bottom() > bottom);
        sources[0].name = "Alpha 2".into();
        panel.update(cx, |panel, cx| {
            panel.update_connections(&sources, None, false, cx)
        });
        cx.run_until_parked();
        assert_eq!(cx.debug_bounds("port-source-row-2"), Some(zulu));
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn copy_in_collapsed_rules_uses_the_selected_listener(app: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let paths = rustterm::config::AppPaths::discover(Some(dir.path().into())).unwrap();
        let (_server, _, [session]) =
            crate::app::test_ssh::with_options(dir.path(), "Ready", |options| {
                options.forwards = parse_forwards(
                    "D 127.0.0.1:1080; L 127.0.0.1:8080 web:80; D 127.0.0.1:1082; D 127.0.0.1:1083",
                )
                .unwrap();
                for rule in &mut options.forwards {
                    rule.enabled = false;
                }
                options.forwards[1].protocol = ForwardProtocol::Http;
            });
        let controller = session.forwarding().unwrap();
        let (_panel, ref mut cx) = crate::app::test_window(app, |window, cx| {
            window.activate_window();
            let mut panel = TunnelPanel::new(
                vec![PortSource {
                    id: Uuid::new_v4(),
                    name: "Dev".into(),
                    detail: None,
                    controller: controller.clone(),
                }],
                controller,
                WindowState::new(window, &paths),
                cx,
            );
            let listener = &mut panel.statuses[1];
            listener.enabled = true;
            listener.state = ForwardState::Running;
            listener.local_address = Some("127.0.0.1:8081".parse().unwrap());
            panel.list_focus.focus(window, cx);
            panel
        });
        assert!(cx.debug_bounds("port-rule-row-1").is_some());
        cx.simulate_resize(gpui::size(px(340.), px(170.)));
        for shortcut in ["ctrl-c", "ctrl-insert"] {
            cx.update(|_, cx| cx.write_to_clipboard(ClipboardItem::new_string("old".into())));
            cx.simulate_keystrokes("home down");
            cx.run_until_parked();
            let row = cx.debug_bounds("port-rule-row-1").unwrap();
            cx.simulate_event(gpui::ScrollEvent {
                position: row.center(),
                delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(-250.))),
                ..Default::default()
            });
            cx.run_until_parked();
            let top = cx.debug_bounds("ports-source").unwrap().bottom();
            assert!(cx.debug_bounds("port-rule-row-1").unwrap().bottom() < top);
            cx.simulate_keystrokes(shortcut);
            cx.run_until_parked();
            assert!(cx.debug_bounds("port-rule-row-1").unwrap().top() >= top);
            assert!(cx.debug_bounds("port-edit").is_none());
            assert_eq!(
                cx.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()))
                    .as_deref(),
                Some("http://127.0.0.1:8081")
            );
            cx.simulate_keystrokes("home ctrl-c");
            assert_eq!(
                cx.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()))
                    .as_deref(),
                Some("http://127.0.0.1:8081")
            );
        }
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn discovery_refresh_cannot_retarget_a_forwarding_gesture(app: &mut gpui::TestAppContext) {
        use rustterm::config::{AppPaths, ssh::ServiceIdentity};
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::discover(Some(dir.path().into())).unwrap();
        let (_server, _, [session]) =
            crate::app::test_ssh::with_options(dir.path(), "Ready", |options| {
                options.auto_forward.enabled = true;
            });
        let controller = session.forwarding().unwrap();
        let (panel, ref mut cx) = crate::app::test_window(app, |window, cx| {
            window.activate_window();
            let source = PortSource {
                id: Uuid::new_v4(),
                name: "Dev".into(),
                detail: None,
                controller: controller.clone(),
            };
            TunnelPanel::new(
                vec![source],
                controller.clone(),
                WindowState::new(window, &paths),
                cx,
            )
        });
        let refresh = |cx: &mut gpui::VisualTestContext, project: &str| {
            panel.update(cx, |panel, cx| {
                panel.discovery.services = vec![DiscoveredService {
                    identity: ServiceIdentity::Compose {
                        project: project.into(),
                        service: "web".into(),
                        replica: "1".into(),
                        port: 80,
                    },
                    name: "web".into(),
                    project: Some(project.into()),
                    host: "127.0.0.1".into(),
                    port: 8080,
                    owned: true,
                    published: true,
                }];
                cx.notify();
            });
            cx.run_until_parked();
        };
        for selector in ["port-discovered-0", "port-project-0"] {
            refresh(cx, "one");
            let before = controller.settings();
            let point = cx.debug_bounds(selector).unwrap().center();
            cx.simulate_mouse_down(point, gpui::MouseButton::Left, Default::default());
            refresh(cx, "two");
            assert!(cx.debug_bounds(selector).unwrap().contains(&point));
            cx.simulate_mouse_up(point, gpui::MouseButton::Left, Default::default());
            cx.run_until_parked();
            assert_eq!(
                controller.settings(),
                before,
                "{selector} acted on a replacement"
            );
            cx.simulate_click(point, Default::default());
            cx.run_until_parked();
            assert_ne!(
                controller.settings(),
                before,
                "{selector} ignored a fresh click"
            );
            let after = controller.settings();
            refresh(cx, "one");
            assert!(cx.debug_bounds(selector).unwrap().contains(&point));
            crate::app::second_click(cx, point);
            assert_eq!(
                controller.settings(),
                after,
                "{selector} also enabled the replacement on double click"
            );
        }
    }

    #[test]
    fn rule_rows_show_the_actual_listener_and_only_real_destinations() {
        let rules = parse_forwards("L 127.0.0.1:8080 [::1]:80; D [::1]:1080").unwrap();
        assert_eq!(
            forward_route(&rules[0], Some("127.0.0.1:8081".parse().unwrap())),
            "127.0.0.1:8081 → [::1]:80"
        );
        assert_eq!(forward_route(&rules[1], None), "[::1]:1080");
    }
}
