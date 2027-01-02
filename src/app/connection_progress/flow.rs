//! Group detailed transport events into the few stops on the selected route.
use super::{ConnectionKind, ConnectionStage, Note, Route, SshHop, Step, VpnKind, key, tr};
use crate::app::ui::{self, Icon};
use gpui::{
    Animation, AnimationExt as _, AnyElement, App, Div, SharedString, Window, div, ease_out_quint,
    prelude::*, pulsating_between, px, relative, rgb,
};
use std::time::Duration;

#[cfg(test)]
mod tests;

#[derive(Default)]
pub(in crate::app) struct FlowOptions {
    pub compact: bool,
    pub waiting_for_frame: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Node {
    Gateway,
    Jump,
    Tunnel,
    Port,
    Target,
    Authentication,
    Shell,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Waiting,
    Running,
    Passed,
    Failed,
}

impl Route {
    fn separate_port(self) -> bool {
        self.target == Some(ConnectionKind::Rdp)
            || (self.via == Some(SshHop::Tunnel) && self.target != Some(ConnectionKind::Telnet))
    }

    fn node(self, step: Step) -> Node {
        match step {
            Step::Vpn | Step::Proxy => Node::Gateway,
            Step::Jump(_) if self.via == Some(SshHop::Jump) => Node::Jump,
            Step::Jump(_) | Step::Ssh | Step::SshAuthentication
                if self.via == Some(SshHop::Tunnel) =>
            {
                Node::Tunnel
            }
            Step::SshAuthentication => Node::Authentication,
            Step::Shell => Node::Shell,
            Step::Rdp(ConnectionStage::SshTunnel) => Node::Tunnel,
            Step::Rdp(
                ConnectionStage::Resolve | ConnectionStage::Connect | ConnectionStage::SocketSetup,
            ) => Node::Port,
            Step::Destination if self.separate_port() || self.target.is_none() => Node::Port,
            _ => Node::Target,
        }
    }

    fn nodes(self, current: Node) -> impl Iterator<Item = (Node, &'static str, Icon)> {
        // A proxy-only test can reach the proxy and then fail to open the requested port.
        let port = self.separate_port() || current == Node::Port;
        [
            self.gateway
                .map(|kind| (Node::Gateway, kind.label(), Icon::Shield)),
            self.via.map(|hop| match hop {
                SshHop::Jump => (Node::Jump, tr(key::CONNECTIONS_FLOW_JUMP), Icon::Ssh),
                SshHop::Tunnel => (Node::Tunnel, tr(key::RDP_STAGE_SSH_TUNNEL), Icon::Ssh),
            }),
            port.then(|| (Node::Port, tr(key::PORTS_TARGET_PORT), Icon::Connections)),
            self.target
                .map(|kind| (Node::Target, kind.label(), kind.icon())),
            (self.target == Some(ConnectionKind::Ssh)).then(|| {
                (
                    Node::Authentication,
                    tr(key::CONNECTIONS_FLOW_SIGN_IN),
                    Icon::Key,
                )
            }),
            self.open_shell
                .then(|| (Node::Shell, tr(key::WORKSPACE_SHELL), Icon::Terminal)),
        ]
        .into_iter()
        .flatten()
    }
}

impl Note {
    fn state(&self, node: Node) -> State {
        // A completed handshake does not finish SSH while authentication is still running.
        if self.route.node(self.current) == node {
            return if self.failed {
                State::Failed
            } else {
                State::Running
            };
        }
        if self
            .completed
            .iter()
            .any(|&step| self.route.node(step) == node)
        {
            State::Passed
        } else {
            State::Waiting
        }
    }

    fn caption(&self) -> String {
        if self.failed {
            return self.label();
        }
        tr(match self.current {
            Step::Vpn if self.route.gateway == Some(VpnKind::AnyConnect) => {
                key::CONNECTIONS_FLOW_CSTP
            }
            Step::Vpn | Step::Proxy => {
                return rustterm::trf!(
                    key::CONNECTIONS_FLOW_GATEWAY,
                    protocol = self.stage_label(self.current)
                );
            }
            Step::Ssh if self.route.via == Some(SshHop::Tunnel) => {
                key::CONNECTIONS_FLOW_SSH_GATEWAY
            }
            Step::Ssh => key::CONNECTIONS_FLOW_SSH,
            Step::SshAuthentication => key::CONNECTIONS_FLOW_SSH_AUTH,
            Step::Shell => key::CONNECTIONS_FLOW_SHELL,
            Step::Destination => key::CONNECTIONS_FLOW_PORT,
            Step::DatabaseFile => key::CONNECTIONS_FLOW_DATABASE_FILE,
            Step::Service => {
                return rustterm::trf!(
                    key::CONNECTIONS_FLOW_SERVICE,
                    service = self.route.service_name()
                );
            }
            Step::Rdp(ConnectionStage::Negotiation) => key::CONNECTIONS_FLOW_NEGOTIATION,
            Step::Rdp(ConnectionStage::Tls) => key::CONNECTIONS_FLOW_TLS,
            Step::Rdp(ConnectionStage::Authentication) => key::CONNECTIONS_FLOW_RDP_AUTH,
            Step::Rdp(ConnectionStage::SessionSetup) => key::CONNECTIONS_FLOW_SESSION,
            _ => return self.stage_label(self.current),
        })
        .into()
    }

    pub fn flow(
        &self,
        options: FlowOptions,
        window: &Window,
        cx: &App,
    ) -> impl IntoElement + use<> {
        let FlowOptions {
            compact,
            waiting_for_frame: connected,
        } = options;
        let animate = !connected && !self.failed && super::animations_allowed(window, cx);
        let style = Style { compact, animate };
        let mut track = div().w_full().flex().items_start();
        let mut nodes = self.route.nodes(self.route.node(self.current)).peekable();
        while let Some((node, label, icon)) = nodes.next() {
            let state = if connected {
                State::Passed
            } else {
                self.state(node)
            };
            let connect = nodes.peek().is_some();
            track = track.child(style.stop(node, label, icon, state, connect));
        }
        let caption = if connected {
            tr(key::RDP_WAITING_FOR_THE_FIRST_DESKTOP_FRAME).into()
        } else {
            self.caption()
        };
        div()
            .id(self.attempt)
            .debug_selector(|| "connection-flow".into())
            .w_full()
            .min_w_0()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(if compact { 4. } else { 10. }))
            .child(track)
            .child(style.caption(caption, self.failed))
    }
}

#[derive(Clone, Copy)]
struct Style {
    compact: bool,
    animate: bool,
}

impl Style {
    fn diameter(self) -> f32 {
        if self.compact { 32. } else { 42. }
    }

    fn stop(self, node: Node, label: &'static str, icon: Icon, state: State, connect: bool) -> Div {
        let colors = ui::colors();
        let text = match state {
            State::Running => colors.accent,
            State::Passed => colors.text,
            State::Failed => colors.danger,
            State::Waiting => colors.muted,
        };
        div()
            .debug_selector(move || {
                match node {
                    Node::Gateway => "connection-flow-gateway",
                    Node::Jump => "connection-flow-jump",
                    Node::Tunnel => "connection-flow-ssh-tunnel",
                    Node::Port => "connection-flow-port",
                    Node::Target => "connection-flow-target",
                    Node::Authentication => "connection-flow-auth",
                    Node::Shell => "connection-flow-shell",
                }
                .into()
            })
            .relative()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(if self.compact { 2. } else { 4. }))
            .when(connect, |stop| stop.child(self.line(node, state)))
            .child(self.marker(node, icon, state))
            .child(
                div()
                    .max_w(relative(1.))
                    .truncate()
                    .text_size(px(12.))
                    .text_color(rgb(text))
                    .child(label),
            )
    }

    fn line(self, node: Node, state: State) -> Div {
        let colors = ui::colors();
        let mut track = div()
            .w_full()
            .h(px(2.))
            .rounded_full()
            .bg(rgb(colors.muted).opacity(0.22));
        if state == State::Passed {
            let fill = div()
                .h_full()
                .rounded_full()
                .bg(rgb(colors.success).opacity(0.86));
            track = track.child(if self.animate {
                fill.with_animation(
                    ("connection-line", node as usize),
                    Animation::new(Duration::from_millis(360)).with_easing(ease_out_quint()),
                    |line, t| line.w(relative(t)),
                )
                .into_any_element()
            } else {
                fill.w_full().into_any_element()
            });
        }
        let radius = self.diameter() / 2.;
        div()
            .absolute()
            .left(relative(0.5))
            .top(px(radius - 1.))
            .w_full()
            .px(px(radius + 2.))
            .child(track)
    }

    fn marker(self, node: Node, icon: Icon, state: State) -> Div {
        let colors = ui::colors();
        let (glyph, color, selector) = match state {
            State::Passed => (Icon::Check, colors.success, "connection-step-complete"),
            State::Failed => (Icon::Close, colors.danger, "connection-step-failed"),
            State::Running => (icon, colors.accent, "connection-step-active"),
            State::Waiting => (icon, colors.faint, "connection-step-waiting"),
        };
        let active = state == State::Running;
        let color = rgb(color);
        let circle = div()
            .size(px(if self.compact { 24. } else { 31. }))
            .flex()
            .items_center()
            .justify_center()
            .rounded_full()
            .bg(match state {
                State::Running => color,
                State::Waiting => rgb(colors.raised),
                _ => color.opacity(0.12),
            })
            .border_1()
            .border_color(color.opacity(0.45))
            .child(
                ui::icon(glyph)
                    .size(px(if self.compact { 14. } else { 16. }))
                    .text_color(if active { rgb(colors.on_accent) } else { color }),
            );
        let circle = if self.animate {
            circle
                .with_animation(
                    (selector, node as usize),
                    Animation::new(Duration::from_millis(220)).with_easing(ease_out_quint()),
                    |circle, t| circle.opacity(0.55 + 0.45 * t),
                )
                .into_any_element()
        } else {
            circle.into_any_element()
        };
        div()
            .debug_selector(move || selector.into())
            .relative()
            .size(px(self.diameter()))
            .flex()
            .items_center()
            .justify_center()
            .when(active && self.animate, |marker| {
                marker.child(
                    div()
                        .absolute()
                        .size_full()
                        .rounded_full()
                        .bg(color)
                        .debug_selector(|| "connection-step-pulse".into())
                        .with_animation(
                            ("connection-pulse", node as usize),
                            Animation::new(Duration::from_millis(1450))
                                .repeat_synced()
                                .with_max_fps(30.)
                                .with_easing(pulsating_between(0.07, 0.23)),
                            |halo, opacity| halo.opacity(opacity),
                        ),
                )
            })
            .child(circle)
    }

    fn caption(self, text: String, failed: bool) -> AnyElement {
        let colors = ui::colors();
        let text = SharedString::from(text);
        let caption = div()
            .max_w(relative(1.))
            .whitespace_normal()
            .text_center()
            .text_size(px(if self.compact { 12. } else { 13. }))
            .text_color(rgb(if failed { colors.danger } else { colors.text }))
            .child(text.clone());
        if !self.animate {
            return caption.into_any_element();
        }
        caption
            .with_animation(
                text,
                Animation::new(Duration::from_millis(240)).with_easing(ease_out_quint()),
                |row, t| {
                    row.opacity(0.35 + 0.65 * t)
                        .relative()
                        .top(px((1. - t) * 4.))
                },
            )
            .into_any_element()
    }
}
