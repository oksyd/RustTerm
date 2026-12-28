use super::super::chrome::pane_button;
use super::{Scope, TerminalView};
use crate::app::ui::{self, Icon};
use gpui::{Context, Window, div, prelude::*, px, rgb};
use rustterm::i18n::{messages as i18n_key, tr};

impl TerminalView {
    pub(in crate::app::terminal_view) fn render_search_bar(
        &self,
        window: &Window,
        cx: &Context<Self>,
    ) -> gpui::Div {
        // A split can be narrower than its window or an external header.
        let viewport = window.viewport_size().width;
        let width = self
            .bounds
            .or(self.header_bounds)
            .map_or(viewport, |bounds| bounds.size.width.min(viewport));
        let compact = width < px(520.);
        // Six actions can coexist after a reconnect. Pack their hit boxes
        // together before taking space from the query or adding a second row.
        let tight = width < px(376.);
        let action = |button: gpui::Stateful<gpui::Div>| {
            button.when(tight, |button| {
                button
                    .size(px(ui::metrics::CONTROL_COMPACT))
                    .min_w(px(ui::metrics::CONTROL_COMPACT))
                    .px(px(2.))
            })
        };
        let query = self.search_input.read(cx).focus_handle();
        let status = self.find_status(cx);
        let text = status.label();
        let arrow = |id, glyph, label, backwards| {
            ui::icon_button_enabled((id, self.index), glyph, label, status.can_navigate())
                .w(px(24.))
                .map(action)
                .debug_selector(move || format!("terminal-search-{id}"))
                .on_click(cx.listener(move |this, _, _, cx| this.next_match(backwards, cx)))
        };
        div()
            .capture_key_down(cx.listener(Self::search_key))
            // The whole bar belongs to the query, including the icon, count and gaps.
            // Tab can still focus each action independently.
            .capture_any_mouse_down(move |_, window, cx| {
                window.prevent_default();
                query.focus(window, cx);
            })
            .h(px(ui::SEARCH_HEIGHT))
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap(px(if tight { 0. } else { 4. }))
            .px(px(if tight { 2. } else { 8. }))
            .bg(rgb(ui::colors().raised))
            .border_b_1()
            .border_color(rgb(ui::colors().border))
            .when(!compact, |bar| {
                bar.child(
                    ui::icon(Icon::Search)
                        .debug_selector(|| "terminal-search-icon".into())
                        .size(px(14.))
                        .text_color(rgb(ui::colors().muted)),
                )
            })
            .child(
                div()
                    .debug_selector(|| "terminal-search-input".into())
                    .flex_1()
                    .min_w(px(120.).min((width - px(180.)).max(px(0.))))
                    .child(self.search_input.clone()),
            )
            .when(!text.is_empty(), |bar| {
                bar.child(
                    div()
                        .id(("search-count", self.index))
                        .min_w_0()
                        .when(tight, |status| status.mx(px(2.)))
                        .max_w(px(if compact { 64. } else { 124. }))
                        .truncate()
                        .text_color(rgb(ui::colors().muted))
                        .text_size(px(10.))
                        .tooltip(ui::hint(text.clone()))
                        .child(text),
                )
            })
            .child(
                self.render_search_scope(compact, cx)
                    .when(tight, |scopes| scopes.gap_0()),
            )
            .child(
                ui::choice_button(("case", self.index), "Aa", self.search_case, true)
                    .debug_selector(|| "terminal-search-case".into())
                    .h(px(24.))
                    .min_w(px(28.))
                    .px(px(2.))
                    .text_size(px(11.))
                    .map(action)
                    .tooltip(ui::hint(tr(i18n_key::TERMINAL_MATCH_CASE)))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.search_case = !this.search_case;
                        this.search_options_changed(window, cx);
                    })),
            )
            .child(arrow(
                "prev",
                Icon::ChevronUp,
                i18n_key::TERMINAL_PREVIOUS_MATCH,
                true,
            ))
            .child(arrow(
                "next",
                Icon::ChevronDown,
                i18n_key::TERMINAL_NEXT_MATCH,
                false,
            ))
            .child(
                pane_button("search-close", self.index, Icon::Close)
                    .map(action)
                    .debug_selector(|| "terminal-search-close".into())
                    .tab_index(0)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.close_search(cx);
                        this.focus.focus(window, cx);
                        cx.notify();
                    })),
            )
    }

    fn render_search_scope(&self, compact: bool, cx: &Context<Self>) -> gpui::Div {
        let selected = match self.search_scope {
            Scope::Command(id) => Some(id),
            _ => None,
        };
        let retained = self.search_scope.includes_history();
        let choice = |id: gpui::ElementId, icon, label, hint, active| {
            let button = if compact {
                ui::icon_button(id, icon, hint)
                    .size(px(24.))
                    .when(active, |d| {
                        d.bg(rgb(ui::colors().selected))
                            .border_color(rgb(ui::colors().accent))
                    })
            } else {
                ui::choice_button(id, label, active, true)
                    .tooltip(ui::hint(tr(hint)))
                    .h(px(24.))
                    .px(px(6.))
                    .text_size(px(11.))
            };
            button.tab_index(0)
        };
        let command = selected
            .or_else(|| self.search_command())
            .zip(self.history_run());
        div()
            .flex()
            .gap(px(4.))
            .when_some(command, |row, (id, run)| {
                let active = selected.is_some();
                row.child(
                    choice(
                        gpui::ElementId::NamedInteger(run.to_string().into(), id),
                        Icon::Terminal,
                        i18n_key::TERMINAL_SEARCH_COMMAND,
                        i18n_key::TERMINAL_SEARCH_SCOPE_HELP,
                        active,
                    )
                    .debug_selector(|| "terminal-search-command".into())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let scope = if active {
                            Scope::Session
                        } else {
                            Scope::Command(id)
                        };
                        this.change_search_scope(scope, window, cx);
                    })),
                )
            })
            .when(self.runs.len() > 1, |row| {
                row.child(
                    choice(
                        ("search-history", self.index).into(),
                        Icon::History,
                        i18n_key::TERMINAL_SEARCH_RETAINED,
                        i18n_key::TERMINAL_SEARCH_RETAINED_HELP,
                        retained,
                    )
                    .debug_selector(|| "search-retained-runs".into())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let scope = if retained {
                            Scope::Session
                        } else {
                            Scope::Retained(Default::default())
                        };
                        this.change_search_scope(scope, window, cx);
                    })),
                )
            })
    }
}
