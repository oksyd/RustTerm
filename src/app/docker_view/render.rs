use super::*;
use crate::app::ui::{self, ButtonStyle, Icon};
use gpui::{AnyElement, ClipboardItem, Div, MouseButton, Render, div, px, rgb, uniform_list};
impl Render for DockerView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let unavailable = self.action_blocker(cx);
        let mut body = div()
            .id("docker-workspace")
            .size_full()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .bg(rgb(ui::colors().surface))
            .text_color(rgb(ui::colors().text))
            .text_size(px(12.))
            .track_focus(&self.focus)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    if !window.default_prevented() {
                        this.focus_handle().focus(window);
                    }
                    cx.stop_propagation();
                }),
            )
            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                if this.list_key(event, window, cx) {
                    window.prevent_default();
                    cx.stop_propagation();
                    return;
                }
                if event.keystroke.key == "escape" && this.interactive(cx) {
                    if this.show_socket {
                        this.show_socket = false;
                        this.focus_handle().focus(window);
                        cx.notify();
                    } else if this.selected.is_some() {
                        this.select(None, cx);
                        this.focus_handle().focus(window);
                    } else {
                        cx.emit(DockerEvent::Close);
                    }
                    cx.stop_propagation();
                }
            }))
            .child(
                ui::dock_toolbar()
                    .when(self.selected.is_none(), |bar| {
                        bar.child(div().flex_1().min_w_0().child(self.search.clone()))
                    })
                    .when(self.selected.is_some(), |bar| {
                        let name = self.selected_name();
                        bar.child(
                            ui::icon_button("docker-back", Icon::ChevronLeft, key::DOCKER_BACK)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.select(None, cx);
                                    this.focus_handle().focus(window);
                                })),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .id("docker-selected-name")
                                .tooltip(ui::hint(name.clone()))
                                .child(name),
                        )
                    })
                    .child(
                        ui::icon_button_with_reason(
                            "docker-refresh",
                            Icon::Refresh,
                            key::DOCKER_REFRESH,
                            unavailable.or(self.request.is_some().then_some(key::DOCKER_BUSY)),
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
                    )
                    .child(
                        ui::icon_button_with_reason(
                            "docker-socket-toggle",
                            Icon::Settings,
                            key::DOCKER_SOCKET,
                            unavailable,
                        )
                        .when(self.show_socket, |d| d.bg(rgb(ui::colors().selected)))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.show_socket = !this.show_socket;
                            if this.show_socket {
                                this.socket.read(cx).focus(window);
                            } else {
                                this.focus_handle().focus(window);
                            }
                            cx.notify();
                        })),
                    ),
            );
        if self.show_socket {
            body = body.child(
                div()
                    .px_3()
                    .pb_3()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(tr(key::DOCKER_SOCKET))
                    .child(self.socket.clone())
                    .child(muted(tr(key::DOCKER_SOCKET_HINT)))
                    .child(
                        ui::text_button_with_reason(
                            "docker-connect",
                            key::DOCKER_APPLY,
                            ButtonStyle::Primary,
                            unavailable,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.connect(cx))),
                    ),
            );
        }
        if let Some(error) = &self.error {
            body = body.child(
                ui::feedback(error.clone(), true)
                    .id("docker-error")
                    .max_h(px(110.))
                    .overflow_y_scroll()
                    .map(|d| ui::scrollable(d, None)),
            );
        }
        if let Some(notice) = self.notice {
            body = body.child(
                div()
                    .px_3()
                    .py_1()
                    .text_color(rgb(ui::colors().success))
                    .child(tr(notice)),
            );
        }
        if self.selected.is_some() {
            body = body.child(self.container(cx));
        } else {
            body = body.child(self.container_list(cx));
        }
        body
    }
}
impl DockerView {
    fn action_blocker(&self, cx: &gpui::App) -> Option<&'static str> {
        (!self.interactive(cx))
            .then_some(key::COMMON_FINISH_THE_CURRENT_INPUT_OR_DIALOG_FIRST)
            .or(self.action_task.is_some().then_some(key::DOCKER_BUSY))
    }

    fn list_key(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.selected.is_some()
            || !self.list_focus.is_focused(window)
            || !self.interactive(cx)
            || event.keystroke.modifiers.modified()
        {
            return false;
        }
        let key = event.keystroke.key.as_str();
        if matches!(key, "enter" | "return") {
            if !event.is_held
                && let Some(id) = self.list_cursor.clone()
            {
                self.select(Some(id), cx);
                self.focus_handle().focus(window);
            }
            return true;
        }
        let items: Vec<_> = self.container_items().collect();
        let current = items
            .iter()
            .position(|(_, id)| Some(*id) == self.list_cursor.as_deref());
        let page = (f32::from(self.list_scroll.viewport_bounds().size.height) / 48.) as usize;
        let Some(index) = ui::list_destination(key, current, items.len(), page) else {
            return false;
        };
        let (row, id) = items[index];
        self.list_cursor = Some(id.to_owned());
        self.list_scroll.scroll_to_reveal_item(row);
        cx.notify();
        true
    }

    fn container_list(&self, cx: &mut Context<Self>) -> AnyElement {
        let running = self.containers.iter().filter(|c| c.running()).count();
        let mut body = div()
            .id("docker-list")
            .track_focus(&self.list_focus)
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .min_w_0();
        if self.rows.is_empty() {
            body = body.child(
                ui::empty_state(
                    Icon::Container,
                    tr(empty_list_message(
                        self.request.is_some(),
                        self.failed,
                        !self.containers.is_empty(),
                    )),
                )
                .flex_1()
                .when(self.failed, |d| {
                    d.child(muted(tr(key::DOCKER_CONNECTING_HELP)))
                }),
            );
        } else {
            body = body.child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .pr(px(ui::SCROLLBAR_WIDTH))
                    .child(
                        gpui::list(
                            self.list_scroll.clone(),
                            cx.processor(|this, index: usize, window, cx| {
                                this.container_row(index, window, cx)
                            }),
                        )
                        .size_full(),
                    )
                    .child(ui::list_scrollbar(
                        "docker-list-scroll",
                        self.list_scroll.clone(),
                    )),
            );
        }
        body.child(
            ui::dock_footer()
                .child(div().flex_1().min_w_0().truncate().child(rustterm::trf!(
                    key::DOCKER_COUNT,
                    running = running,
                    total = self.containers.len()
                )))
                .when_some(self.version.as_ref(), |d, v| {
                    d.child(muted(format!("Docker {} · API {}", v.version, v.api)))
                }),
        )
        .into_any_element()
    }
    fn container_row(&self, index: usize, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        match &self.rows[index] {
            ListRow::Project(project, count) => ui::dock_section(
                if project.is_empty() {
                    tr(key::DOCKER_UNASSIGNED).to_owned()
                } else {
                    project.clone()
                },
                *count,
            )
            .into_any_element(),
            ListRow::Container(item) => {
                let container = &self.containers[*item];
                let id = container.id.clone();

                let detail = format!(
                    "{}\n{}\n{}",
                    container.image,
                    container.status,
                    container.ports()
                );
                div()
                    .id(("docker-container", index))
                    .w_full()
                    .min_w_0()
                    .h(px(48.))
                    .px_3()
                    .flex()
                    .items_center()
                    .gap_2()
                    .cursor_pointer()
                    .when(
                        self.list_focus.is_focused(window)
                            && self.list_cursor.as_ref() == Some(&id),
                        |d| d.bg(rgb(ui::colors().selected)),
                    )
                    .hover(|d| d.bg(rgb(ui::colors().hover)))
                    .child(
                        ui::icon(Icon::Container)
                            .size(px(16.))
                            .text_color(rgb(ui::colors().muted)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .truncate()
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .child(container.name().to_owned()),
                            )
                            .child(muted(container.image.clone()).truncate()),
                    )
                    .child(
                        muted(container.state.clone()).text_color(rgb(if container.running() {
                            ui::colors().success
                        } else {
                            ui::colors().muted
                        })),
                    )
                    .child(ui::icon(Icon::ChevronRight).size(px(11.)))
                    .tooltip(move |_, cx| cx.new(|_| ui::Tooltip(detail.clone())).into())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.select(Some(id.clone()), cx);
                        this.focus_handle().focus(window);
                    }))
                    .into_any_element()
            }
        }
    }
    fn selected_name(&self) -> String {
        self.details
            .as_ref()
            .map(|d| d.name.trim_start_matches('/').to_owned())
            .or_else(|| {
                self.containers
                    .iter()
                    .find(|c| Some(&c.id) == self.selected.as_ref())
                    .map(|c| c.name().to_owned())
            })
            .unwrap_or_default()
    }
    fn container(&self, cx: &mut Context<Self>) -> AnyElement {
        let unavailable = self.action_blocker(cx);
        let enabled = unavailable.is_none();
        let running = self.details.as_ref().is_some_and(|d| d.state.running);
        let tabs = div()
            .min_w_0()
            .flex_shrink_0()
            .px_3()
            .flex()
            .items_center()
            .gap_1()
            .border_b_1()
            .border_color(rgb(ui::colors().border))
            .children(
                [
                    (Page::Details, key::DOCKER_OVERVIEW),
                    (Page::Logs, key::DOCKER_LOGS),
                    (Page::Stats, key::DOCKER_STATS),
                ]
                .into_iter()
                .enumerate()
                .map(|(i, (page, label))| {
                    let selected = self.page == page;
                    div()
                        .id(("docker-page", i))
                        .h(px(32.))
                        .px_2()
                        .flex()
                        .items_center()
                        .tab_index(0)
                        .border_b_2()
                        .border_color(if selected {
                            rgb(ui::colors().accent).into()
                        } else {
                            gpui::transparent_black()
                        })
                        .text_color(rgb(if selected {
                            ui::colors().text
                        } else {
                            ui::colors().muted
                        }))
                        .tab_stop(enabled)
                        .child(tr(label))
                        .when(enabled, |tab| {
                            tab.cursor_pointer()
                                .hover(|s| s.bg(rgb(ui::colors().hover)))
                                .focus(|s| s.bg(rgb(ui::colors().selected)))
                                .on_click(cx.listener(move |this, _, _, cx| this.page(page, cx)))
                        })
                        .when_some(unavailable, |tab, reason| {
                            tab.opacity(0.5).tooltip(ui::hint(tr(reason)))
                        })
                }),
            );
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .child(tabs)
            .child(match self.page {
                Page::Details => self.details(cx),
                Page::Logs => self.log_view(cx),
                Page::Stats => self.statistics(),
            })
            .when(running, |pane| {
                pane.child(
                    ui::dock_toolbar()
                        .border_t_1()
                        .border_color(rgb(ui::colors().border))
                        .child(muted(tr(key::DOCKER_SHELL)))
                        .children([Shell::Sh, Shell::Bash].into_iter().enumerate().map(
                            |(i, shell)| {
                                ui::choice_button(
                                    ("docker-shell", i),
                                    shell.path(),
                                    self.shell == shell,
                                    enabled,
                                )
                                .when_some(unavailable, |button, reason| {
                                    button.tooltip(ui::hint(tr(reason)))
                                })
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        if this.interactive(cx) {
                                            this.shell = shell;
                                            cx.notify();
                                        }
                                    },
                                ))
                            },
                        ))
                        .child(div().flex_1())
                        .child(
                            ui::text_button_with_reason(
                                "docker-console",
                                key::DOCKER_CONSOLE,
                                ButtonStyle::Neutral,
                                unavailable,
                            )
                            .on_click(cx.listener(|this, _, _, cx| this.console(cx))),
                        ),
                )
            })
            .into_any_element()
    }
    fn details(&self, cx: &Context<Self>) -> AnyElement {
        let mut body = div()
            .id("docker-details")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px_3()
            .py_1();
        if let Some(d) = &self.details {
            let actions = if d.state.running {
                &[Action::Stop, Action::Restart][..]
            } else {
                &[Action::Start][..]
            };
            body = body.child(div().flex().items_center().gap_1().py_1().children(
                actions.iter().copied().enumerate().map(|(i, action)| {
                    ui::text_button_with_reason(
                        ("docker-action", i),
                        action_label(action),
                        ButtonStyle::Neutral,
                        self.action_blocker(cx),
                    )
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.action(action, window, cx)),
                    )
                }),
            ));
            let command = d
                .config
                .entrypoint
                .iter()
                .flatten()
                .chain(d.config.cmd.iter().flatten())
                .cloned()
                .collect::<Vec<_>>()
                .join(" ");
            for (label, value) in [
                ("ID", d.id.clone()),
                (key::DOCKER_IMAGE, d.config.image.clone()),
                (
                    key::DOCKER_STATE,
                    if d.state.running {
                        d.state.status.clone()
                    } else {
                        format!("{} · exit {}", d.state.status, d.state.exit_code)
                    },
                ),
                (
                    key::DOCKER_HEALTH,
                    d.state
                        .health
                        .as_ref()
                        .map(|h| h.status.clone())
                        .unwrap_or_else(|| "—".into()),
                ),
                (key::DOCKER_CREATED, timestamp(&d.created)),
                (key::DOCKER_STARTED, timestamp(&d.state.started_at)),
                (key::DOCKER_COMMAND, command),
                (
                    key::DOCKER_USER,
                    if d.config.user.is_empty() {
                        tr(key::DOCKER_DEFAULT_USER).into()
                    } else {
                        d.config.user.clone()
                    },
                ),
                (key::DOCKER_WORKDIR, d.config.working_dir.clone()),
                (
                    key::DOCKER_RESTART_POLICY,
                    d.host_config.restart_policy.name.clone(),
                ),
                (
                    key::DOCKER_PORTS,
                    self.containers
                        .iter()
                        .find(|c| c.id == d.id)
                        .map(Container::ports)
                        .unwrap_or_default(),
                ),
            ] {
                body = body.child(field(label, value));
            }
            body = body.child(field(
                key::DOCKER_MOUNTS,
                d.mounts
                    .iter()
                    .map(|m| {
                        format!(
                            "{} → {} ({}, {})",
                            m.source,
                            m.destination,
                            m.kind,
                            if m.writable { "rw" } else { "ro" }
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
            ));
            body = body.child(field(
                key::DOCKER_NETWORKS,
                d.network_settings
                    .networks
                    .iter()
                    .flat_map(|n| n.iter())
                    .map(|(name, n)| format!("{name}: {} {}", n.address, n.ipv6))
                    .collect::<Vec<_>>()
                    .join("\n"),
            ));
            if !d.state.error.is_empty() {
                body = body.child(
                    div()
                        .text_color(rgb(ui::colors().danger))
                        .child(d.state.error.clone()),
                );
            }
        } else {
            body = body.child(tr(if self.failed {
                key::DOCKER_UNAVAILABLE
            } else {
                key::DOCKER_LOADING
            }));
        }
        ui::scrollable(body, None).into_any_element()
    }
    fn statistics(&self) -> AnyElement {
        if self
            .details
            .as_ref()
            .is_some_and(|details| details.state.running)
            && let Some(stats) = &self.stats
        {
            return stats.view.clone().into_any_element();
        }
        div()
            .flex_1()
            .p_4()
            .child(tr(if self.failed {
                key::DOCKER_UNAVAILABLE
            } else if self
                .details
                .as_ref()
                .is_some_and(|details| details.state.running)
            {
                key::DOCKER_LOADING
            } else {
                key::DOCKER_NO_STATS
            }))
            .into_any_element()
    }
    fn log_view(&self, cx: &mut Context<Self>) -> AnyElement {
        let rows = self.log_rows.clone();
        let width = self.log_width;
        let count = rows.len();
        let list = uniform_list(
            "docker-log-lines",
            count,
            cx.processor(move |_, range: std::ops::Range<usize>, _, _| {
                range
                    .map(|i| {
                        div()
                            .h(px(22.))
                            .px_3()
                            .text_size(px(12.))
                            .font_family(ui::MONOSPACE_FONT)
                            .text_color(rgb(if rows[i].stderr {
                                ui::colors().warning
                            } else {
                                ui::colors().text
                            }))
                            .child(rows[i].text.clone())
                            .into_any_element()
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(self.log_scroll.clone())
        .w(px(width))
        .h_full();
        let mut body = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .child(
                ui::dock_toolbar()
                    .child(div().flex_1().min_w_0().child(self.log_search.clone()))
                    .child(
                        ui::text_button(
                            "docker-log-pause",
                            if self.log_paused {
                                key::DOCKER_RESUME
                            } else {
                                key::DOCKER_PAUSE
                            },
                            ButtonStyle::Neutral,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_logs(cx))),
                    )
                    .child(
                        ui::icon_button("docker-log-copy", Icon::Copy, key::DOCKER_COPY).on_click(
                            cx.listener(|this, _, _, cx| {
                                if this.interactive(cx) {
                                    let text = this.logs.text(this.log_search.read(cx).value());
                                    crate::app::clipboard::write(
                                        cx,
                                        ClipboardItem::new_string(text),
                                    );
                                }
                            }),
                        ),
                    )
                    .child(
                        ui::icon_button(
                            "docker-log-bottom",
                            Icon::ChevronDown,
                            key::DOCKER_SCROLL_BOTTOM,
                        )
                        .on_click(cx.listener(move |this, _, _, _| {
                            this.log_follow = true;
                            this.log_scroll.scroll_to_item(
                                count.saturating_sub(1),
                                gpui::ScrollStrategy::Bottom,
                            );
                        })),
                    ),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .pr(px(ui::SCROLLBAR_WIDTH))
                    .pb(px(ui::SCROLLBAR_WIDTH))
                    .child(
                        div()
                            .id("docker-log-horizontal")
                            .track_scroll(&self.log_horizontal)
                            .on_scroll_wheel(cx.listener(|this, _, _, _| this.log_follow = false))
                            .size_full()
                            .overflow_x_scroll()
                            .map(ui::preserve_scroll_axes)
                            .child(list),
                    )
                    .child(ui::scrollbars(
                        "docker-log-bars",
                        Some(self.log_horizontal.clone()),
                        Some(self.log_scroll.0.borrow().base_handle.clone()),
                    )),
            )
            .child(
                div()
                    .px_3()
                    .py_2()
                    .text_size(px(10.))
                    .text_color(rgb(ui::colors().muted))
                    .child(tr(key::DOCKER_LOG_RETENTION)),
            );
        if let Some(error) = &self.log_error {
            body = body.child(
                div()
                    .px_3()
                    .py_2()
                    .text_color(rgb(ui::colors().danger))
                    .child(error.clone()),
            );
        } else if self.log_ended {
            body = body.child(div().px_3().py_2().child(tr(key::DOCKER_LOG_ENDED)));
        }
        body.into_any_element()
    }
}
fn muted(value: impl Into<gpui::SharedString>) -> Div {
    div()
        .text_size(px(11.))
        .text_color(rgb(ui::colors().muted))
        .child(value.into())
}
fn field(label: &str, value: String) -> Div {
    div()
        .flex()
        .items_start()
        .min_w_0()
        .gap_2()
        .py_2()
        .border_b_1()
        .border_color(rgb(ui::colors().border))
        .child(muted(tr(label).to_owned()).w(px(94.)).flex_shrink_0())
        .child(
            div()
                .flex_1()
                .min_w_0()
                .whitespace_normal()
                .child(if value.is_empty() {
                    "—".into()
                } else {
                    value
                }),
        )
}
fn timestamp(value: &str) -> String {
    use chrono::Datelike;
    chrono::DateTime::parse_from_rfc3339(value)
        .ok()
        .filter(|time| time.year() > 1)
        .map(|time| {
            time.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M:%S %:z")
                .to_string()
        })
        .unwrap_or_else(|| "—".into())
}

fn empty_list_message(loading: bool, failed: bool, has_containers: bool) -> &'static str {
    if has_containers {
        key::DOCKER_NO_MATCH
    } else if loading {
        key::DOCKER_LOADING
    } else if failed {
        key::DOCKER_UNAVAILABLE
    } else {
        key::DOCKER_EMPTY
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_filtered_out_container_list_keeps_its_search_feedback_during_refresh() {
        assert_eq!(empty_list_message(false, false, false), key::DOCKER_EMPTY);
        assert_eq!(empty_list_message(true, false, false), key::DOCKER_LOADING);
        assert_eq!(
            empty_list_message(false, true, false),
            key::DOCKER_UNAVAILABLE
        );
        for refreshing in [false, true] {
            assert_eq!(
                empty_list_message(refreshing, false, true),
                key::DOCKER_NO_MATCH
            );
        }
    }
}
