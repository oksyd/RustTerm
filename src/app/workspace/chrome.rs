pub(in crate::app::workspace) mod tab_drag;

use super::menus::{Menu, MenuAction};
use super::tab_groups::TabGroup;
use super::tab_windows::SessionWindow;
use super::{Tab, Workspace};
use crate::app::pane::{Pane, PaneEvent};
use crate::app::route_labels::RouteLabels;
use crate::app::ui;
use crate::app::ui::{Icon, icon, icon_button};
use crate::app::window_controls;
use crate::app::window_frame::WindowFrame;
use gpui::prelude::*;
use gpui::{
    AnyElement, App, Context, Decorations, Div, MouseButton, MouseDownEvent, Stateful, Window,
    WindowControlArea, div, px, rgb, rgba,
};
use rustterm::config::{Connection, Group, Uuid};
use rustterm::i18n::messages as i18n_key;
use rustterm::i18n::tr;
use std::{cell::RefCell, collections::HashMap, rc::Rc};

use super::menus::APPLICATION_MENUS;

#[derive(Default)]
pub(super) struct TabDetails {
    pub(super) lines: Vec<String>,
    pub(super) database: super::connection_labels::SessionDatabase,
    pub(super) group_line: Option<usize>,
    pub(super) directory_line: Option<usize>,
}

impl Tab {
    fn additional_panes(&self) -> Option<String> {
        self.layout.is_split().then(|| {
            rustterm::trf!(
                i18n_key::WORKSPACE_ADDITIONAL_TAB_COUNT,
                count = self.layout.pane_ids().count().saturating_sub(1)
            )
        })
    }
}

fn pane_icon(pane: Option<&Pane>, cx: &App) -> Icon {
    match pane {
        Some(Pane::Redis(_)) => Icon::Redis,
        Some(Pane::Pve(_) | Pane::PveConsole(_)) => Icon::Pve,
        Some(Pane::Elasticsearch(_)) => Icon::Elasticsearch,
        Some(Pane::Database(view)) => Icon::for_sql_engine(view.read(cx).engine()),
        Some(Pane::Rdp(_)) => Icon::Desktop,
        Some(Pane::Pending(_) | Pane::Terminal(_)) | None => Icon::Terminal,
    }
}

fn native_window_control(button: Stateful<Div>, area: WindowControlArea) -> Stateful<Div> {
    button.when(cfg!(target_os = "windows"), |button| {
        button
            .window_control_area(area)
            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                // Keep native hover hit testing (including Snap Layouts), while
                // our click handler performs the action exactly once.
                window.prevent_default();
                cx.stop_propagation();
            })
    })
}

const TITLEBAR_BUTTON_WIDTH: f32 = 38.;
const TITLEBAR_BRAND_WIDTH: f32 = 150.;
const TITLEBAR_BUTTON_VISUAL_SIZE: f32 = 28.;
const WINDOW_CONTROL_GAP: f32 = 12.;
const TITLEBAR_RIGHT_PADDING: f32 = 8.;

pub(super) fn window_controls_width(window: &Window) -> f32 {
    if !cfg!(windows) && !matches!(window.window_decorations(), Decorations::Client { .. }) {
        return 0.;
    }
    let controls = window.window_controls();
    TITLEBAR_BUTTON_WIDTH
        * (1 + usize::from(controls.minimize)
            + usize::from(controls.maximize || window.is_fullscreen())) as f32
}

fn titlebar_button(
    id: &'static str,
    glyph: Icon,
    label: &'static str,
    danger: bool,
) -> Stateful<Div> {
    let hover_background = if danger {
        ui::colors().danger_bg
    } else {
        ui::colors().hover
    };
    let hover_foreground = if danger {
        ui::colors().danger
    } else {
        ui::colors().text
    };
    // Keep the full caption hit area, including Windows' native Max hit test.
    // Only the visual background is circular; corner clicks still work.
    div()
        .id(id)
        .group("titlebar-button")
        .relative()
        .occlude()
        .w(px(TITLEBAR_BUTTON_WIDTH))
        .h_full()
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .tab_index(0)
        .cursor_pointer()
        .rounded(px(6.))
        .border_1()
        .border_color(rgba(0))
        .focus(|style| style.border_color(rgb(ui::colors().accent)))
        .tooltip(move |_, cx| cx.new(|_| ui::Tooltip(tr(label).to_owned())).into())
        .child(
            div()
                .size(px(TITLEBAR_BUTTON_VISUAL_SIZE))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .bg(rgb(ui::colors().raised))
                .group_hover("titlebar-button", move |style| {
                    style.bg(rgb(hover_background))
                })
                .child(
                    icon(glyph)
                        .text_color(rgb(ui::colors().muted))
                        .group_hover("titlebar-button", move |style| {
                            style.text_color(rgb(hover_foreground))
                        }),
                ),
        )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TabAppearance {
    Inactive,
    Active,
    Preview,
}

#[derive(Clone, Copy)]
struct ReadyPulse {
    progress: f32,
    intensity: f32,
}

impl ReadyPulse {
    fn new(progress: f32) -> Self {
        // A short rise and a soft return, both with zero velocity at the peak.
        let t = (progress * 5.).min((1. - progress) * 1.25);
        Self {
            progress,
            intensity: t * t * (3. - 2. * t),
        }
    }

    fn underline(self) -> Div {
        let shine = rgb(0xffffff);
        let glint = div()
            .debug_selector(|| "connection-ready-glint".into())
            .absolute()
            .left(gpui::relative(0.6 * self.progress))
            .w(gpui::relative(0.4))
            .h_full()
            .flex()
            .children([90., 270.].map(|angle| {
                div().flex_1().h_full().bg(gpui::linear_gradient(
                    angle,
                    gpui::linear_color_stop(shine.opacity(0.), 0.),
                    gpui::linear_color_stop(shine.opacity(0.8 * self.intensity), 1.),
                ))
            }));
        // GPUI paints borders over children. Keep the reserved border space
        // and paint the moving underline there only while the pulse is visible.
        div()
            .absolute()
            .bottom(px(-2.))
            .left_0()
            .right_0()
            .h(px(2.))
            .bg(rgb(ui::colors().accent))
            .child(glint)
    }
}

fn tab_icon(glyph: Icon, active: bool, pulse: Option<ReadyPulse>) -> AnyElement {
    let icon = icon(glyph)
        .when(matches!(glyph, Icon::Shield), |icon| {
            icon.text_color(rgb(ui::colors().warning))
        })
        .when(
            active && matches!(glyph, Icon::Terminal | Icon::Ssh | Icon::SplitHorizontal),
            |icon| icon.text_color(rgb(ui::colors().accent)),
        );
    let Some(pulse) = pulse else {
        return icon.into_any_element();
    };
    // Keep the glyph's original layout and the production shield's warning color.
    let scale = 1. + 0.09 * pulse.intensity;
    div()
        .relative()
        .size(px(14.))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .child(
            div()
                .debug_selector(|| "connection-ready".into())
                .absolute()
                .size(px(22. + 4. * pulse.progress))
                .rounded_full()
                .bg(rgb(ui::colors().success).opacity(0.26 * pulse.intensity)),
        )
        .child(icon.with_transformation(gpui::Transformation::scale(gpui::size(scale, scale))))
        .into_any_element()
}

#[derive(Default)]
enum StripPress {
    #[default]
    Idle,
    Held {
        event: MouseDownEvent,
        closing: Option<Rc<[usize]>>,
        _escape: gpui::Subscription,
    },
    Cancelled,
}

type ButtonPress = Rc<RefCell<StripPress>>;

impl StripPress {
    fn release(self, closing: Option<&[usize]>) -> Option<MouseDownEvent> {
        // A split can finish opening without moving the tab.
        match self {
            Self::Held {
                event,
                closing: panes,
                ..
            } if panes.as_deref() == closing => Some(event),
            _ => None,
        }
    }
}

fn cancel_press_on_escape(
    press: &ButtonPress,
    window: &Window,
    cx: &mut App,
) -> gpui::Subscription {
    let host = window.window_handle();
    let press = Rc::downgrade(press);
    cx.intercept_keystrokes(move |event, window, cx| {
        // Ctrl may still be down when cancelling a click during tab preview.
        if window.window_handle() == host
            && event.keystroke.key == "escape"
            && let Some(press) = press.upgrade()
            && !cx.has_active_drag()
        {
            press.replace(StripPress::Cancelled);
            window.refresh();
            window.prevent_default();
            cx.stop_propagation();
        }
    })
}

fn button_press(button: MouseButton, window: &mut Window, cx: &App) -> ButtonPress {
    let key = if button == MouseButton::Left {
        "left-press"
    } else {
        "middle-press"
    };
    let press = window.with_global_id(key.into(), |id, window| {
        window.with_element_state(id, |press: Option<ButtonPress>, _| {
            let press = press.unwrap_or_default();
            (press.clone(), press)
        })
    });
    if !window.is_window_active() || cx.has_active_drag() {
        press.take();
    } else if button == MouseButton::Left && matches!(*press.borrow(), StripPress::Cancelled) {
        // GPUI still remembers mouse-down until release. Moving after
        // Escape must not turn a cancelled click into a tab drag.
        let cancelled = press.clone();
        window.on_mouse_event(move |event: &gpui::MouseMoveEvent, phase, _, cx| {
            if phase.capture()
                && event.pressed_button == Some(MouseButton::Left)
                && matches!(*cancelled.borrow(), StripPress::Cancelled)
            {
                cx.stop_propagation();
            }
        });
    }
    press
}

/// A keypress suppresses GPUI hover. Match mouse releases against the
/// pressed control's current hitbox, leaving keyboard and touch to GPUI.
fn strip_click(
    button: MouseButton,
    closing: Option<Rc<[usize]>>,
    activate: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> impl FnOnce(Stateful<Div>) -> Stateful<Div> {
    let activate = Rc::new(activate);
    move |element| {
        let target = gpui::canvas(
            |bounds, window, _| window.insert_hitbox(bounds, gpui::HitboxBehavior::Normal),
            {
                let activate = activate.clone();
                move |_, hitbox: gpui::Hitbox, window: &mut Window, cx: &mut App| {
                    let press = button_press(button, window, cx);
                    let down = press.clone();
                    let panes = closing.clone();
                    let id = hitbox.id;
                    window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                        if phase.bubble() && event.button == button && id.is_hovered(window) {
                            down.replace(StripPress::Held {
                                event: event.clone(),
                                closing: panes.clone(),
                                _escape: cancel_press_on_escape(&down, window, cx),
                            });
                        }
                    });
                    let mut released = None;
                    window.on_mouse_event(move |event: &gpui::MouseUpEvent, phase, window, cx| {
                        if phase.capture() {
                            released = press.take().release(closing.as_deref());
                        } else if let Some(down) = released.take()
                            && event.button == button
                            && !cx.has_active_drag()
                            && hitbox.is_hovered_at(event.position, window)
                        {
                            let click = gpui::MouseClickEvent {
                                down,
                                up: event.clone(),
                            };
                            activate(&gpui::ClickEvent::Mouse(click), window, cx);
                        }
                    });
                }
            },
        );
        element
            .when(button == MouseButton::Left, |element| {
                element.on_click(move |event, window, cx| {
                    if !matches!(event, gpui::ClickEvent::Mouse(_)) {
                        activate(event, window, cx);
                    }
                })
            })
            .child(target.absolute().inset_0())
    }
}

impl SessionWindow {
    // Traverse folded groups without changing the saved layout or activating a pane.
    fn group_folded(&self, group: &TabGroup) -> bool {
        group
            .profile
            .is_some_and(|id| self.collapsed_tab_groups.contains(&id))
            && !self
                .history
                .preview()
                .is_some_and(|id| group.tabs.contains(&id))
    }
}

impl Workspace {
    fn titlebar_brand(&self, menu: Option<Menu>, cx: &Context<Self>) -> Stateful<Div> {
        div()
            .id("application-menu")
            .debug_selector(|| "application-menu".into())
            .h(px(TITLEBAR_BUTTON_VISUAL_SIZE))
            .px(px(7.))
            .gap(px(6.))
            .flex_shrink_0()
            .flex()
            .items_center()
            .rounded(px(6.))
            .border_1()
            .border_color(rgba(0))
            .child(
                icon(Icon::Logo)
                    .size(px(16.))
                    .text_color(rgb(ui::colors().brand)),
            )
            .child("RustTerm")
            .when(!self.lock_screen.locked, |button| {
                button
                    .occlude()
                    .tab_index(0)
                    .cursor_pointer()
                    .when(menu.is_some(), |button| {
                        button.bg(rgb(ui::colors().selected))
                    })
                    .hover(|s| {
                        s.bg(rgb(ui::colors().hover))
                            .text_color(rgb(ui::colors().text))
                    })
                    .focus(|s| s.border_color(rgb(ui::colors().accent)))
                    .tooltip(|_, cx| {
                        cx.new(|_| ui::Tooltip(tr(i18n_key::WORKSPACE_APPLICATION_MENU).to_owned()))
                            .into()
                    })
                    .on_mouse_down(MouseButton::Left, |_, window, cx| {
                        window.prevent_default();
                        cx.stop_propagation();
                    })
                    .on_click(cx.listener(|this, _, window, cx| {
                        cx.stop_propagation();
                        this.toggle_menu(this.application_menu().unwrap_or(Menu::File), window, cx);
                    }))
                    .child(
                        icon(if menu.is_some() {
                            Icon::ChevronUp
                        } else {
                            Icon::ChevronDown
                        })
                        .size(px(12.))
                        .text_color(rgb(ui::colors().muted)),
                    )
            })
    }

    pub(super) fn caption_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.lock_screen.locked && self.dismiss_menu(window, cx).is_some() {
            window.refresh();
        }
        // Ancestor focus handlers prevent Windows' default caption action.
        // Own the gesture once, then hand movement to the native move loop.
        window.prevent_default();
        cx.stop_propagation();
        let accepted = if event.click_count == 2 {
            window_controls::toggle_size(window)
        } else {
            window_controls::start_move(window)
        };
        if !accepted {
            self.primary
                .state
                .record("window-caption-request-failed", 0);
        }
    }

    pub(super) fn render_titlebar(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // GPUI's Windows backend reports Server even with its caption hidden.
        // Keep its native resize frame/shadow, but draw our own title and controls.
        let controls_width = window_controls_width(window);
        let custom_titlebar = controls_width > 0.;
        let frame = WindowFrame::new(window);
        let corners = frame.corners;
        let application_menu = self.application_menu().filter(|_| !self.lock_screen.locked);
        let show_tabs = !self.lock_screen.locked && application_menu.is_none();
        let width = f32::from(frame.content_size(window.viewport_size()).width);
        let show_settings = !self.lock_screen.locked;
        let actions_width = TITLEBAR_RIGHT_PADDING
            + controls_width
            + if show_settings {
                TITLEBAR_BUTTON_WIDTH
            } else {
                0.
            }
            + if show_settings && custom_titlebar {
                WINDOW_CONTROL_GAP
            } else {
                0.
            };
        let mut bar = div()
            .relative()
            .h(px(ui::TITLE_HEIGHT))
            .flex_shrink_0()
            .flex()
            .items_center()
            .bg(rgb(ui::colors().chrome))
            .rounded_tl(corners.top_left)
            .rounded_tr(corners.top_right)
            .border_b_1()
            .border_color(rgb(ui::colors().border))
            .text_size(px(12.))
            .text_color(rgb(ui::colors().muted))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    if !this.lock_screen.locked && this.dismiss_menu(window, cx).is_some() {
                        window.prevent_default();
                        window.refresh();
                    }
                }),
            )
            .child(
                div()
                    .id("window-title")
                    .absolute()
                    .inset_0()
                    .when(cfg!(target_os = "windows"), |title| {
                        title.child(
                            div()
                                .id("window-drag-region")
                                .absolute()
                                .left_0()
                                .right_0()
                                .bottom_0()
                                // Leave the top sizing band to Windows while floating.
                                .top(px(if window.is_maximized() || window.is_fullscreen() {
                                    0.
                                } else {
                                    8.
                                }))
                                .window_control_area(WindowControlArea::Drag)
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(Self::caption_mouse_down),
                                ),
                        )
                    })
                    .when(custom_titlebar && !cfg!(target_os = "windows"), |title| {
                        title
                            .on_mouse_down(MouseButton::Left, cx.listener(Self::caption_mouse_down))
                    })
                    .on_mouse_down(MouseButton::Right, move |event, window, _| {
                        if custom_titlebar && !cfg!(target_os = "windows") {
                            window.show_window_menu(event.position);
                        }
                    }),
            )
            .child(
                div()
                    .h_full()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .pl(px(6.))
                    .when(show_tabs, |slot| slot.w(px(TITLEBAR_BRAND_WIDTH)))
                    .child(self.titlebar_brand(application_menu, cx)),
            );
        if let Some(selected) = application_menu {
            let mut categories = div()
                .id("application-menu-bar")
                .relative()
                .h_full()
                .flex()
                .flex_shrink_0()
                .occlude();
            for (index, (category, label)) in APPLICATION_MENUS.into_iter().enumerate() {
                categories = categories.child(
                    div()
                        .id(("titlebar-menu-category", index))
                        .relative()
                        .h_full()
                        .flex_shrink_0()
                        .px(px(12.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .text_color(rgb(if selected == category {
                            ui::colors().text
                        } else {
                            ui::colors().muted
                        }))
                        .when(selected == category, |button| {
                            button.bg(rgb(ui::colors().selected))
                        })
                        .hover(|style| {
                            style
                                .bg(rgb(ui::colors().hover))
                                .text_color(rgb(ui::colors().text))
                        })
                        .on_hover(cx.listener(move |this, hovered, window, cx| {
                            if *hovered && this.application_menu().is_some() {
                                this.switch_application_menu(category, window, cx);
                            }
                        }))
                        .on_mouse_down(MouseButton::Left, |_, window, cx| {
                            window.prevent_default();
                            cx.stop_propagation();
                        })
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.toggle_menu(category, window, cx);
                        }))
                        .child(tr(label))
                        .child(self.menu_button_bounds(category, cx)),
                );
            }
            bar = bar.child(categories);
        }
        if show_tabs {
            bar = bar
                .child(self.render_tabs(
                    (width - TITLEBAR_BRAND_WIDTH - actions_width - 24.).max(0.),
                    window,
                    cx,
                ))
                .child(div().w(px(24.)).h_full().flex_shrink_0());
        } else {
            bar = bar.child(div().flex_1());
        }
        let mut actions = div()
            .id("titlebar-actions")
            .relative()
            .h_full()
            .flex_shrink_0()
            .flex()
            .items_center()
            .pr(px(TITLEBAR_RIGHT_PADDING));
        if show_settings {
            actions = actions.child(
                ui::icon_button_with_size(
                    "titlebar-settings",
                    Icon::Settings,
                    i18n_key::WORKSPACE_SETTINGS_CTRL_COMMA,
                    18.,
                )
                .debug_selector(|| "titlebar-settings".into())
                .map(ui::preserve_input_focus)
                .relative()
                .occlude()
                .w(px(TITLEBAR_BUTTON_WIDTH))
                .h_full()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(|this, _, window, cx| {
                    cx.stop_propagation();
                    this.menu_action(MenuAction::Settings, window, cx);
                })),
            );
        }
        if custom_titlebar {
            if show_settings {
                actions = actions.child(div().w(px(WINDOW_CONTROL_GAP)).h_full().flex_shrink_0());
            }
            actions = self.add_window_controls(actions, window, cx);
        }
        bar.child(actions).into_any_element()
    }
    pub(super) fn add_window_controls(
        &self,
        mut actions: Stateful<Div>,
        window: &Window,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let controls = window.window_controls();
        let show_minimize = controls.minimize;
        let show_maximize = controls.maximize || window.is_fullscreen();
        if show_minimize {
            actions = actions.child(
                titlebar_button(
                    "window-minimize",
                    Icon::Minimize,
                    i18n_key::WORKSPACE_MINIMIZE,
                    false,
                )
                .map(|button| native_window_control(button, WindowControlArea::Min))
                .on_click(|_, window, cx| {
                    cx.stop_propagation();
                    window.minimize_window();
                }),
            );
        }
        if show_maximize {
            let (glyph, label) = if window.is_fullscreen() {
                (Icon::ExitFullscreen, i18n_key::WORKSPACE_EXIT_FULLSCREEN)
            } else if window.is_maximized() {
                (Icon::Restore, i18n_key::WORKSPACE_RESTORE_WINDOW)
            } else {
                (Icon::Maximize, i18n_key::WORKSPACE_MAXIMIZE_WINDOW)
            };
            actions = actions.child(
                titlebar_button("window-maximize", glyph, label, false)
                    .map(|button| native_window_control(button, WindowControlArea::Max))
                    .on_click(cx.listener(|this, _, window, cx| {
                        cx.stop_propagation();
                        if !window_controls::toggle_size(window) {
                            this.primary.state.record("window-size-request-failed", 0);
                        }
                    })),
            );
        }
        actions = actions.child(
            titlebar_button(
                "window-close",
                Icon::Close,
                i18n_key::WORKSPACE_CLOSE_WINDOW,
                true,
            )
            .map(|button| native_window_control(button, WindowControlArea::Close))
            .on_click(cx.listener(|this, _, window, cx| {
                cx.stop_propagation();
                if this.request_window_close(window, cx) {
                    window.remove_window();
                }
            })),
        );
        actions
    }
    pub(super) fn workspace_tab_title(&self, tab: &Tab) -> String {
        let mut title = self
            .pane_display_name(tab.focused)
            .unwrap_or_else(|| tab.title.clone());
        if let Some(count) = tab.additional_panes() {
            title.push(' ');
            title.push_str(&count);
        }
        title
    }

    pub(super) fn sync_session_title(&self, window: &mut Window) {
        if self.lock_screen.locked {
            return;
        }
        let title = self.host(window).selected().map_or_else(
            || "RustTerm".to_owned(),
            |tab| format!("{} — RustTerm", self.workspace_tab_title(tab)),
        );
        window.set_window_title(&title);
    }
    /// Clip the profile name independently so the live SSH session number stays visible.
    pub(super) fn session_label(&self, id: usize, fallback: &str) -> Div {
        let name = self
            .pane_profiles
            .get(&id)
            .map_or(fallback, |profile| &profile.name);
        let (name, suffix) = match self.session_names.alias(id) {
            Some(alias) => (alias, String::new()),
            None => (name, self.session_names.suffix(id)),
        };
        div()
            .min_w_0()
            .flex()
            .items_center()
            .overflow_hidden()
            .child(div().min_w_0().truncate().child(name.to_owned()))
            .when(self.pane_profiles.previous_target(id), |label| {
                label.child(
                    div()
                        .flex_shrink_0()
                        .ml_1()
                        .text_color(rgb(ui::colors().muted))
                        .child(tr(i18n_key::WORKSPACE_PREVIOUS_TARGET)),
                )
            })
            .when(!suffix.is_empty(), |label| {
                label.child(
                    div()
                        .flex_shrink_0()
                        .debug_selector(|| "session-number".into())
                        .child(suffix),
                )
            })
    }

    pub(super) fn pane_protected(&self, id: usize, cx: &App) -> bool {
        matches!(self.panes.get(&id), Some(Pane::Terminal(view)) if view.read(cx).production_protected())
    }

    pub(super) fn pane_label(&self, pane: usize, title: &str, show_protection: bool) -> Div {
        self.session_label(pane, title)
            .flex_1()
            .when(show_protection, |label| label.child(ui::production_badge()))
    }

    pub(super) fn workspace_tab_label(&self, tab: &Tab, show_protection: bool) -> AnyElement {
        self.pane_label(tab.focused, &tab.title, show_protection)
            .when_some(tab.additional_panes(), |label, count| {
                label.child(
                    div()
                        .flex_shrink_0()
                        .ml(px(5.))
                        .text_color(rgb(ui::colors().muted))
                        .child(count),
                )
            })
            .into_any_element()
    }

    pub(super) fn tab_hint(
        id: usize,
        fallback: String,
        cx: &Context<Self>,
    ) -> impl Fn(&mut Window, &mut App) -> gpui::AnyView + use<> {
        let owner = cx.weak_entity();
        move |_, cx| {
            let text = owner
                .upgrade()
                .and_then(|owner| owner.read(cx).tab_tooltip(id, cx))
                .unwrap_or_else(|| fallback.clone());
            cx.new(|_| ui::Tooltip(text)).into()
        }
    }

    pub(super) fn tab_group_paths(&self) -> HashMap<Uuid, String> {
        Group::tree(&self.config.groups)
            .into_iter()
            .map(|node| (node.group.id, node.path))
            .collect()
    }

    /// Never attach a newly saved route to a session that is still using the old one.
    pub(super) fn session_description(
        &self,
        pane: usize,
        profile: &rustterm::config::Profile,
        routes: &RouteLabels<'_>,
    ) -> String {
        if self.pane_profiles.saved_target(pane) {
            super::connection_labels::describe_profile(profile, routes)
        } else {
            super::connection_labels::describe(&profile.connection)
        }
    }

    pub(super) fn tab_details(
        &self,
        pane: usize,
        groups: Option<&HashMap<Uuid, String>>,
        routes: &RouteLabels<'_>,
        cx: &App,
    ) -> TabDetails {
        let mut details = TabDetails::default();
        if let Some(profile) = self.pane_profiles.get(&pane) {
            if let Some(groups) = groups {
                details.lines.extend(self.original_name_if_aliased(pane));
                if let Some(path) = profile.group.and_then(|group| groups.get(&group)) {
                    details.group_line = Some(details.lines.len());
                    details.lines.push(path.clone());
                }
            }
            if self.pane_profiles.previous_target(pane) || groups.is_some() {
                if let Some(view) = self.panes.get(&pane) {
                    details.database = super::connection_labels::SessionDatabase::selected(
                        view,
                        &profile.connection,
                        cx,
                    );
                }
                let display = details.database.display(profile);
                details
                    .lines
                    .push(self.session_description(pane, &display, routes));
            }
            if (groups.is_some() || !matches!(profile.connection, Connection::Local(_)))
                && let Some(path) = self.session_directory(pane, &profile.connection, cx)
            {
                details.directory_line = Some(details.lines.len());
                details.lines.push(path);
            }
        }
        details
    }

    /// Read directory changes on demand, without polling in the tab strip.
    pub(super) fn tab_tooltip(&self, id: usize, cx: &gpui::App) -> Option<String> {
        let tab = self.all_tabs().find(|tab| tab.id == id)?;
        let mut lines = Vec::new();
        let groups = self.tab_group_paths();
        let routes = RouteLabels::new(&self.config);
        for pane in tab.layout.pane_ids() {
            let mut line = self
                .pane_display_name(pane)
                .unwrap_or_else(|| tab.title.clone());
            if self.pane_protected(pane, cx) {
                line.push_str(" · ");
                line.push_str(tr(i18n_key::CONNECTIONS_PRODUCTION));
            }
            for detail in self.tab_details(pane, Some(&groups), &routes, cx).lines {
                line.push_str(" · ");
                line.push_str(&detail);
            }
            if tab.layout.is_split() {
                line.insert_str(0, if pane == tab.focused { "› " } else { "   " });
            }
            lines.push(line);
        }
        let name = lines.join("\n");
        Some(if lines.len() == 1 {
            rustterm::trf!(i18n_key::WORKSPACE_WORKSPACE_NAME, name = name)
        } else {
            let count = rustterm::trf!(i18n_key::WORKSPACE_PANE_COUNT, count = lines.len());
            format!("{count}\n{name}")
        })
    }

    // Keep the editor focused through mouse-down. A paste can finish before
    // release, and dragging or explicitly closing a tab has its own handler.
    pub(super) fn tab_activation(
        cx: &Context<Self>,
        activate: impl Fn(&mut Self, &gpui::ClickEvent, &mut Window, &mut Context<Self>) + 'static,
    ) -> impl FnOnce(Stateful<Div>) -> Stateful<Div> {
        let on_click = cx.listener(move |this, event, window, cx| {
            if !this.input_composing(window, cx) {
                activate(this, event, window, cx);
            }
        });
        move |button| {
            ui::preserve_input_focus(button).map(strip_click(MouseButton::Left, None, on_click))
        }
    }

    fn ready_pulse(&self, pane: usize, window: &Window, cx: &App) -> Option<ReadyPulse> {
        let entry = self.panes.mounted(pane)?;
        let t = entry
            .ui
            .attempt
            .as_ref()?
            .quick_progress(cx.background_executor().now())?;
        if !entry.pane.is_running(cx)
            || !crate::app::connection_progress::animations_allowed(window, cx)
        {
            return None;
        }
        window.request_animation_frame();
        Some(ReadyPulse::new(t))
    }

    fn render_workspace_tab(
        &self,
        tab: &Tab,
        appearance: TabAppearance,
        group: Option<(Uuid, u32)>,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let id = tab.id;
        let active = appearance == TabAppearance::Active;
        let pulse = if active {
            self.ready_pulse(tab.focused, window, cx)
        } else {
            None
        };
        let leaves: Rc<[usize]> = tab.layout.pane_ids().collect();
        let activity = self.tab_activity_color(&leaves, cx);
        let protected = self.pane_protected(tab.focused, cx);
        let glyph = if tab.layout.is_split() && protected {
            Icon::Shield
        } else if tab.layout.is_split() {
            Icon::SplitHorizontal
        } else {
            self.pane_profiles
                .get(&tab.focused)
                .map(|profile| Icon::for_connection(&profile.connection))
                .unwrap_or_else(|| pane_icon(self.panes.get(&tab.focused), cx))
        };
        let title = self.workspace_tab_title(tab);
        let element = div()
            .id(("tab", id))
            .group("workspace-tab")
            .relative()
            .occlude()
            .h_full()
            .debug_selector(move || match appearance {
                TabAppearance::Active => "active-workspace-tab".into(),
                TabAppearance::Preview => "preview-workspace-tab".into(),
                TabAppearance::Inactive => format!("workspace-tab-{id}"),
            })
            .w(px(MAX_TAB_WIDTH))
            .min_w(px(MIN_TAB_WIDTH))
            .px(px(12.))
            .flex()
            .items_center()
            .gap(px(8.))
            .cursor_pointer()
            .bg(rgb(match appearance {
                TabAppearance::Active => ui::colors().bg,
                TabAppearance::Preview => ui::colors().selected,
                TabAppearance::Inactive => ui::colors().chrome,
            }))
            .border_b_2()
            .border_color(if active && pulse.is_none() {
                rgb(ui::colors().accent)
            } else {
                rgba(0)
            })
            .text_color(rgb(if appearance != TabAppearance::Inactive {
                ui::colors().text
            } else {
                ui::colors().muted
            }))
            .hover(|s| s.bg(rgb(ui::colors().hover)))
            .tooltip(Self::tab_hint(id, title.clone(), cx))
            .when(appearance == TabAppearance::Preview, |tab| {
                tab.child(
                    div()
                        .absolute()
                        .inset(px(3.))
                        .rounded(px(4.))
                        .border_1()
                        .border_color(rgb(ui::colors().accent)),
                )
            })
            .when_some(pulse, |tab, pulse| tab.child(pulse.underline()))
            .child(tab_icon(glyph, active, pulse))
            .child(self.workspace_tab_label(tab, protected && !tab.layout.is_split()))
            .when_some(activity, |d, color| {
                d.child(
                    div()
                        .debug_selector(move || format!("tab-activity-{id}"))
                        .size(px(5.))
                        .flex_shrink_0()
                        .rounded_full()
                        .bg(rgb(color)),
                )
            })
            .map(Self::tab_activation(cx, move |this, _, window, cx| {
                this.select_hosted_tab(id, window, cx);
            }))
            .capture_any_mouse_down(|event, window, _| {
                if event.button == MouseButton::Middle {
                    window.prevent_default();
                }
            })
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                    this.open_tab_menu(id, event.position, window, cx);
                    window.prevent_default();
                    cx.stop_propagation();
                }),
            )
            .when(tab.pinned, |d| {
                d.child(
                    div()
                        .size(px(24.))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            icon(Icon::Pin)
                                .size(px(12.))
                                .text_color(rgb(ui::colors().muted)),
                        ),
                )
            })
            .when(!tab.pinned, |d| {
                let close = |button| {
                    let ids = leaves.clone();
                    strip_click(
                        button,
                        Some(ids.clone()),
                        cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            if button == MouseButton::Middle {
                                this.dismiss_menu(window, cx);
                            }
                            this.confirm_hosted_close(ids.to_vec(), window, cx);
                        }),
                    )
                };
                d.map(close(MouseButton::Middle)).child(
                    icon_button(
                        ("tab-close", id),
                        Icon::Close,
                        i18n_key::WORKSPACE_CLOSE_WORKSPACE_TAB_AND_ALL_ITS_PANES,
                    )
                    .size(px(24.))
                    .when(active, |button| {
                        button.debug_selector(|| "active-tab-close".into())
                    })
                    .when(!active, |button| {
                        button
                            .opacity(0.)
                            .group_hover("workspace-tab", |style| style.opacity(1.))
                            .focus(|style| style.opacity(1.).border_color(rgb(ui::colors().accent)))
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| {
                            if this.dismiss_menu(window, cx).is_some() {
                                window.refresh();
                            }
                            cx.stop_propagation();
                        }),
                    )
                    .map(close(MouseButton::Left)),
                )
            })
            .child(
                div()
                    .absolute()
                    .right_0()
                    .top(px(7.))
                    .bottom(px(7.))
                    .w(px(1.))
                    .bg(rgb(ui::colors().border)),
            )
            .when_some(group, |tab, (_, color)| {
                tab.child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .right_0()
                        .h(px(2.))
                        .bg(rgb(color)),
                )
            });
        tab_drag::tab(
            element,
            tab,
            title,
            group.map(|(id, _)| id),
            cx.weak_entity(),
        )
        .into_any_element()
    }

    fn tab_group_label(&self, host: &SessionWindow, group: &TabGroup) -> (&str, &str) {
        let profile = group
            .tabs
            .first()
            .and_then(|id| host.tabs.iter().find(|tab| tab.id == *id))
            .and_then(|tab| self.pane_profiles.get(&tab.focused));
        match profile {
            Some(profile) => {
                let short = match &profile.connection {
                    Connection::Ssh(config) => short_group_name(&config.host),
                    _ => &profile.name,
                };
                (&profile.name, short)
            }
            None => ("", ""),
        }
    }

    fn render_tab_group(
        &self,
        host: &SessionWindow,
        profile: Uuid,
        group: &TabGroup,
        width: f32,
        cx: &Context<Self>,
    ) -> AnyElement {
        let Some(&first) = group.tabs.first() else {
            return gpui::Empty.into_any_element();
        };
        let (name, short_name) = self.tab_group_label(host, group);
        let collapsed = host.group_folded(group);
        let preview_expanded = !collapsed && host.collapsed_tab_groups.contains(&profile);
        let active = host
            .selected()
            .is_some_and(|tab| group.tabs.contains(&tab.id));
        let panes: Vec<_> = host
            .tabs
            .iter()
            .filter(|tab| group.tabs.contains(&tab.id))
            .flat_map(|tab| tab.layout.pane_ids())
            .collect();
        let activity = self.tab_activity_color(&panes, cx);
        let tooltip = rustterm::trf!(
            if collapsed {
                i18n_key::WORKSPACE_EXPAND_SSH_TAB_GROUP
            } else {
                i18n_key::WORKSPACE_COLLAPSE_SSH_TAB_GROUP
            },
            name = name,
            count = group.tabs.len()
        );
        let color = host.tab_group_colors.color(profile);
        let element = div()
            .id(gpui::SharedString::from(format!("ssh-tab-group-{profile}")))
            .debug_selector(move || {
                if collapsed {
                    "ssh-tab-group-collapsed".into()
                } else {
                    "ssh-tab-group-expanded".into()
                }
            })
            .relative()
            .h_full()
            .w(px(width))
            .occlude()
            .flex_shrink_0()
            .px_1()
            .flex()
            .items_center()
            .cursor_pointer()
            .tab_index(0)
            .bg(rgb(if active {
                ui::colors().bg
            } else {
                ui::colors().chrome
            }))
            .hover(|s| s.bg(rgb(ui::colors().hover)))
            .tooltip(move |_, cx| cx.new(|_| ui::Tooltip(tooltip.clone())).into())
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap(px(3.))
                    .px(px(6.))
                    .py_1()
                    .rounded(px(4.))
                    .bg(rgb(if active {
                        ui::colors().selected
                    } else {
                        ui::colors().raised
                    }))
                    .text_size(px(11.))
                    .text_color(rgb(color))
                    .child(
                        icon(if collapsed {
                            Icon::ChevronRight
                        } else {
                            Icon::ChevronDown
                        })
                        .text_color(rgb(color)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(short_name.to_owned()),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(if collapsed { 10. } else { 12. }))
                            .child(group.tabs.len().to_string()),
                    )
                    .when_some(activity, |d, color| {
                        d.child(
                            div()
                                .size(px(5.))
                                .flex_shrink_0()
                                .rounded_full()
                                .bg(rgb(color)),
                        )
                    }),
            )
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .right_0()
                    .h(px(2.))
                    .bg(rgb(color)),
            )
            .map(ui::preserve_input_focus)
            .map(strip_click(
                MouseButton::Left,
                None,
                ui::first_click(cx, move |this, window, cx| {
                    // The strip keeps headers in place until mouse-up, then
                    // restores any group expanded only for Ctrl+Tab.
                    if !preview_expanded {
                        this.toggle_tab_group(profile, window, cx);
                    }
                    cx.stop_propagation();
                }),
            ))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                    this.open_tab_group_menu(profile, event.position, window, cx);
                    window.prevent_default();
                    cx.stop_propagation();
                }),
            );
        tab_drag::group(element, first, profile, name.to_owned()).into_any_element()
    }

    pub(super) fn render_tabs(
        &mut self,
        available: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let host = window.window_handle().window_id();
        let main = host == self.primary.state.handle.window_id();
        let available = if main {
            available
        } else {
            available - DETACHED_DRAG_WIDTH
        };
        let menu = Menu::Tabs(host);
        let owner = self.host(window);
        let tabs = &owner.tabs;
        let selected_tab = owner.selected().map(|tab| tab.id);
        let preview = owner.history.preview();
        let groups = &owner.tab_groups;
        let entries: Vec<_> = groups
            .iter()
            .flat_map(|group| {
                let folded = owner.group_folded(group);
                let group_width = if group.profile.is_some() {
                    let (_, label) = self.tab_group_label(owner, group);
                    // Insets, chevron, gaps, count and an unread indicator.
                    let text = ui::label_width(label, 11., window)
                        + ui::label_width(&group.tabs.len().to_string(), 12., window);
                    (text + 49.).ceil().clamp(64., MAX_GROUP_WIDTH)
                } else {
                    0.
                };
                group
                    .tabs
                    .iter()
                    .take(if folded { 1 } else { usize::MAX })
                    .map(move |id| StripEntry {
                        id: *id,
                        profile: group.profile,
                        group_width,
                        folded,
                    })
            })
            .collect();
        let active = preview.or(selected_tab).map(|id| {
            groups
                .iter()
                .find(|group| group.tabs.contains(&id) && owner.group_folded(group))
                .map_or(id, |group| group.tabs[0])
        });
        let pinned = tabs.iter().filter(|tab| tab.pinned).count();
        let viewport = window.use_state(cx, |_, _| StripViewport::default());
        // A Ctrl+Tab preview temporarily unfolds its group. Keep the search
        // anchored even when the expanded tabs fit or the window grows.
        let popup = &owner.ui.menu;
        let keep_menu = !owner.collapsed_tab_groups.is_empty()
            || (popup.open == Some(menu)
                && (popup.searching(window, cx) || popup.has_pending_input(cx)));
        let (visible, show_menu) = viewport
            .read(cx)
            .plan(&entries, pinned, active, available, keep_menu);
        if preview.is_none() {
            viewport.update(cx, |current, _| {
                current.remember(&entries, pinned, &visible)
            });
        }
        let mut strip = div()
            .id(ui::press_scope("tab-strip", window, cx))
            .relative()
            .h_full()
            .flex_1()
            .min_w_0()
            .flex()
            .items_center();
        let mut previous = None;
        for index in &visible {
            let entry = &entries[*index];
            if let Some(profile) = entry.profile
                && previous != Some(profile)
                && let Some(group) = groups.iter().find(|group| group.profile == Some(profile))
            {
                strip = strip.child(self.render_tab_group(
                    owner,
                    profile,
                    group,
                    entry.group_width,
                    cx,
                ));
            }
            previous = entry.profile;
            if !entry.folded
                && let Some(tab) = tabs.iter().find(|tab| tab.id == entry.id)
            {
                strip = strip.child(
                    self.render_workspace_tab(
                        tab,
                        if selected_tab == Some(tab.id) {
                            TabAppearance::Active
                        } else if preview == Some(tab.id) {
                            TabAppearance::Preview
                        } else {
                            TabAppearance::Inactive
                        },
                        entry
                            .profile
                            .map(|profile| (profile, owner.tab_group_colors.color(profile))),
                        window,
                        cx,
                    ),
                );
            }
        }
        if !show_menu && self.menu_in(window) == Some(menu) {
            self.dismiss_menu(window, cx);
        }
        let strip = strip
            .child(
                icon_button(
                    "new-workspace-tab",
                    Icon::Plus,
                    i18n_key::WORKSPACE_NEW_LOCAL_WORKSPACE_TAB_CTRL_SHIFT_T,
                )
                .relative()
                .occlude()
                .size(px(NEW_TAB_SIZE))
                .debug_selector(|| "new-workspace-tab".into())
                .mx(px(NEW_TAB_MARGIN))
                .tab_index(0)
                .map(Self::tab_activation(cx, |this, _, window, cx| {
                    this.pane_event(&PaneEvent::NewTab, window, cx)
                })),
            )
            .when(show_menu, |strip| {
                strip.child(
                    icon_button(
                        "all-workspace-tabs",
                        Icon::ChevronDown,
                        i18n_key::WORKSPACE_ALL_TABS,
                    )
                    .relative()
                    .occlude()
                    .size(px(TAB_MENU_SIZE))
                    .debug_selector(|| "all-workspace-tabs".into())
                    .child(self.menu_button_bounds(menu, cx))
                    .tab_index(0)
                    .map(Self::tab_activation(cx, move |this, _, window, cx| {
                        this.toggle_menu(menu, window, cx)
                    })),
                )
            });
        let strip = strip.when(!main, |strip| {
            strip.child(
                div()
                    .id("detached-window-drag-area")
                    .debug_selector(|| "detached-window-drag-area".into())
                    .min_w(px(DETACHED_DRAG_WIDTH))
                    .flex_1()
                    .h_full()
                    .when(window_controls_width(window) > 0., |area| {
                        area.window_control_area(WindowControlArea::Drag)
                            .on_mouse_down(MouseButton::Left, cx.listener(Self::caption_mouse_down))
                    }),
            )
        });
        // A folded group occupies one entry. Its trailing edge must insert
        // before the next group or tab even if that entry is off screen.
        let following = visible
            .last()
            .and_then(|&last| entries.get(last + 1))
            .map(|entry| entry.id);
        let visible_pins = visible.partition_point(|&index| index < pinned);
        let strip = strip.when(preview.is_some(), |strip| {
            // A single non-occluding hitbox spans the individually occluding tab controls.
            strip.child(
                div()
                    .absolute()
                    .inset_0()
                    .capture_any_mouse_down(cx.listener(Self::hold_tab_preview))
                    .capture_any_mouse_up(cx.listener(Self::release_tab_preview))
                    .on_mouse_up_out(MouseButton::Left, cx.listener(Self::release_tab_preview))
                    .on_mouse_up_out(MouseButton::Middle, cx.listener(Self::release_tab_preview)),
            )
        });
        tab_drag::strip(
            strip,
            selected_tab,
            following,
            visible_pins,
            cx.weak_entity(),
        )
        .into_any_element()
    }
}

const MIN_TAB_WIDTH: f32 = 140.;
const MAX_TAB_WIDTH: f32 = 180.;
const NEW_TAB_SIZE: f32 = 32.;
const NEW_TAB_MARGIN: f32 = 4.;
const DETACHED_DRAG_WIDTH: f32 = 40.;
const TAB_MENU_SIZE: f32 = 28.;
const MAX_GROUP_WIDTH: f32 = 104.;
#[derive(Clone, Copy)]
struct StripEntry {
    id: usize,
    profile: Option<Uuid>,
    group_width: f32,
    folded: bool,
}

// The first surviving visible entry anchors each part of the strip, even
// when closing an entire group removes several leading tabs at once.
#[derive(Default)]
struct StripViewport {
    pins: Vec<usize>,
    regular: Vec<usize>,
}

impl StripViewport {
    fn remember(&mut self, entries: &[StripEntry], pinned: usize, visible: &[usize]) {
        self.pins.clear();
        self.regular.clear();
        for &index in visible {
            let section = if index < pinned {
                &mut self.pins
            } else {
                &mut self.regular
            };
            section.push(entries[index].id);
        }
    }

    fn plan(
        &self,
        entries: &[StripEntry],
        pinned: usize,
        active: Option<usize>,
        available: f32,
        keep_menu: bool,
    ) -> (Vec<usize>, bool) {
        let room = available - NEW_TAB_SIZE - 2. * NEW_TAB_MARGIN;
        let show_menu = keep_menu || strip_width(entries) > room;
        let width = if show_menu {
            room - TAB_MENU_SIZE
        } else {
            room
        };
        (
            self.visible(entries, pinned, active, width.max(0.)),
            show_menu,
        )
    }

    fn visible(
        &self,
        entries: &[StripEntry],
        pinned: usize,
        active: Option<usize>,
        width: f32,
    ) -> Vec<usize> {
        let (pins, regular) = entries.split_at(pinned);
        // Keep pins at the left while reserving room for the active regular tab and
        // its group label. On narrow windows all hidden tabs remain in the menu.
        let active_regular = regular.iter().find(|entry| Some(entry.id) == active);
        let reserved = active_regular.map_or(0., |entry| strip_width(std::slice::from_ref(entry)));
        let pins = visible_strip(pins, active, (width - reserved).max(0.), &self.pins);
        let remaining = (width - strip_width(&entries[pins.clone()])).max(0.);
        let regular = visible_strip(regular, active, remaining, &self.regular);
        pins.chain(regular.map(|index| index + pinned)).collect()
    }
}

fn strip_width(entries: &[StripEntry]) -> f32 {
    let mut previous = None;
    entries
        .iter()
        .map(|entry| {
            let group = if entry.profile.is_some() && previous != entry.profile {
                entry.group_width
            } else {
                0.
            };
            previous = entry.profile;
            group + if entry.folded { 0. } else { MIN_TAB_WIDTH }
        })
        .sum()
}

/// Keep whole tabs and their group labels visible; reserve the active tab first.
fn visible_strip(
    entries: &[StripEntry],
    active: Option<usize>,
    width: f32,
    anchors: &[usize],
) -> std::ops::Range<usize> {
    if entries.is_empty() {
        return 0..0;
    }
    // A drag can change which of the previously visible tabs comes first.
    let first = entries
        .iter()
        .position(|entry| anchors.contains(&entry.id))
        .unwrap_or(0);
    let center = entries
        .iter()
        .position(|entry| Some(entry.id) == active)
        .unwrap_or(first);
    let mut range = center..center + 1;
    // Very small windows use the tab menu instead of painting a clipped close target.
    if strip_width(&entries[range.clone()]) > width {
        return center..center;
    }
    // Keep the previous left edge while the destination fits. Fill any space
    // left by closing tabs or widening the window from the trailing edge first.
    let extend_left = |range: &mut std::ops::Range<usize>, limit| {
        while range.start > limit && strip_width(&entries[range.start - 1..range.end]) <= width {
            range.start -= 1;
        }
    };
    extend_left(&mut range, first);
    while range.end < entries.len() && strip_width(&entries[range.start..range.end + 1]) <= width {
        range.end += 1;
    }
    extend_left(&mut range, 0);
    range
}

fn short_group_name(host: &str) -> &str {
    if host.parse::<std::net::IpAddr>().is_ok() {
        host
    } else {
        host.split('.').next().unwrap_or(host)
    }
}

#[cfg(test)]
mod strip_tests {
    use super::*;

    pub(super) fn overflowing_workspace(
        app: &mut gpui::TestAppContext,
    ) -> (
        tempfile::TempDir,
        gpui::Entity<Workspace>,
        gpui::VisualTestContext,
    ) {
        use rustterm::config::Profile;
        let (dir, owner, mut cx) = super::super::test_support::workspace(app, Default::default());
        cx.simulate_resize(gpui::size(px(940.), px(560.)));
        owner.update_in(&mut cx, |ws, window, cx| {
            window.activate_window();
            ws.config.settings.tab_switch_order = rustterm::config::TabSwitchOrder::TabBar;
            for i in 0..12 {
                let profile = Profile::ssh(format!("Build {i}"), Default::default());
                let slot = ws.reserve_pane(None, None);
                ws.add_session(profile, Err(anyhow::anyhow!("offline")), slot, window, cx);
            }
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("all-workspace-tabs").is_some());
        (dir, owner, cx)
    }

    pub(super) fn grouped_workspace(
        app: &mut gpui::TestAppContext,
    ) -> (
        tempfile::TempDir,
        gpui::Entity<Workspace>,
        gpui::VisualTestContext,
    ) {
        let profile = rustterm::config::Profile::ssh("Build", Default::default());
        let mut config = rustterm::config::AppConfig::default();
        config.settings.sidebar_visible = true;
        config.profiles.push(profile.clone());
        let (dir, owner, mut cx) = super::super::test_support::workspace(app, config);
        add_ssh_group(&owner, &profile, &mut cx);
        (dir, owner, cx)
    }

    fn add_ssh_group(
        owner: &gpui::Entity<Workspace>,
        profile: &rustterm::config::Profile,
        cx: &mut gpui::VisualTestContext,
    ) {
        owner.update_in(cx, |ws, window, cx| {
            window.activate_window();
            for _ in 0..2 {
                let slot = ws.reserve_pane(None, None);
                ws.add_session(
                    profile.clone(),
                    Err(anyhow::anyhow!("offline")),
                    slot,
                    window,
                    cx,
                );
            }
        });
        cx.run_until_parked();
    }

    fn click_while_typing(cx: &mut gpui::VisualTestContext, target: &'static str) {
        let point = cx.debug_bounds(target).unwrap().center();
        cx.simulate_mouse_down(point, MouseButton::Left, Default::default());
        cx.simulate_keystrokes("end");
        cx.simulate_mouse_up(point, MouseButton::Left, Default::default());
        cx.run_until_parked();
    }

    #[gpui::test]
    fn switching_tabs_reveals_the_selected_group_without_regrouping(
        app: &mut gpui::TestAppContext,
    ) {
        use super::super::tab_groups::GROUP_BUILDS;

        let (_dir, owner, ref mut cx) = grouped_workspace(app);
        let group = cx.debug_bounds("ssh-tab-group-expanded").unwrap();
        cx.simulate_click(group.center(), Default::default());
        cx.run_until_parked();
        assert!(cx.debug_bounds("ssh-tab-group-collapsed").is_some());
        let order = owner.read_with(cx, |ws, _| {
            ws.primary.tabs.iter().map(|t| t.id).collect::<Vec<_>>()
        });
        GROUP_BUILDS.set(0);
        for &id in &order[..2] {
            owner.update_in(cx, |ws, window, cx| ws.select_hosted_tab(id, window, cx));
            cx.run_until_parked();
            owner.read_with(cx, |ws, _| {
                assert_eq!(ws.primary.selected().unwrap().id, id);
                assert!(
                    ws.primary
                        .tabs
                        .iter()
                        .map(|t| t.id)
                        .eq(order.iter().copied())
                );
            });
        }
        assert!(cx.debug_bounds("ssh-tab-group-expanded").is_some());
        assert_eq!(GROUP_BUILDS.get(), 0);
    }

    #[gpui::test]
    fn adding_and_closing_a_mixed_split_updates_the_visible_ssh_group(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, owner, ref mut cx) = grouped_workspace(app);
        cx.simulate_resize(gpui::size(px(1600.), px(800.)));
        cx.run_until_parked();
        assert!(cx.debug_bounds("ssh-tab-group-expanded").is_some());
        let (ssh, split) = owner.update_in(cx, |ws, window, cx| {
            let ssh = ws.primary.focused();
            let slot = ws.reserve_pane(None, Some((ssh, crate::app::layout::Axis::Horizontal)));
            ws.add_session(
                rustterm::config::Profile::local("Local", Default::default()),
                Err(anyhow::anyhow!("offline")),
                slot,
                window,
                cx,
            );
            (ssh, slot.id)
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("ssh-tab-group-expanded").is_none());
        owner.update_in(cx, |ws, window, cx| {
            assert_eq!(ws.primary.focused(), split);
            ws.remove_hosted_panes(&[split], window, cx);
            assert_eq!(ws.primary.focused(), ssh);
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("ssh-tab-group-expanded").is_some());
    }

    #[gpui::test]
    fn group_click_survives_a_keypress_before_release(app: &mut gpui::TestAppContext) {
        let (_dir, owner, ref mut cx) = grouped_workspace(app);
        owner.update_in(cx, |ws, window, cx| {
            ws.session_filter.read(cx).focus_handle().focus(window, cx);
        });
        click_while_typing(cx, "ssh-tab-group-expanded");
        assert!(cx.debug_bounds("ssh-tab-group-collapsed").is_some());
        click_while_typing(cx, "ssh-tab-group-collapsed");
        assert!(cx.debug_bounds("ssh-tab-group-expanded").is_some());
    }

    #[gpui::test]
    fn double_clicking_an_ssh_group_folds_it_once(app: &mut gpui::TestAppContext) {
        let (_dir, owner, ref mut cx) = grouped_workspace(app);
        let first = owner.read_with(cx, |ws, _| ws.primary.focused());
        let point = cx.debug_bounds("ssh-tab-group-expanded").unwrap().center();
        cx.simulate_click(point, Default::default());
        assert!(
            cx.debug_bounds("ssh-tab-group-collapsed")
                .unwrap()
                .contains(&point)
        );
        crate::app::second_click(cx, point);
        assert!(cx.debug_bounds("ssh-tab-group-collapsed").is_some());
        assert_eq!(owner.read_with(cx, |ws, _| ws.primary.focused()), first);
    }

    #[gpui::test]
    fn folding_a_previewed_group_keeps_the_original_session(app: &mut gpui::TestAppContext) {
        for (initially_folded, ctrl_first) in
            [(false, false), (true, false), (false, true), (true, true)]
        {
            let (_dir, owner, ref mut cx) = grouped_workspace(app);
            let group = cx.debug_bounds("ssh-tab-group-expanded").unwrap().center();
            if initially_folded {
                cx.simulate_click(group, Default::default());
                assert!(cx.debug_bounds("ssh-tab-group-collapsed").is_some());
            }
            let origin = owner.update_in(cx, |ws, window, cx| {
                ws.config.settings.tab_switch_order = rustterm::config::TabSwitchOrder::TabBar;
                ws.set_active(0, window, cx);
                ws.primary.focused()
            });
            cx.run_until_parked();
            let ctrl = gpui::Modifiers::control();
            cx.simulate_modifiers_change(ctrl);
            cx.simulate_keystrokes("ctrl-tab");
            cx.run_until_parked();
            assert!(cx.debug_bounds("preview-workspace-tab").is_some());
            let group = cx.debug_bounds("ssh-tab-group-expanded").unwrap().center();
            cx.simulate_mouse_down(group, MouseButton::Left, ctrl);
            if ctrl_first {
                cx.simulate_modifiers_change(Default::default());
                cx.simulate_mouse_up(group, MouseButton::Left, Default::default());
            } else {
                cx.simulate_mouse_up(group, MouseButton::Left, ctrl);
                cx.simulate_modifiers_change(Default::default());
            }
            cx.run_until_parked();
            assert_eq!(owner.read_with(cx, |ws, _| ws.primary.focused()), origin);
            assert!(cx.debug_bounds("ssh-tab-group-collapsed").is_some());
        }
    }

    #[gpui::test]
    fn clicking_the_next_group_during_tab_preview_expands_it_without_switching(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, owner, ref mut cx) = grouped_workspace(app);
        cx.simulate_resize(gpui::size(px(1600.), px(800.)));
        let build = cx.debug_bounds("ssh-tab-group-expanded").unwrap().center();
        cx.simulate_click(build, Default::default());
        let other = rustterm::config::Profile::ssh("Deploy", Default::default());
        add_ssh_group(&owner, &other, cx);
        let origin = owner.update_in(cx, |ws, window, cx| {
            ws.config.settings.tab_switch_order = rustterm::config::TabSwitchOrder::TabBar;
            ws.set_active(0, window, cx);
            ws.toggle_tab_group(other.id, window, cx);
            ws.primary.focused()
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("ssh-tab-group-expanded").is_none());

        let ctrl = gpui::Modifiers::control();
        cx.simulate_modifiers_change(ctrl);
        cx.simulate_keystrokes("ctrl-tab");
        cx.run_until_parked();
        let point = cx.debug_bounds("ssh-tab-group-collapsed").unwrap().center();
        assert!(cx.debug_bounds("preview-workspace-tab").unwrap().right() < point.x);
        cx.simulate_mouse_down(point, MouseButton::Left, ctrl);
        cx.simulate_modifiers_change(Default::default());
        cx.run_until_parked();
        cx.simulate_mouse_up(point, MouseButton::Left, Default::default());
        cx.run_until_parked();
        assert!(cx.debug_bounds("preview-workspace-tab").is_none());
        assert!(cx.debug_bounds("ssh-tab-group-expanded").is_some());
        owner.read_with(cx, |ws, _| {
            assert_eq!(ws.primary.focused(), origin);
            assert!(!ws.primary.collapsed_tab_groups.contains(&other.id));
        });
    }

    #[gpui::test]
    fn clicking_another_tab_in_a_previewed_group_selects_that_session(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, owner, ref mut cx) = grouped_workspace(app);
        cx.simulate_resize(gpui::size(px(1500.), px(800.)));
        cx.run_until_parked();
        let point = cx.debug_bounds("active-workspace-tab").unwrap().center();
        let [original, last] = owner.update_in(cx, |ws, window, cx| {
            ws.config.settings.tab_switch_order = rustterm::config::TabSwitchOrder::TabBar;
            ws.set_active(0, window, cx);
            [ws.primary.tabs[0].id, ws.primary.tabs[2].id]
        });
        cx.run_until_parked();
        let group = cx.debug_bounds("ssh-tab-group-expanded").unwrap().center();
        cx.simulate_click(group, Default::default());
        assert!(cx.debug_bounds("ssh-tab-group-collapsed").is_some());
        let ctrl = gpui::Modifiers::control();
        for (release, expected) in [(group, original), (point, last)] {
            cx.simulate_modifiers_change(ctrl);
            cx.simulate_keystrokes("ctrl-tab");
            cx.run_until_parked();
            assert!(cx.debug_bounds("preview-workspace-tab").unwrap().right() < point.x);
            cx.simulate_mouse_down(point, MouseButton::Left, ctrl);
            cx.run_until_parked();
            if release == point {
                crate::app::repeat_key(cx, "ctrl-tab");
            }
            cx.simulate_modifiers_change(Default::default());
            cx.run_until_parked();
            assert_eq!(
                owner.read_with(cx, |ws, _| ws.primary.selected().unwrap().id),
                original,
                "releasing Ctrl during a pointer press must not visit the previewed tab"
            );
            cx.simulate_mouse_up(release, MouseButton::Left, Default::default());
            cx.run_until_parked();
            assert_eq!(
                owner.read_with(cx, |ws, _| ws.primary.selected().unwrap().id),
                expected
            );
            assert!(cx.debug_bounds("preview-workspace-tab").is_none());
        }
        assert!(cx.debug_bounds("ssh-tab-group-expanded").is_some());
    }

    #[gpui::test]
    fn opening_a_tab_menu_takes_over_from_ctrl_tab(app: &mut gpui::TestAppContext) {
        for (selector, button) in [
            ("preview-workspace-tab", MouseButton::Right),
            ("all-workspace-tabs", MouseButton::Left),
        ] {
            let (_dir, owner, ref mut cx) = overflowing_workspace(app);
            let origin = owner.read_with(cx, |ws, _| ws.primary.focused());
            let control = gpui::Modifiers::control();
            cx.simulate_modifiers_change(control);
            cx.simulate_keystrokes("ctrl-tab");
            cx.run_until_parked();
            assert!(cx.debug_bounds("preview-workspace-tab").is_some());
            let point = cx.debug_bounds(selector).unwrap().center();
            cx.simulate_mouse_down(point, button, control);
            cx.simulate_mouse_up(point, button, control);
            cx.run_until_parked();
            assert!(cx.debug_bounds("workspace-popup").is_some());
            cx.simulate_modifiers_change(Default::default());
            cx.run_until_parked();
            assert_eq!(
                owner.read_with(cx, |ws, _| ws.primary.focused()),
                origin,
                "{selector}"
            );
            assert!(cx.debug_bounds("workspace-popup").is_some());
            cx.simulate_keystrokes("escape");
            cx.run_until_parked();
            assert!(cx.debug_bounds("workspace-popup").is_none());
        }
    }

    #[gpui::test]
    fn tab_menu_click_survives_a_keypress_before_release(app: &mut gpui::TestAppContext) {
        let (_dir, owner, ref mut cx) = overflowing_workspace(app);
        owner.update_in(cx, |ws, window, cx| {
            ws.session_filter.read(cx).focus_handle().focus(window, cx);
        });
        click_while_typing(cx, "all-workspace-tabs");
        assert!(cx.debug_bounds("workspace-popup").is_some());
    }

    #[gpui::test]
    fn escape_cancels_a_tab_press_before_dragging_without_touching_search(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, owner, ref mut cx) = grouped_workspace(app);
        let other = cx.debug_bounds("active-workspace-tab").unwrap().center();
        let origin = owner.update_in(cx, |ws, window, cx| {
            ws.set_active(1, window, cx);
            ws.session_filter.read(cx).focus_handle().focus(window, cx);
            ws.primary.focused()
        });
        cx.simulate_input("Build");
        for point in [
            other,
            cx.debug_bounds("ssh-tab-group-expanded").unwrap().center(),
            cx.debug_bounds("new-workspace-tab").unwrap().center(),
        ] {
            cx.simulate_mouse_down(point, MouseButton::Left, Default::default());
            cx.simulate_keystrokes("escape");
            cx.simulate_mouse_move(
                point + gpui::point(px(9.), px(0.)),
                MouseButton::Left,
                Default::default(),
            );
            assert!(!cx.update(|_, cx| cx.has_active_drag()));
            cx.simulate_mouse_up(point, MouseButton::Left, Default::default());
            cx.run_until_parked();
            owner.read_with(cx, |ws, cx| {
                assert_eq!(ws.primary.focused(), origin);
                assert_eq!(ws.session_filter.read(cx).value(), "Build");
            });
            assert!(cx.debug_bounds("ssh-tab-group-expanded").is_some());
        }
        cx.simulate_keystrokes("escape");
        assert!(owner.read_with(cx, |ws, cx| ws.session_filter.read(cx).value().is_empty()));
        cx.simulate_mouse_down(other, MouseButton::Left, Default::default());
        cx.simulate_mouse_move(
            other + gpui::point(px(9.), px(0.)),
            MouseButton::Left,
            Default::default(),
        );
        assert!(cx.update(|_, cx| cx.has_active_drag()));
        cx.simulate_keystrokes("escape");
        cx.simulate_mouse_up(other, MouseButton::Left, Default::default());
    }

    #[gpui::test]
    fn switching_windows_retires_a_tab_press_before_it_becomes_a_drag(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, _owner, ref mut cx) = grouped_workspace(app);
        let point = cx.debug_bounds("active-workspace-tab").unwrap().center();
        cx.simulate_mouse_down(point, MouseButton::Left, Default::default());
        crate::app::switch_windows(cx);
        cx.simulate_mouse_move(
            point + gpui::point(px(9.), px(0.)),
            MouseButton::Left,
            Default::default(),
        );
        assert!(!cx.update(|_, cx| cx.has_active_drag()));
        cx.simulate_mouse_up(point, MouseButton::Left, Default::default());
    }

    #[gpui::test]
    fn escape_while_holding_ctrl_cancels_a_previewed_tab_close(app: &mut gpui::TestAppContext) {
        let (_dir, owner, ref mut cx) = grouped_workspace(app);
        let origin = owner.read_with(cx, |ws, _| ws.primary.focused());
        let ctrl = gpui::Modifiers::control();
        cx.simulate_modifiers_change(ctrl);
        cx.simulate_keystrokes("ctrl-shift-tab");
        cx.run_until_parked();
        let point = cx.debug_bounds("preview-workspace-tab").unwrap().center();
        cx.simulate_mouse_down(point, MouseButton::Middle, ctrl);
        cx.simulate_keystrokes("ctrl-escape");
        cx.simulate_mouse_up(point, MouseButton::Middle, ctrl);
        cx.simulate_modifiers_change(Default::default());
        cx.run_until_parked();
        owner.read_with(cx, |ws, _| {
            assert_eq!(ws.primary.tabs.len(), 3);
            assert_eq!(ws.primary.focused(), origin);
        });
        assert!(!cx.cx.has_pending_prompt());
        assert!(cx.debug_bounds("preview-workspace-tab").is_none());
    }

    #[gpui::test]
    fn escape_cancels_a_held_tab_close_without_clearing_the_filter(app: &mut gpui::TestAppContext) {
        for (target, button) in [
            ("active-tab-close", MouseButton::Left),
            ("active-workspace-tab", MouseButton::Middle),
        ] {
            let (_dir, owner, ref mut cx) = grouped_workspace(app);
            owner.update_in(cx, |ws, window, cx| {
                ws.session_filter.read(cx).focus_handle().focus(window, cx);
            });
            cx.simulate_input("Build");
            cx.run_until_parked();
            let point = cx.debug_bounds(target).unwrap().center();
            cx.simulate_mouse_down(point, button, Default::default());
            cx.simulate_keystrokes("escape");
            crate::app::repeat_key(cx, "escape");
            cx.simulate_mouse_up(point, button, Default::default());
            cx.run_until_parked();
            owner.read_with(cx, |ws, cx| {
                assert_eq!(ws.primary.tabs.len(), 3, "{target}");
                assert_eq!(ws.session_filter.read(cx).value(), "Build");
            });
            cx.simulate_keystrokes("escape");
            assert!(owner.read_with(cx, |ws, cx| ws.session_filter.read(cx).value().is_empty()));
            cx.simulate_mouse_down(point, button, Default::default());
            cx.simulate_mouse_up(point, button, Default::default());
            cx.run_until_parked();
            assert_eq!(owner.read_with(cx, |ws, _| ws.primary.tabs.len()), 2);
        }
    }

    #[gpui::test]
    fn switching_windows_cancels_a_held_tab_close(app: &mut gpui::TestAppContext) {
        for (target, button) in [
            ("active-tab-close", MouseButton::Left),
            ("active-workspace-tab", MouseButton::Middle),
        ] {
            let (_dir, owner, ref mut cx) = grouped_workspace(app);
            let point = cx.debug_bounds(target).unwrap().center();
            cx.simulate_mouse_down(point, button, Default::default());
            crate::app::switch_windows(cx);
            cx.simulate_mouse_up(point, button, Default::default());
            cx.run_until_parked();
            assert_eq!(
                owner.read_with(cx, |ws, _| ws.primary.tabs.len()),
                3,
                "{target}"
            );

            cx.simulate_mouse_down(point, button, Default::default());
            cx.simulate_mouse_up(point, button, Default::default());
            cx.run_until_parked();
            assert_eq!(
                owner.read_with(cx, |ws, _| ws.primary.tabs.len()),
                2,
                "{target}"
            );
        }
    }

    #[gpui::test]
    fn keyboard_opened_palette_blocks_a_pending_tab_close(app: &mut gpui::TestAppContext) {
        let (_dir, owner, ref mut cx) = grouped_workspace(app);
        let close = cx.debug_bounds("active-tab-close").unwrap().center();
        cx.simulate_mouse_down(close, MouseButton::Left, Default::default());
        cx.simulate_keystrokes("ctrl-shift-p");
        cx.run_until_parked();
        assert!(owner.read_with(cx, |ws, _| ws.primary.ui.palette.is_open()));
        cx.simulate_mouse_up(close, MouseButton::Left, Default::default());
        cx.run_until_parked();
        assert_eq!(owner.read_with(cx, |ws, _| ws.primary.tabs.len()), 3);
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        click_while_typing(cx, "active-tab-close");
        assert_eq!(owner.read_with(cx, |ws, _| ws.primary.tabs.len()), 2);
    }

    #[gpui::test]
    fn held_close_does_not_include_a_split_that_arrives_before_release(
        app: &mut gpui::TestAppContext,
    ) {
        for (button, selector) in [
            (MouseButton::Left, "active-tab-close"),
            (MouseButton::Middle, "active-workspace-tab"),
        ] {
            let (_dir, owner, ref mut cx) = grouped_workspace(app);
            cx.simulate_resize(gpui::size(px(1600.), px(800.)));
            cx.run_until_parked();
            let point = cx.debug_bounds(selector).unwrap().center();
            cx.simulate_mouse_down(point, button, Default::default());
            let panes = owner.update_in(cx, |ws, window, cx| {
                let ssh = ws.primary.focused();
                let profile = ws.pane_profiles.get(&ssh).unwrap().clone();
                let slot = ws.reserve_pane(None, Some((ssh, crate::app::layout::Axis::Horizontal)));
                ws.add_session(profile, Err(anyhow::anyhow!("offline")), slot, window, cx);
                [ssh, slot.id]
            });
            cx.run_until_parked();
            assert!(cx.debug_bounds(selector).unwrap().contains(&point));
            cx.simulate_mouse_up(point, button, Default::default());
            cx.run_until_parked();
            assert_eq!(
                owner.read_with(cx, |ws, _| ws.primary.selected().unwrap().layout.leaves()),
                panes,
                "{selector}"
            );
            cx.simulate_mouse_down(point, button, Default::default());
            cx.simulate_mouse_up(point, button, Default::default());
            cx.run_until_parked();
            assert_eq!(owner.read_with(cx, |ws, _| ws.primary.tabs.len()), 2);
        }
    }

    #[gpui::test]
    fn middle_click_closes_only_unpinned_tabs_without_switching(app: &mut gpui::TestAppContext) {
        let (_dir, owner, ref mut cx) = grouped_workspace(app);
        let other = owner.read_with(cx, |ws, _| ws.primary.tabs[1].id);
        for pinned in [true, false] {
            owner.update_in(cx, |ws, window, cx| {
                ws.set_tab_pinned(other, pinned, cx);
                ws.select_hosted_tab(other, window, cx);
            });
            cx.run_until_parked();
            let tab = cx.debug_bounds("active-workspace-tab").unwrap().center();
            let active = owner.update_in(cx, |ws, window, cx| {
                ws.set_active(2, window, cx);
                ws.session_filter.read(cx).focus_handle().focus(window, cx);
                ws.primary.focused()
            });
            cx.run_until_parked();
            let outside = cx.debug_bounds("active-workspace-tab").unwrap().center();
            cx.simulate_mouse_down(tab, MouseButton::Middle, Default::default());
            cx.simulate_keystrokes("end");
            cx.simulate_mouse_up(outside, MouseButton::Middle, Default::default());
            cx.run_until_parked();
            assert_eq!(owner.read_with(cx, |ws, _| ws.primary.tabs.len()), 3);
            cx.simulate_mouse_down(tab, MouseButton::Middle, Default::default());
            cx.simulate_keystrokes("end");
            cx.simulate_mouse_up(tab, MouseButton::Middle, Default::default());
            cx.run_until_parked();
            cx.update(|window, cx| {
                let ws = owner.read(cx);
                assert_eq!(ws.primary.focused(), active);
                assert_eq!(ws.host_of_tab(other).is_some(), pinned);
                assert!(ws.session_filter.read(cx).focus_handle().is_focused(window));
            });
        }
    }

    #[gpui::test]
    fn collapsed_group_shows_the_latest_command_result_regardless_of_tab_order(
        app: &mut gpui::TestAppContext,
    ) {
        use crate::app::pane::CommandCompletion;
        let (_dir, owner, ref mut cx) = grouped_workspace(app);
        let expanded = cx.debug_bounds("ssh-tab-group-expanded").unwrap();
        cx.simulate_click(expanded.center(), Default::default());
        let tabs = owner.update_in(cx, |ws, window, cx| {
            let tabs = ws
                .primary
                .tabs
                .last_chunk::<2>()
                .unwrap()
                .each_ref()
                .map(|tab| (tab.id, tab.focused));
            for ((_, pane), status) in tabs.into_iter().zip([0, 1]) {
                ws.pane_event(
                    &PaneEvent::CommandFinished(CommandCompletion {
                        pane,
                        run: Uuid::new_v4(),
                        command: 1,
                        seconds: 30,
                        exit_status: Some(status),
                    }),
                    window,
                    cx,
                );
            }
            tabs
        });
        for reordered in [false, true] {
            if reordered {
                owner.update_in(cx, |ws, window, cx| {
                    ws.move_dragged_tab(
                        tabs[1].0,
                        Some(window.window_handle().window_id()),
                        Some(tabs[0].0),
                        window,
                        cx,
                    );
                });
            }
            cx.run_until_parked();
            let group = cx.debug_bounds("ssh-tab-group-collapsed").unwrap();
            cx.update(|window, _| {
                let bounds = group.scale(window.scale_factor());
                assert!(
                    window.painted_quads().iter().any(|q| {
                        bounds.contains(&q.bounds.center())
                            && q.background == rgb(ui::colors().warning).into()
                    }),
                    "newer failure hidden by an older success"
                );
            });
        }
    }

    #[gpui::test]
    fn ssh_group_drop_uses_the_release_point_after_a_keypress(app: &mut gpui::TestAppContext) {
        let (_dir, owner, ref mut cx) = grouped_workspace(app);
        let original = owner.update_in(cx, |ws, window, cx| {
            ws.set_active(0, window, cx);
            ws.session_filter.read(cx).focus_handle().focus(window, cx);
            ws.primary.tabs.iter().map(|tab| tab.id).collect::<Vec<_>>()
        });
        cx.run_until_parked();
        let from = cx.debug_bounds("ssh-tab-group-expanded").unwrap().center();
        let to = cx.debug_bounds("active-workspace-tab").unwrap().center();
        cx.simulate_mouse_down(from, MouseButton::Left, Default::default());
        cx.simulate_mouse_move(to, MouseButton::Left, Default::default());
        cx.simulate_keystrokes("left");
        assert!(cx.update(|_, cx| cx.has_active_drag()));
        cx.simulate_mouse_up(to, MouseButton::Left, Default::default());
        cx.run_until_parked();
        owner.read_with(cx, |ws, _| {
            let order = ws.primary.tabs.iter().map(|tab| tab.id).collect::<Vec<_>>();
            assert_eq!(order, [original[1], original[2], original[0]]);
            assert_eq!(ws.primary.selected().unwrap().id, original[0]);
        });
    }

    #[gpui::test]
    fn cancelling_a_group_drag_preserves_the_connection_filter(app: &mut gpui::TestAppContext) {
        let (_dir, owner, ref mut cx) = grouped_workspace(app);
        let first = owner.update_in(cx, |ws, window, cx| {
            ws.set_active(0, window, cx);
            ws.session_filter.read(cx).focus_handle().focus(window, cx);
            ws.primary.tabs[0].id
        });
        cx.simulate_input("Build");
        cx.run_until_parked();
        let from = cx.debug_bounds("ssh-tab-group-expanded").unwrap().center();
        let to = cx.debug_bounds("active-workspace-tab").unwrap().center();
        for release in [to, from] {
            cx.simulate_mouse_down(from, MouseButton::Left, Default::default());
            cx.simulate_mouse_move(to, MouseButton::Left, Default::default());
            assert!(cx.update(|_, cx| cx.has_active_drag()));
            cx.simulate_keystrokes("escape");
            assert!(!cx.update(|_, cx| cx.has_active_drag()));
            cx.simulate_mouse_up(release, MouseButton::Left, Default::default());
            cx.run_until_parked();
            assert!(cx.debug_bounds("ssh-tab-group-expanded").is_some());
        }
        owner.read_with(cx, |ws, cx| {
            assert_eq!(ws.primary.tabs[0].id, first);
            assert_eq!(ws.session_filter.read(cx).value(), "Build")
        });
    }

    #[gpui::test]
    fn tab_groups_and_the_tab_list_keep_typing_in_the_connection_filter(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, owner, ref mut cx) = grouped_workspace(app);
        owner.update_in(cx, |ws, window, cx| {
            ws.session_filter.read(cx).focus_handle().focus(window, cx);
        });
        cx.simulate_input("B");
        for (button, text) in [
            ("ssh-tab-group-expanded", "u"),
            ("all-workspace-tabs", "i"),
            ("ssh-tab-group-collapsed", "ld"),
        ] {
            let bounds = cx.debug_bounds(button).unwrap();
            cx.simulate_click(bounds.center(), Default::default());
            cx.run_until_parked();
            if button == "all-workspace-tabs" {
                assert!(cx.debug_bounds("workspace-popup").is_some());
                cx.simulate_keystrokes("escape");
                cx.run_until_parked();
                assert!(cx.debug_bounds("workspace-popup").is_none());
            }
            cx.simulate_input(text);
        }
        owner.read_with(cx, |ws, cx| {
            assert_eq!(ws.session_filter.read(cx).value(), "Build")
        });
    }

    #[gpui::test]
    fn refining_tab_search_reveals_the_same_match_after_scrolling_away(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, owner, ref mut cx) = overflowing_workspace(app);
        owner.update_in(cx, |ws, window, cx| ws.set_active(10, window, cx));
        cx.simulate_resize(gpui::size(px(420.), px(260.)));
        cx.run_until_parked();
        let trigger = cx.debug_bounds("all-workspace-tabs").unwrap();
        cx.simulate_click(trigger.center(), Default::default());
        cx.simulate_input("Build");
        cx.run_until_parked();
        let (index, scroll) = owner.read_with(cx, |ws, _| {
            let menu = &ws.primary.ui.menu;
            assert_eq!(menu.index, 10);
            (menu.index, menu.scroll.clone())
        });
        let visible = || {
            ui::fully_visible(
                scroll.bounds_for_item(index).unwrap() + scroll.offset(),
                scroll.bounds(),
            )
        };
        assert!(visible());
        cx.simulate_event(gpui::ScrollEvent {
            position: scroll.bounds().center(),
            delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), scroll.handle.max_offset().y)),
            ..Default::default()
        });
        cx.run_until_parked();
        assert!(!visible());
        cx.simulate_input(" 9");
        cx.run_until_parked();
        assert_eq!(owner.read_with(cx, |ws, _| ws.primary.ui.menu.index), index);
        assert!(visible(), "the sole matching tab stayed offscreen");
    }

    #[gpui::test]
    fn cancelling_tab_search_preserves_manual_scrolling_past_the_selection(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, owner, ref mut cx) = overflowing_workspace(app);
        cx.simulate_resize(gpui::size(px(420.), px(260.)));
        cx.run_until_parked();
        for (keys, target, direction, clear) in [
            ("up", 11, 1., "escape"),
            ("home down down down down down", 5, -1., "ctrl-a backspace"),
        ] {
            let trigger = cx.debug_bounds("all-workspace-tabs").unwrap();
            cx.simulate_click(trigger.center(), Default::default());
            cx.simulate_keystrokes(keys);
            cx.run_until_parked();
            let scroll = owner.read_with(cx, |ws, _| ws.primary.ui.menu.scroll.clone());
            let delta = scroll.handle.max_offset().y * direction;
            cx.simulate_event(gpui::ScrollEvent {
                position: scroll.bounds().center(),
                delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), delta)),
                ..Default::default()
            });
            cx.run_until_parked();
            let origin = scroll.offset();
            assert!(!ui::fully_visible(
                scroll.bounds_for_item(target).unwrap() + origin,
                scroll.bounds(),
            ));
            cx.simulate_input("Build 8");
            cx.run_until_parked();
            assert_ne!(scroll.offset(), origin);
            cx.simulate_keystrokes(clear);
            cx.run_until_parked();
            assert_eq!(scroll.offset(), origin, "{clear}");
            cx.simulate_keystrokes("enter");
            cx.run_until_parked();
            assert!(cx.debug_bounds("selected-tab-menu-row").is_some());
            cx.simulate_keystrokes("enter");
            cx.run_until_parked();
            owner.read_with(cx, |ws, _| assert_eq!(ws.primary.active, target));
        }
    }

    #[gpui::test]
    fn clearing_tab_search_returns_to_the_browsed_tab_and_scroll_position(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, owner, ref mut cx) = overflowing_workspace(app);
        cx.simulate_resize(gpui::size(px(420.), px(260.)));
        cx.run_until_parked();
        let trigger = cx.debug_bounds("all-workspace-tabs").unwrap();
        cx.simulate_click(trigger.center(), Default::default());
        cx.simulate_keystrokes("up");
        cx.run_until_parked();
        let position = |cx: &mut gpui::VisualTestContext| {
            owner.read_with(cx, |ws, _| {
                let menu = &ws.primary.ui.menu;
                assert!(matches!(menu.open, Some(Menu::Tabs(_))));
                (menu.index, menu.scroll.offset())
            })
        };
        let origin = position(cx);
        assert_eq!(origin.0, 11);
        assert!(origin.1.y < px(0.));
        for clear in ["escape", "ctrl-a backspace"] {
            cx.simulate_input("Build 0");
            cx.run_until_parked();
            assert_eq!(position(cx).0, 1);
            // Prefer the exact title on edit, but let the user browse the other match.
            cx.simulate_keystrokes("down");
            cx.run_until_parked();
            assert_eq!(position(cx).0, 11);
            cx.simulate_keystrokes("up");
            cx.run_until_parked();
            assert_eq!(position(cx).0, 1);
            cx.simulate_keystrokes(clear);
            cx.run_until_parked();
            assert_eq!(position(cx), origin, "{clear}");
        }
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        owner.read_with(cx, |ws, _| assert_eq!(ws.primary.active, origin.0));
    }

    #[gpui::test]
    fn overflow_closing_the_leading_tab_keeps_the_next_close_target_under_the_pointer(
        app: &mut gpui::TestAppContext,
    ) {
        let (_dir, owner, ref mut cx) = overflowing_workspace(app);
        let [next, following] = owner.update_in(cx, |ws, window, cx| {
            ws.set_active(5, window, cx);
            [ws.primary.tabs[6].id, ws.primary.tabs[7].id]
        });
        cx.run_until_parked();
        let close = cx.debug_bounds("active-tab-close").unwrap().center();
        for expected in [next, following] {
            cx.simulate_click(close, Default::default());
            cx.run_until_parked();
            assert_eq!(
                owner.read_with(cx, |ws, _| ws.primary.selected().unwrap().id),
                expected
            );
            assert!(
                cx.debug_bounds("active-tab-close")
                    .unwrap()
                    .contains(&close),
                "closing the leading tab pulled older tabs into the same click target"
            );
        }
    }

    #[gpui::test]
    fn overflow_click_keeps_visible_tabs_at_their_positions(app: &mut gpui::TestAppContext) {
        let (_dir, owner, ref mut cx) = overflowing_workspace(app);
        let id = owner.read_with(cx, |ws, _| ws.primary.tabs[ws.primary.active - 1].id);
        let previous = cx.debug_bounds("active-workspace-tab").unwrap();
        let mut target = previous.center();
        target.x -= previous.size.width;
        cx.simulate_click(target, Default::default());
        cx.run_until_parked();
        assert_eq!(
            owner.read_with(cx, |ws, _| ws.primary.selected().unwrap().id),
            id
        );
        assert!(
            cx.debug_bounds("active-workspace-tab")
                .unwrap()
                .contains(&target)
        );
        cx.simulate_modifiers_change(gpui::Modifiers::control());
        cx.simulate_keystrokes("ctrl-tab ctrl-tab escape");
        cx.simulate_modifiers_change(Default::default());
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("active-workspace-tab")
                .unwrap()
                .contains(&target)
        );
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn resizing_preserves_active_tab_and_close_hit_area_before_using_overflow(
        app: &mut gpui::TestAppContext,
    ) {
        use super::super::test_support::workspace;
        use rustterm::config::{LocalConfig, Profile};
        let (_dir, owner, ref mut cx) = workspace(app, Default::default());
        owner.update_in(cx, |ws, window, cx| {
            for i in 0..2 {
                ws.open_profile(
                    Profile::local(
                        format!("Long connection name — project workspace {i}"),
                        LocalConfig {
                            shell: "/bin/true".into(),
                            ..Default::default()
                        },
                    ),
                    None,
                    window,
                    cx,
                );
            }
            assert_eq!(ws.primary.tabs.len(), 3);
        });
        cx.update(|window, _| window.activate_window());
        let mut shared = false;
        let mut overflow = false;
        for width in [
            1200., 910., 870., 830., 790., 750., 710., 670., 630., 590., 550.,
        ] {
            cx.simulate_resize(gpui::size(px(width), px(550.)));
            cx.run_until_parked();
            let tab = cx.debug_bounds("active-workspace-tab").unwrap();
            let close = cx.debug_bounds("active-tab-close").unwrap();
            assert_eq!(close.size, gpui::size(px(24.), px(24.)));
            assert!(tab.contains(&close.center()) && close.right() <= tab.right());
            assert!(
                tab.size.width >= px(MIN_TAB_WIDTH) && tab.size.width <= px(MAX_TAB_WIDTH),
                "{tab:?}"
            );
            let plus = cx.debug_bounds("new-workspace-tab").unwrap();
            assert!(tab.right() <= plus.left());
            let menu = cx.debug_bounds("all-workspace-tabs");
            if let Some(menu) = menu {
                assert!(menu.left() >= plus.right() && menu.right() < px(width));
            }
            shared |= menu.is_none() && tab.size.width < px(MAX_TAB_WIDTH);
            overflow |= menu.is_some();
        }
        assert!(shared && overflow);
        let trigger = cx.debug_bounds("all-workspace-tabs").unwrap();
        cx.simulate_click(trigger.center(), Default::default());
        cx.run_until_parked();
        assert!(matches!(
            owner.read_with(cx, |ws, _| ws.primary.ui.menu.open),
            Some(Menu::Tabs(_))
        ));
        cx.simulate_resize(gpui::size(px(1200.), px(550.)));
        cx.run_until_parked();
        assert!(owner.read_with(cx, |ws, _| ws.primary.ui.menu.open.is_none()));
        cx.update(|window, app| assert!(!owner.read(app).primary.ui.menu.focus.is_focused(window)));
    }
    #[test]
    fn a_narrow_window_keeps_the_active_ssh_tab_next_to_its_group() {
        let profile = Some(Uuid::new_v4());
        let entries = [1, 2, 3].map(|id| StripEntry {
            group_width: MAX_GROUP_WIDTH,
            id,
            profile,
            folded: false,
        });
        assert_eq!(
            StripViewport::default().visible(&entries, 0, Some(2), 278.),
            [1]
        );
    }

    #[test]
    fn regular_tabs_can_share_space_without_sacrificing_the_close_target() {
        let entries = [1, 2, 3].map(|id| StripEntry {
            group_width: MAX_GROUP_WIDTH,
            id,
            profile: None,
            folded: false,
        });
        assert_eq!(
            StripViewport::default().visible(&entries, 0, Some(1), 468.),
            [0, 1, 2]
        );
        let fits = 3. * MIN_TAB_WIDTH + NEW_TAB_SIZE + 2. * NEW_TAB_MARGIN;
        assert_eq!(
            StripViewport::default().plan(&entries, 0, Some(3), fits, false),
            (vec![0, 1, 2], false)
        );
        assert_eq!(
            StripViewport::default().plan(&entries, 0, Some(3), fits - 1., false),
            (vec![1, 2], true)
        );
    }

    #[test]
    fn overflow_closing_a_group_uses_the_surviving_tab_then_fills_from_the_end() {
        let group = Uuid::new_v4();
        let entries = [1, 2, 3, 4, 5, 6, 7, 8].map(|id| StripEntry {
            group_width: MAX_GROUP_WIDTH,
            id,
            profile: matches!(id, 4 | 5).then_some(group),
            folded: false,
        });
        let mut viewport = StripViewport::default();
        viewport.remember(&entries, 1, &[0, 3, 4, 5]);
        let remaining = [
            entries[0], entries[1], entries[2], entries[5], entries[6], entries[7],
        ];
        let width = MIN_TAB_WIDTH * 4. + MAX_GROUP_WIDTH;
        assert_eq!(
            viewport.visible(&remaining, 1, Some(6), width),
            [0, 3, 4, 5]
        );
        assert_eq!(
            viewport.visible(&remaining[..5], 1, Some(6), width),
            [0, 2, 3, 4]
        );
    }

    #[test]
    fn overflow_keeps_pins_on_the_left_without_hiding_the_active_regular_tab() {
        let entries: Vec<_> = (1..=6)
            .map(|id| StripEntry {
                group_width: MAX_GROUP_WIDTH,
                id,
                profile: None,
                folded: false,
            })
            .collect();
        assert_eq!(
            StripViewport::default().visible(&entries, 2, Some(6), MIN_TAB_WIDTH * 4.),
            [0, 1, 4, 5]
        );
        assert_eq!(
            StripViewport::default().visible(&entries, 2, Some(6), MIN_TAB_WIDTH * 2.),
            [0, 5]
        );
        assert_eq!(
            StripViewport::default().visible(&entries, 2, Some(6), MIN_TAB_WIDTH),
            [5]
        );
        assert_eq!(
            StripViewport::default().visible(&entries, 2, Some(2), MIN_TAB_WIDTH),
            [1]
        );
        assert!(
            StripViewport::default()
                .visible(&entries, 2, Some(6), MIN_TAB_WIDTH - 1.)
                .is_empty()
        );
        assert!(
            StripViewport::default()
                .visible(&[], 0, None, 1000.)
                .is_empty()
        );
        let mut grouped = entries;
        grouped[5].profile = Some(Uuid::new_v4());
        assert_eq!(
            StripViewport::default().visible(
                &grouped,
                2,
                Some(6),
                MIN_TAB_WIDTH * 2. + MAX_GROUP_WIDTH
            ),
            [0, 5]
        );
    }
    #[test]
    fn overflow_keeps_active_tab_and_its_group_with_whole_close_targets() {
        let a = Uuid::new_v4();
        let b = Uuid::new_v4();
        let entries = [
            StripEntry {
                group_width: MAX_GROUP_WIDTH,
                id: 1,
                profile: Some(a),
                folded: false,
            },
            StripEntry {
                group_width: MAX_GROUP_WIDTH,
                id: 2,
                profile: Some(a),
                folded: false,
            },
            StripEntry {
                group_width: MAX_GROUP_WIDTH,
                id: 3,
                profile: Some(b),
                folded: false,
            },
            StripEntry {
                group_width: MAX_GROUP_WIDTH,
                id: 4,
                profile: None,
                folded: false,
            },
        ];
        for active in 1..=4 {
            for width in [284., 464., 748., 1000.] {
                let visible = visible_strip(&entries, Some(active), width, &[]);
                assert!(
                    entries[visible.clone()]
                        .iter()
                        .any(|entry| entry.id == active)
                );
                assert!(strip_width(&entries[visible]) <= width);
            }
        }
        assert!(visible_strip(&entries, Some(2), 100., &[]).is_empty());
        assert!(visible_strip(&[], None, 1000., &[]).is_empty());
    }
    #[test]
    fn folded_groups_and_unavailable_active_ids_remain_accessible() {
        let entries = [
            StripEntry {
                group_width: MAX_GROUP_WIDTH,
                id: 1,
                profile: Some(Uuid::new_v4()),
                folded: true,
            },
            StripEntry {
                group_width: MAX_GROUP_WIDTH,
                id: 2,
                profile: None,
                folded: false,
            },
        ];
        assert_eq!(
            visible_strip(&entries, Some(99), MAX_GROUP_WIDTH, &[]),
            0..1
        );
        assert_eq!(visible_strip(&entries, Some(2), MIN_TAB_WIDTH, &[]), 1..2);
        assert_eq!(short_group_name("app-01.example.test"), "app-01");
        assert_eq!(short_group_name("192.0.2.10"), "192.0.2.10");
        assert_eq!(short_group_name("2001:db8::1"), "2001:db8::1");
    }
}
