use super::{TerminalKind, TerminalView};
use super::{chrome::pane_button, paint::paint_terminal};
use crate::app::ui::{self, Icon};
use gpui::{
    Context, CursorStyle, ElementInputHandler, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, Window, canvas, div, prelude::*, px, rgb,
};
use rustterm::i18n::messages as i18n_key;
use rustterm::i18n::tr;
use rustterm::session::Command;
use rustterm::terminal::Snapshot;

fn history_action(snapshot: &Snapshot) -> Option<&'static str> {
    (snapshot.display_offset > 0 && !snapshot.alternate_screen).then_some(if snapshot.new_output {
        i18n_key::TERMINAL_NEW_OUTPUT
    } else {
        i18n_key::TERMINAL_SCROLL_TO_BOTTOM
    })
}

impl TerminalView {
    pub fn external_header(&mut self, cx: &mut Context<Self>) -> gpui::Entity<TerminalHeader> {
        if let Some(header) = &self.external_header {
            return header.clone();
        }
        let owner = cx.entity();
        let header = cx.new(|cx| TerminalHeader {
            terminal: owner.downgrade(),
            focus: cx.focus_handle(),
            _observe: cx.observe(&owner, |_, _, cx| cx.notify()),
        });
        self.external_header = Some(header.clone());
        header
    }

    pub fn header_owns_focus(&self, window: &Window, cx: &gpui::App) -> bool {
        self.header_external
            && self
                .external_header
                .as_ref()
                .is_some_and(|header| header.read(cx).focus.contains_focused(window, cx))
    }

    fn history_scrollbar(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let scrollbar_terminal = cx.entity().downgrade();
        let scrollbar_metrics = scrollbar_terminal.clone();
        let markers = self.snapshot.as_ref().filter(|snapshot| {
            self.search_origin.is_some()
                && !self.show_final_alternate
                && !snapshot.search_markers.rows.is_empty()
                && snapshot.search.scope == self.search_scope.local()
                && snapshot.search.case_sensitive == self.search_case
                && snapshot.search.query == self.search_input.read(cx).value()
        });
        ui::scrollbar(
            ("terminal-history-scrollbar", self.index),
            ui::ScrollAxis::Vertical,
            move |cx| {
                scrollbar_metrics
                    .upgrade()
                    .map(|terminal| {
                        let terminal = terminal.read(cx);
                        terminal
                            .snapshot
                            .as_ref()
                            .filter(|snapshot| {
                                !terminal.show_final_alternate && !snapshot.alternate_screen
                            })
                            .map(|snapshot| ui::ScrollMetrics {
                                viewport: f32::from(snapshot.rows),
                                content: snapshot.history_size as f32 + f32::from(snapshot.rows),
                                offset: snapshot
                                    .history_size
                                    .saturating_sub(snapshot.display_offset)
                                    as f32
                                    + snapshot.scroll_fraction,
                            })
                            .unwrap_or_default()
                    })
                    .unwrap_or_default()
            },
            move |offset, _, cx| {
                let _ = scrollbar_terminal.update(cx, |terminal, cx| {
                    let Some(snapshot) = terminal.snapshot.as_ref().filter(|snapshot| {
                        !terminal.show_final_alternate && !snapshot.alternate_screen
                    }) else {
                        return;
                    };
                    let offset = snapshot
                        .history_size
                        .saturating_sub(offset.round() as usize);
                    terminal.send(Command::ScrollTo(offset), cx);
                });
            },
        )
        .when_some(markers, |bar, snapshot| {
            let marks = &snapshot.search_markers;
            bar.with_vertical_markers(marks.rows.clone(), marks.current)
        })
    }
}

impl TerminalView {
    fn header_notice(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let text = self.notices.header(
            self.snapshot.as_deref(),
            !(self.is_ssh() && self.runs.is_empty()),
        )?;
        Some(
            div()
                .flex()
                .min_w_0()
                .max_w(gpui::relative(0.4))
                .items_center()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    ui::icon_button(
                        ("feedback-details", self.index),
                        Icon::Warning,
                        i18n_key::TERMINAL_CONNECTION_AND_STATUS_DETAILS,
                    )
                    .when(!self.compact_header, |button| {
                        button
                            .w_auto()
                            .min_w_0()
                            .flex_shrink()
                            .px_1()
                            .gap_1()
                            .text_size(px(11.))
                            .text_color(rgb(self.status_color()))
                            .child(div().min_w_0().truncate().child(text))
                    })
                    .on_click(cx.listener(|this, _, window, cx| this.show_feedback(window, cx))),
                )
                .child(
                    pane_button("feedback-dismiss", self.index, Icon::Close)
                        .debug_selector(|| "terminal-dismiss-notice".into())
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.notices.dismiss(this.snapshot.as_deref());
                            cx.notify();
                        })),
                )
                .into_any_element(),
        )
    }

    pub fn render_header(&self, window: &Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        let focused = self.focus.is_focused(window)
            || self.menu_focus.is_focused(window)
            || (self.search_origin.is_some()
                && self.search_input.read(cx).focus_handle().is_focused(window));
        let pane_index = self.index;
        let header_entity = cx.entity();
        let address = match self.kind {
            TerminalKind::Local => self.local_shell.as_ref().unwrap_or(&self.shell),
            TerminalKind::Ssh | TerminalKind::Telnet => self.target.as_ref().unwrap_or(&self.shell),
        }
        .clone();
        let mut detail = self.display_name.clone();
        if self.production_protected() {
            detail.push('\n');
            detail.push_str(tr(i18n_key::CONNECTIONS_PRODUCTION_DESCRIPTION));
        }
        if self.protection_pending() {
            detail.push('\n');
            detail.push_str(tr(i18n_key::CONNECTIONS_PRODUCTION_PENDING));
        }
        if self.kind == TerminalKind::Local
            && let Some(directory) = &self.target
        {
            detail.push('\n');
            detail.push_str(directory);
        }
        crate::app::pane::header(self.index, !self.header_external)
            .relative()
            .min_w_0()
            .overflow_hidden()
            .child(
                ui::connection_address(
                    ("terminal-address", pane_index),
                    match self.kind {
                        TerminalKind::Local => Icon::Local,
                        TerminalKind::Ssh => Icon::Ssh,
                        TerminalKind::Telnet => Icon::Telnet,
                    },
                    match self.kind {
                        TerminalKind::Local => tr(i18n_key::WORKSPACE_LOCAL),
                        TerminalKind::Ssh => "SSH",
                        TerminalKind::Telnet => "Telnet",
                    },
                    address,
                    detail,
                )
                .flex_1()
                .min_w_0(),
            )
            .when(self.production_protected(), |header| {
                header.child(ui::production_badge())
            })
            .when(self.protection_pending(), |header| {
                header.child(ui::protection_pending_badge())
            })
            .children(self.header_notice(cx))
            .when_some(
                self.snapshot
                    .as_deref()
                    .and_then(history_action)
                    .filter(|_| !self.show_final_alternate),
                |header, label| {
                    header.child(
                        ui::icon_button_with_reason(
                            ("bottom", pane_index),
                            Icon::ChevronDown,
                            if label == i18n_key::TERMINAL_NEW_OUTPUT {
                                label
                            } else {
                                i18n_key::TERMINAL_SCROLL_TO_BOTTOM_AND_RESUME_FOLLOWING
                            },
                            (!self.visible || self.chrome_blocked(cx)).then_some(
                                i18n_key::COMMON_FINISH_THE_CURRENT_INPUT_OR_DIALOG_FIRST,
                            ),
                        )
                        .when(label == i18n_key::TERMINAL_NEW_OUTPUT, |button| {
                            button.bg(rgb(ui::colors().selected))
                        })
                        .when(!self.compact_header, |button| {
                            button
                                .w_auto()
                                .px_2()
                                .gap_1()
                                .text_size(px(11.))
                                .child(tr(label))
                        })
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(|this, _, _, cx| {
                            if this.visible && !this.chrome_blocked(cx) {
                                this.send(Command::ScrollToBottom, cx);
                            }
                        })),
                    )
                },
            )
            .child(self.header_actions(cx))
            .child(
                canvas(
                    move |bounds, _, cx| {
                        header_entity.update(cx, |this, cx| {
                            if this.header_bounds != Some(bounds) {
                                this.header_bounds = Some(bounds);
                                if this.menu_open {
                                    cx.notify();
                                }
                            }
                            let threshold = 400.
                                + if this.viewed_run + 1 < this.runs.len() {
                                    60.
                                } else {
                                    0.
                                };
                            let compact = f32::from(bounds.size.width) < threshold;
                            if this.compact_header != compact {
                                this.compact_header = compact;
                                cx.notify();
                            }
                        });
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            )
            .when(focused, |d| {
                d.child(
                    div()
                        .absolute()
                        .left_0()
                        .top_0()
                        .bottom_0()
                        .w(px(2.))
                        .bg(rgb(ui::colors().accent)),
                )
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    if this.visible && !window.default_prevented() && !this.chrome_blocked(cx) {
                        this.focus.focus(window);
                    }
                }),
            )
            .into_any_element()
    }
}

impl Render for TerminalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let entity = cx.entity();
        let paint_entity = entity.clone();
        let pane_index = self.index;
        let mut body = div()
            .id(("terminal-body", self.index))
            .relative()
            .flex_1()
            .min_h_0()
            .overflow_hidden();
        if self.visible && self.window_state.visibility.is_visible() {
            body = body
                .pr(px(ui::SCROLLBAR_WIDTH))
                .when_some(self.hovered_link.as_ref(), |body, link| {
                    let target = match link {
                        rustterm::terminal::TerminalLink::Url(value)
                        | rustterm::terminal::TerminalLink::RemotePath(value) => {
                            value.chars().take(512).collect::<String>()
                        }
                    };
                    let hint = rustterm::trf!(i18n_key::TERMINAL_OPEN_LINK_HINT, target = target);
                    body.tooltip(move |_, cx| cx.new(|_| ui::Tooltip(hint.clone())).into())
                })
                .cursor(if self.hovered_link.is_some() {
                    CursorStyle::PointingHand
                } else {
                    CursorStyle::IBeam
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, event: &MouseDownEvent, window, cx| {
                        let intent = super::input::selection_intent(
                            this.focus.is_focused(window),
                            this.selection_contains(event.position),
                            event.click_count,
                            event.modifiers,
                        );
                        this.focus.focus(window);
                        if this.show_final_alternate {
                            return;
                        }
                        if this.begin_link(event.position, event.modifiers, cx) {
                            window.prevent_default();
                            cx.stop_propagation();
                            return;
                        }
                        let kind = if intent == super::input::SelectionIntent::Preserve {
                            Some(rustterm::terminal::SelectionKind::Character)
                        } else {
                            super::input::local_selection_kind(
                                event.click_count,
                                event.modifiers,
                                this.snapshot.as_ref().is_some_and(|s| s.mouse_reporting),
                                this.viewed_run + 1 < this.runs.len(),
                            )
                        };
                        if let Some(kind) = kind {
                            this.begin_selection_with_intent(event.position, kind, intent, cx);
                            window.prevent_default();
                            cx.stop_propagation();
                        } else {
                            this.mouse(event.position, 0, true, false, event.modifiers, cx);
                        }
                        cx.notify();
                    }),
                )
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(|this, event: &MouseUpEvent, _, cx| {
                        this.mouse(event.position, 0, false, false, event.modifiers, cx);
                    }),
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(|this, event: &MouseDownEvent, window, cx| {
                        if !event.modifiers.shift
                            && !this.show_final_alternate
                            && this.viewed_run + 1 == this.runs.len()
                            && this.snapshot.as_ref().is_some_and(|s| s.mouse_reporting)
                        {
                            this.focus.focus(window);
                            this.mouse(event.position, 2, true, false, event.modifiers, cx);
                        } else {
                            this.open_context_menu(event.position, window, cx);
                        }
                        window.prevent_default();
                        cx.stop_propagation();
                    }),
                )
                .on_mouse_up(
                    MouseButton::Right,
                    cx.listener(|this, event: &MouseUpEvent, _, cx| {
                        this.mouse(event.position, 2, false, false, event.modifiers, cx)
                    }),
                )
                .on_mouse_down(
                    MouseButton::Middle,
                    cx.listener(|this, event: &MouseDownEvent, window, cx| {
                        this.focus.focus(window);
                        if event.modifiers.shift
                            || !this.snapshot.as_ref().is_some_and(|s| s.mouse_reporting)
                        {
                            #[cfg(any(target_os = "linux", target_os = "freebsd"))]
                            this.paste_primary(window, cx);
                        } else {
                            this.mouse(event.position, 1, true, false, event.modifiers, cx);
                        }
                    }),
                )
                .on_mouse_up(
                    MouseButton::Middle,
                    cx.listener(|this, event: &MouseUpEvent, _, cx| {
                        this.mouse(event.position, 1, false, false, event.modifiers, cx)
                    }),
                )
                .on_mouse_up_out(
                    MouseButton::Left,
                    cx.listener(|this, event: &MouseUpEvent, _, cx| {
                        this.mouse(event.position, 0, false, false, event.modifiers, cx);
                    }),
                )
                .on_mouse_up_out(
                    MouseButton::Middle,
                    cx.listener(|this, event: &MouseUpEvent, _, cx| {
                        this.mouse(event.position, 1, false, false, event.modifiers, cx)
                    }),
                )
                .on_mouse_up_out(
                    MouseButton::Right,
                    cx.listener(|this, event: &MouseUpEvent, _, cx| {
                        this.mouse(event.position, 2, false, false, event.modifiers, cx)
                    }),
                )
                .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                    this.update_link_hover(
                        event.position,
                        event.modifiers,
                        event.pressed_button.is_some(),
                        cx,
                    );
                    let button = match event.pressed_button {
                        Some(MouseButton::Left) => 0,
                        Some(MouseButton::Middle) => 1,
                        Some(MouseButton::Right) => 2,
                        _ => 3,
                    };
                    this.mouse(
                        event.position,
                        button,
                        event.pressed_button.is_some(),
                        true,
                        event.modifiers,
                        cx,
                    );
                }))
                .on_scroll_wheel(cx.listener(Self::scroll))
                .child(
                    canvas(
                        move |bounds, window, cx| {
                            entity.update(cx, |this, cx| this.layout_canvas(bounds, window, cx));
                        },
                        move |bounds, _, window, cx| {
                            paint_entity.update(cx, |this, cx| {
                                this.capture_selection_input(window, cx);
                                window.handle_input(
                                    &this.focus,
                                    ElementInputHandler::new(bounds, paint_entity.clone()),
                                    cx,
                                );
                                paint_terminal(this, bounds, window, cx);
                            });
                        },
                    )
                    .size_full(),
                )
                .child(self.history_scrollbar(cx))
                .children(self.render_context_menu(cx).map(gpui::deferred));
            body = body
                .children(self.render_command_guides(cx))
                .children(self.render_command_results())
                .children(self.render_sticky_command(cx));
        } else {
            body = body
                .flex()
                .items_center()
                .justify_center()
                .text_color(rgb(
                    super::colors::OverlayColors::new(&self.settings.theme).muted
                ))
                .text_size(px(12.))
                .child(tr(
                    i18n_key::TERMINAL_THE_TERMINAL_IS_RUNNING_IN_THE_BACKGROUND,
                ));
        }
        let root = div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .size_full()
            .overflow_hidden()
            .bg(rgb(self.settings.theme.background))
            .text_color(rgb(ui::colors().text))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .on_modifiers_changed(cx.listener(
                |this, event: &gpui::ModifiersChangedEvent, window, cx| {
                    if !super::links::link_modifier(event.modifiers) {
                        this.link_press = None;
                    }
                    this.update_link_hover(
                        window.mouse_position(),
                        event.modifiers,
                        this.selection_drag.is_some() || this.mouse_button.is_some(),
                        cx,
                    );
                },
            ))
            .when(!self.header_external, |root| {
                root.child(self.render_header(window, cx))
            })
            .children(self.recovery_banner(cx))
            .children(self.render_transfer(cx))
            .when(self.search_origin.is_some(), |d| {
                // Window resize precedes pane measurement. Respect both constraints
                // so the search input stays usable during a resize or split.
                let viewport = window.viewport_size().width;
                let compact = self
                    .header_bounds
                    .map_or(viewport, |b| b.size.width.min(viewport))
                    < px(520.);
                // Mouse clicks keep the edit and IME composition in place. Tab can
                // still focus each button independently for keyboard activation.
                let query = self.search_input.read(cx).focus_handle();
                let search_button = |button: gpui::Stateful<gpui::Div>| {
                    let query = query.clone();
                    button
                        .tab_index(0)
                        .on_mouse_down(MouseButton::Left, move |_, window, _| {
                            window.prevent_default();
                            query.focus(window);
                        })
                };
                d.child(
                    div()
                        .capture_key_down(cx.listener(Self::search_key))
                        .h(px(ui::SEARCH_HEIGHT))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .px(px(8.))
                        .bg(rgb(ui::colors().raised))
                        .border_b_1()
                        .border_color(rgb(ui::colors().border))
                        .when(!compact, |bar| {
                            bar.child(
                                ui::icon(Icon::Search)
                                    .size(px(14.))
                                    .text_color(rgb(ui::colors().muted)),
                            )
                        })
                        .child(
                            div()
                                .debug_selector(|| "terminal-search-input".into())
                                .flex_1()
                                .min_w_0()
                                .child(self.search_input.clone()),
                        )
                        .child(
                            div()
                                .id(("search-count", pane_index))
                                .max_w(px(if compact { 48. } else { 124. }))
                                .truncate()
                                .text_color(rgb(ui::colors().muted))
                                .text_size(px(10.))
                                .map(|label| {
                                    let text = self.search_status_label(cx);
                                    label.tooltip(ui::hint(text.clone())).child(text)
                                }),
                        )
                        .child(self.render_search_scope(compact, cx))
                        .child(
                            div()
                                .id(("case", pane_index))
                                .debug_selector(|| "terminal-search-case".into())
                                .map(search_button)
                                .h(px(24.))
                                .min_w(px(28.))
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .text_size(px(11.))
                                .text_color(rgb(if self.search_case {
                                    ui::colors().accent
                                } else {
                                    ui::colors().muted
                                }))
                                .when(self.search_case, |d| d.bg(rgb(ui::colors().surface)))
                                .hover(|s| {
                                    s.bg(rgb(ui::colors().surface))
                                        .text_color(rgb(ui::colors().text))
                                })
                                .tooltip(|_, cx| {
                                    cx.new(|_| {
                                        ui::Tooltip(tr(i18n_key::TERMINAL_MATCH_CASE).to_owned())
                                    })
                                    .into()
                                })
                                .child("Aa")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.search_case = !this.search_case;
                                    this.sync_search(cx);
                                    cx.notify();
                                })),
                        )
                        .child(
                            pane_button("prev", pane_index, Icon::ChevronUp)
                                .debug_selector(|| "terminal-search-prev".into())
                                .map(search_button)
                                .on_click(cx.listener(|this, _, _, cx| this.next_match(true, cx))),
                        )
                        .child(
                            pane_button("next", pane_index, Icon::ChevronDown)
                                .debug_selector(|| "terminal-search-next".into())
                                .map(search_button)
                                .on_click(cx.listener(|this, _, _, cx| this.next_match(false, cx))),
                        )
                        .child(
                            pane_button("search-close", pane_index, Icon::Close)
                                .debug_selector(|| "terminal-search-close".into())
                                .tab_index(0)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.close_search(cx);
                                    this.focus.focus(window);
                                    cx.notify();
                                })),
                        ),
                )
            })
            .child(body);
        root.when(!self.header_external, |root| {
            root.children(self.render_menu(cx))
        })
        .children(self.render_paste_preview(cx))
    }
}

pub struct TerminalHeader {
    terminal: gpui::WeakEntity<TerminalView>,
    focus: gpui::FocusHandle,
    _observe: gpui::Subscription,
}

impl Render for TerminalHeader {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = self
            .terminal
            .update(cx, |terminal, cx| {
                (terminal.render_header(window, cx), terminal.render_menu(cx))
            })
            .ok();
        div()
            .track_focus(&self.focus)
            .relative()
            .h(px(ui::PANE_HEADER_HEIGHT))
            .flex_shrink_0()
            .w_full()
            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                let _ = this
                    .terminal
                    .update(cx, |terminal, cx| terminal.key_down(event, window, cx));
            }))
            .when_some(content, |root, (header, menu)| {
                root.child(header).children(menu.map(gpui::deferred))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustterm::terminal::{SearchHighlight, Terminal};

    #[gpui::test]
    fn dismissing_a_notice_does_not_hide_the_next_failed_paste(app: &mut gpui::TestAppContext) {
        use super::super::test_support::{connected_pair, terminal};

        let dir = tempfile::tempdir().unwrap();
        let (session, _peer) = connected_pair();
        let (pane, cx) = terminal(app, session, &dir);
        let fail_paste = |cx: &mut gpui::VisualTestContext| {
            pane.update_in(cx, |view, window, cx| {
                window.activate_window();
                view.paste_text(
                    "x".repeat(rustterm::session::MAX_INPUT_BYTES + 1),
                    window,
                    cx,
                );
            });
            cx.run_until_parked();
        };
        fail_paste(cx);
        let dismiss = cx.debug_bounds("terminal-dismiss-notice").unwrap().center();
        cx.simulate_click(dismiss, Default::default());
        pane.update_in(cx, |_, _, cx| cx.notify());
        cx.run_until_parked();
        pane.update_in(cx, |view, _, cx| assert!(view.header_notice(cx).is_none()));
        fail_paste(cx);
        pane.update_in(cx, |view, _, cx| assert!(view.header_notice(cx).is_some()));
        pane.update_in(cx, |view, _, cx| view.close(cx));
    }

    #[gpui::test]
    fn repeated_failed_command_navigation_shows_the_notice_again(app: &mut gpui::TestAppContext) {
        use super::super::test_support::{connected_pair, terminal};
        use std::time::{Duration, Instant};

        let dir = tempfile::tempdir().unwrap();
        let (session, _peer) = connected_pair();
        let (pane, cx) = terminal(app, session, &dir);
        let navigate = |cx: &mut gpui::VisualTestContext| {
            let version = pane.update_in(cx, |view, window, cx| {
                window.activate_window();
                view.navigate_command(true, false, cx);
                view.snapshot.as_ref().unwrap().version
            });
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                cx.run_until_parked();
                if pane.read_with(cx, |view, _| {
                    view.runs[0].request_snapshot();
                    view.snapshot.as_ref().is_some_and(|s| {
                        s.version != version && s.shell.command_unavailable.is_some()
                    })
                }) {
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "command navigation did not settle"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        navigate(cx);
        let dismiss = cx.debug_bounds("terminal-dismiss-notice").unwrap().center();
        cx.simulate_click(dismiss, Default::default());
        pane.update_in(cx, |view, _, cx| assert!(view.header_notice(cx).is_none()));
        navigate(cx);
        pane.update_in(cx, |view, _, cx| {
            assert!(view.header_notice(cx).is_some());
            view.close(cx);
        });
    }

    #[test]
    fn a_dismissed_shell_warning_returns_only_after_recovery() {
        let mut term = Terminal::new(80, 24, 100);
        let mut notices = super::super::feedback::Notices::default();
        term.navigate_command(true, false);
        let snapshot = term.snapshot();
        let message = notices.header(Some(&snapshot), true).unwrap();
        notices.dismiss(Some(&snapshot));
        term.feed(b"ordinary output");
        let refreshed = term.snapshot();
        notices.retain_warnings(Some(&refreshed));
        assert!(notices.header(Some(&refreshed), true).is_none());
        term.scroll_to_bottom();
        notices.retain_warnings(Some(&term.snapshot()));
        term.navigate_command(true, false);
        let repeated = term.snapshot();
        notices.retain_warnings(Some(&repeated));
        assert_eq!(notices.header(Some(&repeated), true), Some(message));
    }

    #[test]
    fn navigating_to_a_match_on_the_last_row_keeps_history_out_of_canvas_notices() {
        let mut terminal = Terminal::new(12, 3, 32);
        terminal.feed(b"match 0\r\nmatch 1\r\nmatch 2\r\nmatch 3\r\nmatch 4\r\nmatch 5");
        terminal.scroll_to(2);
        terminal.start_search("match".into(), true);
        assert!(terminal.search_step(32).complete);
        assert!(terminal.search_next(true));
        assert!(terminal.search_next(true));
        assert!(terminal.search_next(false));
        for output in [b"".as_slice(), b"\r\nfresh"] {
            terminal.feed(output);
            let snapshot = terminal.snapshot();
            assert!(snapshot.display_offset > 0);
            assert_eq!(snapshot.new_output, !output.is_empty());
            assert_eq!(
                snapshot.lines[2].cells[0].search_highlight,
                Some(SearchHighlight::Current)
            );
            assert!(
                super::super::feedback::Notices::default()
                    .header(Some(&snapshot), true)
                    .is_none()
            );
            assert_eq!(
                history_action(&snapshot),
                Some(if output.is_empty() {
                    i18n_key::TERMINAL_SCROLL_TO_BOTTOM
                } else {
                    i18n_key::TERMINAL_NEW_OUTPUT
                })
            );
        }
        terminal.scroll_to_bottom();
        assert!(history_action(&terminal.snapshot()).is_none());
    }
}
