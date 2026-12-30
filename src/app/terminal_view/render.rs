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
            !self.show_final_alternate
                && !snapshot.search_markers.rows.is_empty()
                && self.is_current_search(&snapshot.search, cx)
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
            let terminal = cx.entity().downgrade();
            let run = self.history_run();
            let query_id = snapshot.search.query_id;
            let markers = snapshot.search_markers.clone();
            bar.with_vertical_markers(markers, move |marker, window, cx| {
                let _ = terminal.update(cx, |view, cx| {
                    if view.history_run() == run
                        && !view.chrome_blocked(cx)
                        && view.snapshot.as_ref().is_some_and(|s| {
                            s.search.query_id == query_id && view.is_current_search(&s.search, cx)
                        })
                    {
                        view.search_input.read(cx).focus_handle().focus(window, cx);
                        view.send(
                            Command::SelectSearchMarker {
                                query_id,
                                line_id: marker.line_id,
                            },
                            cx,
                        );
                    }
                });
            })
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
                .id(("terminal-feedback", self.notices.revision))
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
                            .flex_shrink_1()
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
                        .map(ui::preserve_input_focus)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.notices.dismiss(this.snapshot.as_deref());
                            cx.emit(super::PaneEvent::Activity);
                            cx.notify();
                        })),
                )
                .into_any_element(),
        )
    }

    pub fn render_header(&self, window: &Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        let focused = self.focus.is_focused(window)
            || self.menu_focus.is_focused(window)
            || self.search_focus.contains_focused(window, cx);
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
                        .debug_selector(|| "terminal-scroll-to-bottom".into())
                        .when(!self.compact_header, |button| {
                            button
                                .w_auto()
                                .px_2()
                                .gap_1()
                                .text_size(px(11.))
                                .child(tr(label))
                        })
                        .map(ui::preserve_input_focus)
                        .on_click(cx.listener(|this, _, window, cx| {
                            if this.visible && !this.chrome_blocked(cx) {
                                this.restore_input_focus(window, cx);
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
                                if this.menu.is_some() {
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
                        this.focus.focus(window, cx);
                    }
                }),
            )
            .into_any_element()
    }
}

// GPUI keeps an open tooltip alive across frames. Read the current target
// when it paints, including when output scrolls under a stationary pointer.
struct LinkHint(gpui::WeakEntity<TerminalView>);

impl Render for LinkHint {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(view) = self.0.upgrade() else {
            return div();
        };
        let Some(link) = view.read(cx).hovered_link(cx) else {
            return div();
        };
        let target = match link {
            rustterm::terminal::TerminalLink::Url(value)
            | rustterm::terminal::TerminalLink::RemotePath(value) => {
                value.chars().take(512).collect::<String>()
            }
        };
        ui::tooltip_surface(
            rustterm::trf!(i18n_key::TERMINAL_OPEN_LINK_HINT, target = target),
            window,
        )
    }
}

impl Render for TerminalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let entity = cx.entity();
        let paint_entity = entity.clone();
        let mut body = div()
            .id(("terminal-body", self.index))
            .relative()
            .flex_1()
            .min_h_0()
            .overflow_hidden();
        if self.visible && self.window_state.visibility.is_visible() {
            let hovering_link = self.hovered_link(cx).is_some();
            body = body
                .pr(px(ui::SCROLLBAR_WIDTH))
                .when(self.search_origin.is_some(), |body| {
                    let query = self.search_input.clone();
                    body.capture_any_mouse_down(move |_, window, cx| {
                        // Keep unfinished Find input out of the shell, including on middle-click.
                        if query.read(cx).has_pending_input() {
                            window.prevent_default();
                            cx.stop_propagation();
                        }
                    })
                })
                .when(hovering_link, |body| {
                    let view = entity.downgrade();
                    body.tooltip(move |_, cx| cx.new(|_| LinkHint(view.clone())).into())
                })
                .cursor(if hovering_link {
                    CursorStyle::PointingHand
                } else {
                    CursorStyle::IBeam
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, event: &MouseDownEvent, window, cx| {
                        if this.begin_link(event.position, event.modifiers, cx) {
                            window.prevent_default();
                            cx.stop_propagation();
                            return;
                        }
                        let reports_mouse = this.reports_mouse();
                        let intent = super::input::selection_intent(
                            this.focus.is_focused(window),
                            this.selection_contains(event.position),
                            event.click_count,
                            event.modifiers,
                            reports_mouse,
                        );
                        this.focus.focus(window, cx);
                        if this.show_final_alternate {
                            return;
                        }
                        let kind = if intent == super::input::SelectionIntent::Preserve {
                            Some(rustterm::terminal::SelectionKind::Character)
                        } else {
                            super::input::local_selection_kind(
                                event.click_count,
                                event.modifiers,
                                reports_mouse,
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
                            && this.reports_mouse()
                        {
                            this.focus.focus(window, cx);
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
                        this.focus.focus(window, cx);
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
                .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, window, cx| {
                    this.update_link_hover(
                        event.position,
                        event.modifiers,
                        event.pressed_button.is_some(),
                        cx,
                    );
                    if this.reading_search_results(window) {
                        return;
                    }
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
                .on_scroll(cx.listener(Self::scroll))
                .child(
                    canvas(
                        move |bounds, window, cx| {
                            entity.update(cx, |this, cx| this.layout_canvas(bounds, window, cx));
                            window.insert_hitbox(bounds, gpui::HitboxBehavior::Normal)
                        },
                        move |bounds, hitbox, window, cx| {
                            paint_entity.update(cx, |this, cx| {
                                this.capture_pinch(hitbox, window, cx);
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
            .capture_key_down(cx.listener(Self::capture_key_down))
            .capture_key_up(cx.listener(Self::capture_key_up))
            .on_key_down(cx.listener(Self::key_down))
            .on_modifiers_changed(cx.listener(
                |this, event: &gpui::ModifiersChangedEvent, window, cx| {
                    if let Some(press) = &mut this.link_press {
                        // Releasing Ctrl cancels navigation, but the press can still become a selection.
                        press.update(window.mouse_position(), event.modifiers);
                    }
                    this.update_link_hover(
                        window.mouse_position(),
                        event.modifiers,
                        this.selection_drag.is_some() || this.mouse_buttons.contains(&true),
                        cx,
                    );
                },
            ))
            .when(!self.header_external, |root| {
                root.child(self.render_header(window, cx))
            })
            .children(self.recovery_banner(cx))
            .children(self.render_transfer(cx))
            .when(self.search_origin.is_some(), |root| {
                root.child(self.render_search_bar(window, cx))
            })
            .child(body);
        root.when(!self.header_external, |root| {
            root.children(self.render_menu(cx))
        })
        .children(self.render_paste_preview(window, cx))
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
            .capture_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                let _ = this.terminal.update(cx, |terminal, cx| {
                    terminal.capture_key_down(event, window, cx)
                });
            }))
            .capture_key_up(cx.listener(|this, event: &gpui::KeyUpEvent, window, cx| {
                let _ = this.terminal.update(cx, |terminal, cx| {
                    terminal.capture_key_up(event, window, cx)
                });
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

    fn dismiss_after_repeat(
        cx: &mut gpui::VisualTestContext,
        repeat: impl FnOnce(&mut gpui::VisualTestContext),
    ) {
        let close = "terminal-dismiss-notice";
        let point = cx.debug_bounds(close).unwrap().center();
        cx.simulate_mouse_down(point, MouseButton::Left, Default::default());
        repeat(cx);
        assert!(cx.debug_bounds(close).unwrap().contains(&point));
        cx.simulate_mouse_up(point, MouseButton::Left, Default::default());
        cx.run_until_parked();
        assert!(
            cx.debug_bounds(close).is_some(),
            "dismissed the later notice"
        );
        cx.simulate_click(point, Default::default());
        cx.run_until_parked();
        assert!(cx.debug_bounds(close).is_none());
    }

    #[gpui::test]
    fn clicking_a_search_tick_selects_the_hit_and_keeps_find_ready_for_enter(
        app: &mut gpui::TestAppContext,
    ) {
        use super::super::test_support::{focused_terminal, wait_for_terminal};
        use std::io::Write;

        let dir = tempfile::tempdir().unwrap();
        let (pane, ref mut cx, mut peer) = focused_terminal(app, &dir);
        peer.write_all(format!("hit hit\r\n{}hit", "line\r\n".repeat(300)).as_bytes())
            .unwrap();
        cx.simulate_keystrokes("ctrl-shift-f");
        cx.simulate_input("hit");
        wait_for_terminal(&pane, cx, "search ticks", |view, _| {
            view.snapshot
                .as_ref()
                .is_some_and(|s| s.search.complete && s.search.matches == 3 && s.history_size > 200)
                && !view.resize.is_pending()
        });
        let bounds = pane.read_with(cx, |view, _| view.bounds.unwrap());
        // The user can return to the shell without closing Find. Ordinary
        // track clicks should leave typing there until a result is selected.
        cx.simulate_click(bounds.center(), Default::default());
        let x = bounds.right() + px(ui::SCROLLBAR_WIDTH - 4.);
        cx.simulate_click(gpui::point(x, bounds.center().y), Default::default());
        wait_for_terminal(&pane, cx, "page up on empty track", |view, _| {
            view.snapshot.as_ref().is_some_and(|s| s.display_offset > 0)
        });
        let before = pane.update_in(cx, |view, window, _| {
            assert!(view.focus.is_focused(window));
            let frame = view.snapshot.as_ref().unwrap();
            assert_eq!(frame.search.current, None);
            assert!(frame.display_offset < frame.history_size);
            frame.display_offset
        });
        cx.simulate_click(gpui::point(x, bounds.top() + px(4.)), Default::default());
        wait_for_terminal(&pane, cx, "jump to first hit", |view, _| {
            view.snapshot
                .as_ref()
                .is_some_and(|s| s.display_offset > before)
        });
        pane.update_in(cx, |view, window, cx| {
            let frame = view.snapshot.as_ref().unwrap();
            assert_eq!(frame.search.current, Some(0));
            assert_eq!(frame.display_offset, frame.history_size);
            assert!(view.search_input.read(cx).focus_handle().is_focused(window));
        });
        cx.simulate_keystrokes("enter");
        wait_for_terminal(&pane, cx, "next hit on the same row", |view, _| {
            view.snapshot
                .as_ref()
                .is_some_and(|s| s.search.current == Some(1))
        });
        cx.simulate_keystrokes("escape");
        wait_for_terminal(&pane, cx, "return to the prompt", |view, _| {
            view.search_origin.is_none()
                && view
                    .snapshot
                    .as_ref()
                    .is_some_and(|s| s.display_offset == 0)
        });
        pane.update_in(cx, |view, window, _| assert!(view.focus.is_focused(window)));
    }

    #[gpui::test]
    fn clicking_scroll_to_bottom_keeps_the_terminal_ready_for_typing(
        app: &mut gpui::TestAppContext,
    ) {
        use super::super::test_support::{focused_terminal, wait_for_terminal};
        use std::io::Write;

        let dir = tempfile::tempdir().unwrap();
        let (pane, ref mut cx, mut peer) = focused_terminal(app, &dir);
        peer.write_all(&b"log\r\n".repeat(100)).unwrap();
        wait_for_terminal(&pane, cx, "scrollback", |view, _| {
            view.snapshot.as_ref().is_some_and(|s| s.history_size > 0)
        });
        for keyboard in [true, false] {
            cx.simulate_keystrokes("shift-home");
            wait_for_terminal(&pane, cx, "history", |view, _| {
                view.snapshot.as_ref().is_some_and(|s| s.display_offset > 0)
            });
            if keyboard {
                cx.update(|window, cx| {
                    window.focus_next(cx); // Copy address
                    window.focus_next(cx); // Scroll to bottom
                });
                cx.run_until_parked();
                cx.simulate_keystrokes("enter");
                cx.simulate_event(gpui::KeyUpEvent {
                    keystroke: gpui::Keystroke::parse("enter").unwrap(),
                });
            } else {
                cx.simulate_keystrokes("ctrl-shift-f");
                cx.simulate_input("logX");
                cx.simulate_keystrokes("shift-left");
                cx.update(|window, cx| window.focus_next(cx)); // Match case
                cx.run_until_parked();
                let bottom = cx.debug_bounds("terminal-scroll-to-bottom").unwrap();
                cx.simulate_click(bottom.center(), Default::default());
            }
            wait_for_terminal(&pane, cx, "live prompt", |view, _| {
                view.snapshot
                    .as_ref()
                    .is_some_and(|s| s.display_offset == 0)
            });
            if keyboard {
                cx.update(|window, cx| assert!(pane.read(cx).accepts_text_input(window)));
            } else {
                cx.simulate_input("s");
                pane.read_with(cx, |view, cx| {
                    assert_eq!(view.search_input.read(cx).value(), "logs")
                });
            }
        }
    }

    #[gpui::test]
    fn dismissing_a_notice_does_not_hide_the_next_failed_paste(app: &mut gpui::TestAppContext) {
        use super::super::test_support::focused_terminal;

        let dir = tempfile::tempdir().unwrap();
        let (pane, ref mut cx, _peer) = focused_terminal(app, &dir);
        let status = |cx: &mut gpui::VisualTestContext| {
            pane.read_with(cx, |view, _| (view.status_text(), view.status_color()))
        };
        let normal = status(cx);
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
        assert_ne!(status(cx), normal);
        dismiss_after_repeat(cx, fail_paste);
        assert_eq!(status(cx), normal);
        fail_paste(cx);
        assert_ne!(status(cx), normal);
        pane.update_in(cx, |view, _, cx| assert!(view.header_notice(cx).is_some()));
        pane.update_in(cx, |view, _, cx| view.close(cx));
    }

    #[gpui::test]
    fn a_failed_paste_stays_visible_while_scrolling_until_a_successful_retry(
        app: &mut gpui::TestAppContext,
    ) {
        use super::super::test_support::{focused_terminal, wait_for_terminal};
        use std::io::Write;

        let dir = tempfile::tempdir().unwrap();
        let (pane, ref mut cx, mut peer) = focused_terminal(app, &dir);
        peer.write_all(&b"log\r\n".repeat(100)).unwrap();
        wait_for_terminal(&pane, cx, "scrollback", |view, _| {
            view.snapshot.as_ref().is_some_and(|s| s.history_size > 0)
        });
        let paste = |cx: &mut gpui::VisualTestContext, text| {
            pane.update_in(cx, |view, window, cx| view.paste_text(text, window, cx));
            cx.run_until_parked();
        };
        let notice = "terminal-dismiss-notice";
        paste(cx, "x".repeat(rustterm::session::MAX_INPUT_BYTES + 1));
        assert!(cx.debug_bounds(notice).is_some());
        cx.simulate_keystrokes("shift-home");
        wait_for_terminal(&pane, cx, "history", |view, _| {
            view.snapshot.as_ref().is_some_and(|s| s.display_offset > 0)
        });
        assert!(
            cx.debug_bounds(notice).is_some(),
            "scroll dismissed the failure"
        );
        paste(cx, "ok".to_owned());
        assert!(cx.debug_bounds(notice).is_none());
    }

    #[gpui::test]
    fn repeated_failed_command_navigation_shows_the_notice_again(app: &mut gpui::TestAppContext) {
        use super::super::test_support::{focused_terminal, wait_for_terminal};
        use std::io::Write;

        let dir = tempfile::tempdir().unwrap();
        let (pane, ref mut cx, mut peer) = focused_terminal(app, &dir);
        let navigate = |cx: &mut gpui::VisualTestContext| {
            let previous = pane.update_in(cx, |view, window, cx| {
                window.activate_window();
                view.navigate_command(true, false, cx);
                view.snapshot.as_ref().unwrap().shell.command_unavailable
            });
            wait_for_terminal(&pane, cx, "new navigation warning", |view, _| {
                view.snapshot.as_ref().is_some_and(|s| {
                    s.shell.command_unavailable.is_some() && s.shell.command_unavailable != previous
                })
            });
        };
        navigate(cx);
        dismiss_after_repeat(cx, navigate);
        cx.update(|window, cx| {
            assert!(
                pane.read(cx).focus.is_focused(window),
                "dismiss interrupted shell input"
            )
        });
        navigate(cx);
        let close = "terminal-dismiss-notice";
        let point = cx.debug_bounds(close).unwrap().center();
        cx.simulate_mouse_down(point, MouseButton::Left, Default::default());
        peer.write_all(b"ordinary output").unwrap();
        wait_for_terminal(&pane, cx, "ordinary output", |view, _| {
            view.snapshot.as_ref().is_some_and(|s| s.has_content)
        });
        assert!(cx.debug_bounds(close).unwrap().contains(&point));
        cx.simulate_mouse_up(point, MouseButton::Left, Default::default());
        cx.run_until_parked();
        assert!(cx.debug_bounds(close).is_none());
        pane.update_in(cx, |view, _, cx| view.close(cx));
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
        notices.update_warnings(Some(&snapshot), Some(&refreshed));
        assert!(notices.header(Some(&refreshed), true).is_none());
        term.scroll_to_bottom();
        let recovered = term.snapshot();
        notices.update_warnings(Some(&refreshed), Some(&recovered));
        term.navigate_command(true, false);
        let repeated = term.snapshot();
        notices.update_warnings(Some(&recovered), Some(&repeated));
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
