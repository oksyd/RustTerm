use super::*;
use gpui::{AnyElement, MouseButton, div, list, prelude::*, px, rgb, uniform_list};
use rustterm::database::processlist::Visibility;
use ui::{ButtonStyle, Icon};

// Keep the selected query and its state time visible before less frequent columns.
const COLUMN_ORDER: [usize; 8] = [0, 5, 7, 1, 3, 4, 6, 2];
const ROW_HEIGHT: f32 = 30.;
const LABELS: [&str; 8] = [
    "ID",
    i18n_key::DATABASE_SESSIONS_USER,
    i18n_key::DATABASE_SESSIONS_HOST,
    i18n_key::DATABASE_DATABASE_NAME,
    i18n_key::DATABASE_SESSIONS_COMMAND,
    i18n_key::DATABASE_SESSIONS_TIME,
    i18n_key::DATABASE_SESSIONS_STATE,
    "SQL",
];

impl DatabaseView {
    pub(in crate::app::database_view) fn render_sessions_tab(
        &self,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        self.monitor.as_ref()?;
        Some(
            crate::app::data_workspace::tab(
                "database-sessions-tab",
                self.page == WorkspacePage::Sessions,
            )
            .child(ui::icon(Icon::Pulse).text_color(rgb(self.engine_color())))
            .child(tr(i18n_key::DATABASE_SESSIONS))
            .on_click(cx.listener(|this, _, window, cx| this.open_sessions(window, cx)))
            .into_any_element(),
        )
    }

    fn session_controls(&self, monitor: &MonitorState, cx: &Context<Self>) -> gpui::Div {
        let compact = self.viewport_size.0 < 540.;
        div()
            .h(px(38.))
            .px_2()
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap(px(4.))
            .when(!compact, |d| {
                d.child(
                    div()
                        .text_size(px(13.))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .child(tr(i18n_key::DATABASE_SESSIONS_TITLE))
                        .mr_2(),
                )
            })
            .child(
                ui::text_button(
                    "sessions-hide-sleep",
                    i18n_key::DATABASE_SESSIONS_HIDE_SLEEP,
                    ButtonStyle::Neutral,
                )
                .debug_selector(|| "sessions-hide-sleep".into())
                .flex_shrink_0()
                .px(px(6.))
                .text_size(px(12.))
                .when(monitor.hide_sleep, |b| {
                    b.bg(rgb(ui::colors().selected))
                        .text_color(rgb(ui::colors().accent))
                })
                .on_click(cx.listener(|this, _, _, cx| {
                    if this.interactive()
                        && let Some(monitor) = &mut this.monitor
                    {
                        monitor.hide_sleep = !monitor.hide_sleep;
                        monitor.filter_changed(cx);
                        cx.notify();
                    }
                })),
            )
            .child(div().flex_1())
            .when(!compact, |d| {
                d.child(
                    div()
                        .text_size(px(11.))
                        .text_color(rgb(ui::colors().muted))
                        .child(tr(i18n_key::DATABASE_SESSIONS_REFRESH)),
                )
            })
            .children([0, 2, 5, 10].into_iter().map(|seconds| {
                let label = if seconds == 0 {
                    tr(i18n_key::DATABASE_SESSIONS_MANUAL).to_owned()
                } else {
                    rustterm::trf!(i18n_key::DATABASE_SESSIONS_INTERVAL, seconds = seconds)
                };
                div()
                    .id(("session-refresh-interval", seconds as usize))
                    .debug_selector(move || format!("session-interval-{seconds}"))
                    .h(px(28.))
                    .px(px(if compact { 5. } else { 8. }))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .text_size(px(12.))
                    .rounded(px(4.))
                    .cursor_pointer()
                    .tab_index(0)
                    .tooltip(ui::hint(format!(
                        "{} · {label}",
                        tr(i18n_key::DATABASE_SESSIONS_REFRESH)
                    )))
                    .hover(|s| s.bg(rgb(ui::colors().hover)))
                    .when(monitor.refresh_secs == seconds, |b| {
                        b.bg(rgb(ui::colors().selected))
                            .text_color(rgb(ui::colors().accent))
                    })
                    .child(label)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !this.interactive() {
                            return;
                        }
                        let Some(monitor) = &mut this.monitor else {
                            return;
                        };
                        monitor.refresh_secs = seconds;
                        this.start_monitor_poll(cx);
                        if seconds > 0 {
                            this.refresh_sessions(cx);
                        }
                        cx.notify();
                    }))
            }))
            .child(
                ui::icon_button_with_reason(
                    "refresh-sessions",
                    Icon::Refresh,
                    i18n_key::DATABASE_SESSIONS_REFRESH_NOW,
                    self.connection_blocker()
                        .or(monitor.busy.then_some(i18n_key::DATABASE_MONITOR_BUSY)),
                )
                .debug_selector(|| "sessions-refresh".into())
                .on_click(cx.listener(|this, _, _, cx| this.refresh_sessions(cx))),
            )
    }

    fn session_filters(&self, monitor: &MonitorState, cx: &Context<Self>) -> gpui::Div {
        div()
            .h(px(36.))
            .px_2()
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap(px(6.))
            .child(
                div()
                    .debug_selector(|| "sessions-search".into())
                    .flex_1()
                    .min_w_0()
                    .child(monitor.search.clone()),
            )
            .child(
                div()
                    .debug_selector(|| "sessions-database".into())
                    .w(px((self.viewport_size.0 * 0.32).clamp(108., 224.)))
                    .flex_shrink_0()
                    .child(monitor.database.clone()),
            )
            .when(monitor.filtered(cx), |d| {
                d.child(
                    ui::icon_button(
                        "sessions-clear",
                        Icon::Close,
                        i18n_key::DATABASE_SESSIONS_CLEAR_FILTERS,
                    )
                    .debug_selector(|| "sessions-clear".into())
                    .on_click(
                        cx.listener(|this, _, window, cx| this.clear_session_filters(window, cx)),
                    ),
                )
            })
    }

    fn session_status(&self, monitor: &MonitorState) -> gpui::Div {
        let compact = self.viewport_size.0 < 540.;
        let snapshot = monitor.snapshot.as_ref();
        let total = snapshot.map_or(0, |s| s.processes.len());
        let shown = monitor.rows.len();
        let counts = rustterm::trf!(
            i18n_key::DATABASE_SESSIONS_COUNTS,
            shown = shown,
            total = total
        );
        let (scope, hint) = match snapshot.map(|s| s.visibility) {
            Some(Visibility::All) => (
                i18n_key::DATABASE_SESSIONS_ALL_USERS,
                i18n_key::DATABASE_SESSIONS_ALL_VISIBLE,
            ),
            Some(Visibility::Own) => (
                i18n_key::DATABASE_SESSIONS_OWN_USER,
                i18n_key::DATABASE_SESSIONS_OWN_VISIBLE,
            ),
            _ => (
                i18n_key::DATABASE_SESSIONS_UNKNOWN_SCOPE,
                i18n_key::DATABASE_SESSIONS_SCOPE_UNKNOWN,
            ),
        };
        div()
            .h(px(24.))
            .px_2()
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap_2()
            .border_b_1()
            .border_color(rgb(ui::colors().border))
            .text_size(px(11.))
            .text_color(rgb(ui::colors().muted))
            .child(
                div()
                    .id("sessions-counts")
                    .tooltip(ui::hint(counts.clone()))
                    .child(if compact {
                        format!("{shown} / {total}")
                    } else {
                        counts
                    }),
            )
            .when(snapshot.is_some_and(|s| s.truncated), |d| {
                d.child(
                    div()
                        .id("sessions-truncated")
                        .tooltip(ui::hint(tr(i18n_key::DATABASE_RESULT_TRUNCATED)))
                        .child(ui::icon(Icon::Warning).text_color(rgb(ui::colors().warning))),
                )
            })
            .child(
                div()
                    .id("sessions-scope")
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .tooltip(ui::hint(tr(hint)))
                    .child(tr(scope)),
            )
            .when(monitor.busy, |d| {
                d.child(tr(i18n_key::DATABASE_SESSIONS_REFRESHING))
            })
            .when_some(
                monitor.updated.as_ref().filter(|_| !monitor.busy),
                |d, at| {
                    let updated =
                        rustterm::trf!(i18n_key::DATABASE_SESSIONS_UPDATED, time = at.as_str());
                    d.child(
                        div()
                            .id("sessions-updated")
                            .tooltip(ui::hint(updated.clone()))
                            .child(if compact { at.clone() } else { updated }),
                    )
                },
            )
    }

    pub(in crate::app::database_view) fn render_sessions(&self, cx: &Context<Self>) -> AnyElement {
        let Some(monitor) = &self.monitor else {
            return div().into_any_element();
        };
        let enabled = self.monitor_connected();
        let mut body = div()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .child(self.session_controls(monitor, cx))
            .child(self.session_filters(monitor, cx))
            .child(self.session_status(monitor));
        if let Some(error) = &monitor.error {
            body = body.child(
                div()
                    .id("sessions-error")
                    .px_3()
                    .py_1()
                    .max_h(px(if self.viewport_size.1 < 410. {
                        28.
                    } else {
                        64.
                    }))
                    .flex_shrink_0()
                    .overflow_y_scroll()
                    .text_color(rgb(ui::colors().danger))
                    .child(error.render())
                    .child(format!(
                        " {}",
                        tr(i18n_key::DATABASE_SESSIONS_REFRESH_STOPPED)
                    ))
                    .map(|d| ui::scrollable(d, None)),
            );
        }
        if monitor.rows.is_empty() {
            body = body.child(
                div()
                    .flex_1()
                    .min_h_0()
                    .p_3()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(rgb(ui::colors().muted))
                    .child(tr(if monitor.busy {
                        i18n_key::DATABASE_SESSIONS_REFRESHING
                    } else if !enabled {
                        i18n_key::DATABASE_SESSIONS_DISCONNECTED
                    } else {
                        i18n_key::DATABASE_SESSIONS_EMPTY
                    })),
            );
        } else {
            body = body.child(self.render_session_grid(monitor, cx));
        }
        if let Some(id) = monitor.selected {
            body = body.child(self.render_session_sql(monitor, id, cx));
        }
        body.into_any_element()
    }
    fn render_session_grid(&self, monitor: &MonitorState, cx: &Context<Self>) -> AnyElement {
        let available = self.viewport_size.0 - ui::SCROLLBAR_WIDTH;
        let mut widths = [68., 96., 136., 112., 92., 96., 136., 0.];
        widths[7] = (available - widths.iter().sum::<f32>()).max(180.);
        let width: f32 = widths.iter().sum();
        let table = div()
            .w(px(width))
            .h_full()
            .min_h_0()
            .flex()
            .flex_col()
            .child(
                div()
                    .h(px(ROW_HEIGHT))
                    .flex_shrink_0()
                    .flex()
                    .bg(rgb(ui::colors().raised))
                    .children(COLUMN_ORDER.into_iter().map(|column| {
                        let label = LABELS[column];
                        let suffix = if monitor.sort.0 == column {
                            if monitor.sort.1 { " ↓" } else { " ↑" }
                        } else {
                            ""
                        };
                        div()
                            .id(("session-column", column))
                            .debug_selector(move || format!("session-column-{column}"))
                            .w(px(widths[column]))
                            .h_full()
                            .flex_shrink_0()
                            .px_2()
                            .flex()
                            .items_center()
                            .border_r_1()
                            .border_color(rgb(ui::colors().border))
                            .cursor_pointer()
                            .tab_index(0)
                            .hover(|s| s.bg(rgb(ui::colors().hover)))
                            .child(div().truncate().child(format!("{}{suffix}", tr(label))))
                            .when(column == 5, |d| {
                                d.tooltip(|_, cx| {
                                    cx.new(|_| {
                                        ui::Tooltip(
                                            tr(i18n_key::DATABASE_SESSIONS_TIME_HINT).into(),
                                        )
                                    })
                                    .into()
                                })
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if !this.interactive() {
                                    return;
                                }
                                let Some(monitor) = &mut this.monitor else {
                                    return;
                                };
                                monitor.sort = (
                                    column,
                                    if monitor.sort.0 == column {
                                        !monitor.sort.1
                                    } else {
                                        column == 5
                                    },
                                );
                                monitor.filter_changed(cx);
                                cx.notify();
                            }))
                    })),
            )
            .child(
                uniform_list(
                    "mysql-session-rows",
                    monitor.rows.len(),
                    cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                        range
                            .map(|index| this.render_session_row(index, &widths, cx))
                            .collect::<Vec<_>>()
                    }),
                )
                .map(ui::preserve_scroll_axes)
                .track_scroll(monitor.scroll.clone())
                .w(px(width))
                .flex_1()
                .min_h_0(),
            );
        div()
            .relative()
            .flex_1()
            .min_h(px(2. * ROW_HEIGHT + ui::SCROLLBAR_WIDTH))
            .min_w_0()
            .flex()
            .flex_col()
            .pr(px(ui::SCROLLBAR_WIDTH))
            .when(width > available, |d| d.pb(px(ui::SCROLLBAR_WIDTH)))
            .child(
                div()
                    .id("session-horizontal")
                    .track_scroll(&monitor.horizontal)
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .overflow_x_scroll()
                    .map(ui::preserve_scroll_axes)
                    .child(table),
            )
            .child(ui::scrollbars(
                "session-grid-bars",
                Some(monitor.horizontal.clone()),
                Some(monitor.scroll.0.borrow().base_handle.clone()),
            ))
            .into_any_element()
    }
    fn render_session_row(
        &self,
        index: usize,
        widths: &[f32; 8],
        cx: &Context<Self>,
    ) -> AnyElement {
        let Some(monitor) = &self.monitor else {
            return div().into_any_element();
        };
        let Some(process) = visible_process(monitor.snapshot.as_ref(), &monitor.rows, index) else {
            return div().into_any_element();
        };
        let id = process.id;
        let selected = monitor.selected == Some(id);
        let time = process.seconds.map(|s| s.to_string());
        let id_text = id.to_string();
        let cells = [
            Some(id_text.as_str()),
            Some(process.user.as_str()),
            Some(process.host.as_str()),
            process.database.as_deref(),
            Some(process.command.as_str()),
            time.as_deref(),
            process.state.as_deref(),
            process.sql.as_deref(),
        ];
        div()
            .id(("session-row", index))
            .debug_selector(move || format!("session-row-{index}"))
            .h(px(ROW_HEIGHT))
            .flex()
            .cursor_pointer()
            .bg(rgb(if selected {
                ui::colors().selected
            } else if index.is_multiple_of(2) {
                ui::colors().surface
            } else {
                ui::colors().bg
            }))
            .when(!selected, |row| {
                row.hover(|s| s.bg(rgb(ui::colors().hover)))
            })
            .children(COLUMN_ORDER.into_iter().map(|column| {
                let value = cells[column];
                div()
                    .w(px(widths[column]))
                    .h_full()
                    .px_2()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .border_r_1()
                    .border_b_1()
                    .border_color(rgb(ui::colors().border))
                    .when(column == 0 && selected, |d| {
                        d.border_l_2().border_color(rgb(ui::colors().accent))
                    })
                    .text_color(rgb(if value.is_none() {
                        ui::colors().faint
                    } else if selected && column == 0 {
                        ui::colors().accent
                    } else {
                        ui::colors().text
                    }))
                    .child(
                        div()
                            .truncate()
                            .child(super::super::render::preview(value, 160)),
                    )
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, window, cx| {
                    if !this.interactive() {
                        return;
                    }
                    let Some(monitor) = &mut this.monitor else {
                        return;
                    };
                    monitor.select_visible(index);
                    this.focus.focus(window);
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .into_any_element()
    }
    fn render_session_sql(
        &self,
        monitor: &MonitorState,
        id: u64,
        cx: &Context<Self>,
    ) -> AnyElement {
        let context = monitor
            .snapshot
            .as_ref()
            .and_then(|s| s.processes.iter().find(|p| p.id == id))
            .map(|p| {
                let user = format!("{}@{}", p.user, p.host);
                match &p.database {
                    Some(database) => format!("{database} · {user}"),
                    None => user,
                }
            });
        let mut panel = div()
            .h(px((self.viewport_size.1 * 0.25).clamp(64., 220.)))
            .min_h(px(35.))
            .flex_shrink()
            .flex()
            .flex_col()
            .border_t_1()
            .border_color(rgb(ui::colors().border))
            .child(
                div()
                    .h(px(34.))
                    .px_2()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap_2()
                    .bg(rgb(ui::colors().raised))
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_color(rgb(ui::colors().accent))
                            .child(format!("SQL · #{id}")),
                    )
                    .child(
                        div()
                            .id("session-sql-context")
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(rgb(ui::colors().muted))
                            .when_some(context, |d, text| {
                                d.tooltip(ui::hint(text.clone())).child(text)
                            }),
                    )
                    .child(
                        ui::icon_button_with_reason(
                            "copy-session-sql",
                            Icon::Copy,
                            i18n_key::DATABASE_SESSIONS_COPY_SQL,
                            monitor
                                .preview
                                .is_none()
                                .then_some(i18n_key::DATABASE_SESSIONS_NO_SQL),
                        )
                        .debug_selector(|| "copy-session-sql".into())
                        .on_click(cx.listener(|this, _, _, cx| {
                            if this.interactive()
                                && let Some(preview) =
                                    this.monitor.as_ref().and_then(|m| m.preview.as_ref())
                            {
                                crate::app::clipboard::write(
                                    cx,
                                    ClipboardItem::new_string(preview.sql.clone()),
                                );
                            }
                        })),
                    )
                    .child(
                        ui::icon_button(
                            "close-session-sql",
                            Icon::Close,
                            i18n_key::DATABASE_SESSIONS_CLOSE_SQL,
                        )
                        .debug_selector(|| "close-session-sql".into())
                        .on_click(cx.listener(|this, _, _, cx| {
                            let Some(monitor) = &mut this.monitor else {
                                return;
                            };
                            monitor.selected = None;
                            monitor.preview = None;
                            cx.notify();
                        })),
                    ),
            );
        if let Some(preview) = &monitor.preview {
            panel = panel.child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .pr(px(ui::SCROLLBAR_WIDTH))
                    .child(
                        list(
                            preview.scroll.clone(),
                            cx.processor(|this, index: usize, _, _| {
                                let Some(preview) =
                                    this.monitor.as_ref().and_then(|m| m.preview.as_ref())
                                else {
                                    return div().into_any_element();
                                };
                                let Some(text) = preview
                                    .chunks
                                    .get(index)
                                    .and_then(|range| preview.sql.get(range.clone()))
                                else {
                                    return div().into_any_element();
                                };
                                div()
                                    .px_3()
                                    .min_h(px(20.))
                                    .font_family(ui::MONOSPACE_FONT)
                                    .text_size(px(12.))
                                    .line_height(px(20.))
                                    .whitespace_normal()
                                    .child(text.to_owned())
                                    .into_any_element()
                            }),
                        )
                        .flex_1()
                        .min_h_0()
                        .min_w_0()
                        .py_1(),
                    )
                    .child(ui::list_scrollbar(
                        "session-sql-scroll",
                        preview.scroll.clone(),
                    )),
            );
        } else {
            panel = panel.child(
                div()
                    .px_2()
                    .py_1()
                    .text_color(rgb(ui::colors().muted))
                    .child(tr(i18n_key::DATABASE_SESSIONS_NO_SQL)),
            );
        }
        panel.into_any_element()
    }
}
