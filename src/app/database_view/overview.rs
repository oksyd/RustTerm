use super::*;
use gpui::{AnyElement, div, prelude::*, px, rgb};
use ui::{ButtonStyle, Icon};

impl DatabaseView {
    pub(super) fn render_overview_tab(&self, cx: &Context<Self>) -> AnyElement {
        div()
            .flex_shrink_0()
            .id("database-overview-tab")
            .h_full()
            .px_3()
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap_2()
            .cursor_pointer()
            .tab_index(0)
            .border_b_2()
            .border_color(rgb(if self.page == WorkspacePage::Overview {
                self.engine_color()
            } else {
                ui::colors().surface
            }))
            .when(self.page == WorkspacePage::Overview, |d| {
                d.bg(rgb(ui::colors().bg))
            })
            .hover(|s| s.bg(rgb(ui::colors().hover)))
            .child(
                ui::icon(Icon::for_sql_engine(self.engine())).text_color(rgb(self.engine_color())),
            )
            .child(tr(i18n_key::DATABASE_OVERVIEW))
            .on_click(cx.listener(|this, _, window, cx| {
                if !this.interactive() {
                    return;
                }
                this.pause_monitor();
                this.page = WorkspacePage::Overview;
                this.object_menu = None;
                this.focus.focus(window, cx);
                cx.notify();
            }))
            .into_any_element()
    }
    pub(super) fn render_overview(&self, cx: &Context<Self>) -> AnyElement {
        let compact = self.document_width() < 420.;
        let panel = div()
            .id("database-overview-content")
            .flex_1()
            .min_w_0()
            .min_h_0()
            .overflow_y_scroll()
            .map(ui::preserve_scroll_axes)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .max_w(px(860.))
                    .p(px(if compact { 12. } else { 20. }))
                    .gap_3()
                    .child(self.summary(compact, cx))
                    .child(self.object_counts())
                    .child(self.query_templates(cx))
                    .child(self.connection_details()),
            );
        ui::scrollable(panel, None).into_any_element()
    }

    fn summary(&self, compact: bool, cx: &Context<Self>) -> gpui::Div {
        let title = match &self.config {
            DatabaseConfig::Sqlite(c) => c
                .path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(self.engine().label()),
            _ if self.database().is_empty() => self.engine().label(),
            _ => self.database(),
        }
        .to_string();
        div()
            .flex()
            .items_center()
            .flex_shrink_0()
            .min_w_0()
            .gap_2()
            .child(
                ui::icon(Icon::for_sql_engine(self.engine()))
                    .size(px(if compact { 18. } else { 23. }))
                    .text_color(rgb(self.engine_color()))
                    .flex_none(),
            )
            .child(
                div()
                    .id("overview-name")
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(if compact { 15. } else { 18. }))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .tooltip(ui::hint(title.clone()))
                    .child(title),
            )
            .child(
                render::action(
                    "overview-new-query",
                    i18n_key::DATABASE_NEW_SQL_QUERY,
                    self.interactive_blocker(),
                    ButtonStyle::Primary,
                )
                .flex_none()
                .on_click(cx.listener(|this, _, window, cx| this.start_query(window, cx))),
            )
    }

    fn object_counts(&self) -> gpui::Div {
        let views = self.tables.iter().filter(|t| dialect::is_view(t)).count();
        let schemas = (self.engine() == SqlEngine::Postgres).then(|| {
            self.tables
                .iter()
                .map(|t| &t.schema)
                .collect::<std::collections::BTreeSet<_>>()
                .len()
        });
        let metric = |label, count: usize| {
            div()
                .flex()
                .items_center()
                .gap_1()
                .child(
                    div()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child(count.to_string()),
                )
                .child(div().text_color(rgb(ui::colors().muted)).child(tr(label)))
        };
        div()
            .flex()
            .items_center()
            .gap_4()
            .flex_shrink_0()
            .pb_3()
            .border_b_1()
            .border_color(rgb(ui::colors().border))
            .child(metric(i18n_key::DATABASE_TABLES, self.tables.len() - views))
            .child(metric(i18n_key::DATABASE_VIEWS, views))
            .when_some(schemas, |d, n| {
                d.child(metric(i18n_key::DATABASE_SCHEMAS, n))
            })
    }

    fn query_templates(&self, cx: &Context<Self>) -> gpui::Div {
        div()
            .flex()
            .flex_col()
            .min_w_0()
            .flex_shrink_0()
            .gap_1()
            .child(
                div()
                    .flex()
                    .items_center()
                    .min_w_0()
                    .gap_3()
                    .mb_1()
                    .child(
                        div()
                            .flex_none()
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .child(tr(i18n_key::DATABASE_QUERY_TEMPLATES)),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(rgb(ui::colors().muted))
                            .child(tr(i18n_key::DATABASE_TEMPLATES_HINT)),
                    ),
            )
            .children(
                dialect::templates(self.engine())
                    .into_iter()
                    .enumerate()
                    .map(|(i, template)| {
                        div()
                            .id(("database-template", i))
                            .debug_selector(move || format!("database-template-{i}"))
                            .min_w_0()
                            .h(px(52.))
                            .flex_none()
                            .px_2()
                            .rounded(px(5.))
                            .cursor_pointer()
                            .tab_index(0)
                            .hover(|d| d.bg(rgb(ui::colors().hover)))
                            .focus(|d| d.bg(rgb(ui::colors().selected)))
                            .flex()
                            .items_center()
                            .gap_3()
                            .tooltip(ui::hint(tr(template.hint)))
                            .child(
                                ui::icon(if i == 0 { Icon::Pulse } else { Icon::Database })
                                    .text_color(rgb(self.engine_color())),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .flex_1()
                                    .min_w_0()
                                    .child(div().truncate().child(tr(template.label)))
                                    .child(
                                        div()
                                            .truncate()
                                            .text_xs()
                                            .text_color(rgb(ui::colors().muted))
                                            .child(tr(template.hint)),
                                    ),
                            )
                            .child(ui::icon(Icon::ChevronRight).text_color(rgb(ui::colors().muted)))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_query_text(template.sql.into(), window, cx)
                            }))
                    }),
            )
    }

    fn connection_details(&self) -> gpui::Div {
        let details = div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .min_w_0()
            .pt_2()
            .border_t_1()
            .border_color(rgb(ui::colors().border))
            .text_size(px(12.));
        if let DatabaseConfig::Sqlite(c) = &self.config {
            let mode = if c.read_only {
                i18n_key::COMMON_READ_ONLY_BADGE
            } else {
                i18n_key::DATABASE_READ_WRITE
            };
            return details
                .child(detail(
                    i18n_key::DATABASE_LOCAL_FILE,
                    c.path.display().to_string(),
                ))
                .child(detail(i18n_key::DATABASE_ACCESS_MODE, tr(mode).into()));
        }
        let Some(server) = self.config.server() else {
            return details;
        };
        let route = server
            .vpn
            .as_ref()
            .map(|vpn| vpn.protocol_name())
            .or_else(|| self.ssh_route.as_ref().map(|_| "SSH"));
        let transport = match (route, server.tls) {
            (Some(name), true) => format!("{name} · TLS"),
            (Some(name), false) => name.to_owned(),
            (None, true) => "TLS".to_owned(),
            (None, false) => tr(i18n_key::DATABASE_DIRECT).to_owned(),
        };
        details
            .child(detail(
                i18n_key::DATABASE_ENDPOINT,
                format!("{}:{}", server.host, server.port),
            ))
            .child(detail(i18n_key::DATABASE_TRANSPORT, transport))
    }
}

fn detail(label: &'static str, value: String) -> gpui::Stateful<gpui::Div> {
    div()
        .id(label)
        .flex()
        .items_center()
        .min_w_0()
        .h(px(26.))
        .gap_2()
        .tooltip(ui::hint(value.clone()))
        .child(
            div()
                .w(px(98.))
                .flex_shrink_0()
                .truncate()
                .text_color(rgb(ui::colors().muted))
                .child(tr(label)),
        )
        .child(div().flex_1().min_w_0().truncate().child(value))
}
