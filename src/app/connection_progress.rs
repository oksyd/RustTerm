//! Transient feedback for one launch. No timers or subscriptions survive a retry.
mod flow;

use super::connection_kind::{ConnectionKind, VpnKind};
pub(super) use flow::FlowOptions;
use gpui::{App, Context, Task, Window};
use rustterm::{
    config::{Connection, Profile, Uuid, VpnGateway},
    connection_progress::{Path, Progress, SshOutage, Step},
    i18n::{messages as key, tr},
    rdp::ConnectionStage,
};
use std::time::{Duration, Instant};
use tokio::sync::watch;

pub(super) struct Attempt {
    pub id: Uuid,
    pub card_dismissed: bool,
    route: Route,
    path: watch::Receiver<Path>,
    feedback: Feedback,
    _watch: Task<()>,
}

/// Only the first usable session can acknowledge a launch. Hidden tabs and
/// sessions that already had time to show the route never replay it.
enum Feedback {
    WaitingUntil(Instant),
    QuickSince(Instant),
    Quiet,
}

pub(super) fn animations_allowed(window: &Window, cx: &App) -> bool {
    window.is_window_active()
        && !cx.reduce_motion()
        && super::ui::RenderPolicy::for_window(window, cx).animations()
}

/// A snapshot of public protocol names, independent of future profile edits.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Route {
    gateway: Option<VpnKind>,
    via: Option<SshHop>,
    target: Option<ConnectionKind>,
    open_shell: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SshHop {
    Jump,
    Tunnel,
}

impl Route {
    pub fn direct(kind: ConnectionKind) -> Self {
        Self {
            gateway: None,
            via: None,
            target: Some(kind),
            open_shell: kind == ConnectionKind::Ssh,
        }
    }

    pub fn to(profile: &Profile, tunnel: Option<&Profile>) -> Self {
        Self {
            gateway: tunnel
                .unwrap_or(profile)
                .connection
                .vpn_gateway()
                .map(VpnKind::from),
            via: match (tunnel, &profile.connection) {
                (Some(_), _) => Some(SshHop::Tunnel),
                (_, Connection::Ssh(ssh)) if !ssh.jump_hosts.is_empty() => Some(SshHop::Jump),
                _ => None,
            },
            ..Self::direct(ConnectionKind::of(&profile.connection))
        }
    }

    /// A connection test authenticates without opening an interactive shell.
    pub fn for_probe(mut self) -> Self {
        self.open_shell = false;
        self
    }

    fn service_name(self) -> &'static str {
        self.target.map_or_else(
            || tr(key::CONNECTIONS_TARGET_SERVICE),
            ConnectionKind::label,
        )
    }

    pub fn gateway(gateway: &VpnGateway) -> Self {
        Self {
            gateway: Some(gateway.into()),
            via: None,
            target: None,
            open_shell: false,
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Note {
    pub attempt: Uuid,
    route: Route,
    completed: Vec<Step>,
    pub current: Step,
    pub failed: bool,
    pub can_review: bool,
}

impl Attempt {
    pub fn start<T: 'static>(route: Route, cx: &mut Context<T>) -> (Progress, Self) {
        let (progress, path) = Progress::channel();
        let mut changes = path.clone();
        let delay = Duration::from_millis(350);
        let visible_at = cx.background_executor().now() + delay;
        let timer = cx.background_executor().timer(delay);
        let task = cx.spawn(async move |owner, cx| {
            timer.await;
            loop {
                if changes.borrow_and_update().ready {
                    break;
                }
                if owner.update(cx, |_, cx| cx.notify()).is_err()
                    || changes.changed().await.is_err()
                {
                    break;
                }
            }
        });
        (
            progress,
            Self {
                id: Uuid::new_v4(),
                card_dismissed: false,
                route,
                path,
                feedback: Feedback::WaitingUntil(visible_at),
                _watch: task,
            },
        )
    }

    pub fn session_ready(&mut self, foreground: bool, now: Instant) {
        // Reconnect can reuse a view. Its notification must agree with the
        // current attempt's transport, which may still be authenticating.
        if let Feedback::WaitingUntil(deadline) = self.feedback
            && self.path.borrow().ready
        {
            self.feedback = if foreground && now < deadline {
                Feedback::QuickSince(now)
            } else {
                Feedback::Quiet
            };
        }
    }

    pub fn stop_quick_feedback(&mut self) {
        if matches!(self.feedback, Feedback::QuickSince(_)) {
            self.feedback = Feedback::Quiet;
        }
    }

    pub fn quick_progress(&self, now: Instant) -> Option<f32> {
        const DURATION: Duration = Duration::from_millis(240);
        let Feedback::QuickSince(start) = self.feedback else {
            return None;
        };
        let elapsed = now.saturating_duration_since(start);
        (elapsed < DURATION).then(|| elapsed.div_duration_f32(DURATION))
    }

    pub fn ssh_outage(&self) -> Option<SshOutage> {
        self.path.borrow().ssh_outage
    }

    pub fn current(&self) -> Option<Step> {
        self.path.borrow().current
    }

    pub fn completed(&self, step: Step) -> bool {
        self.path.borrow().completed.contains(&step)
    }

    pub fn ssh_password_rejected(&self) -> bool {
        self.path.borrow().ssh_password_rejected
    }

    pub fn subscribe(&self) -> watch::Receiver<Path> {
        self.path.clone()
    }

    pub fn gateway_reached(&self) -> bool {
        let path = self.path.borrow();
        path.ssh_outage.is_none()
            && (path.ready || path.completed.contains(&Step::SshAuthentication))
    }

    pub fn note(&self, failed: bool, cx: &App) -> Option<Note> {
        let path = self.path.borrow();
        let current = path.current?;
        if !failed
            && !matches!(self.feedback, Feedback::WaitingUntil(at) if cx.background_executor().now() >= at)
        {
            return None;
        }
        Some(Note {
            attempt: self.id,
            route: self.route,
            current,
            completed: path.completed.clone(),
            failed,
            can_review: failed,
        })
    }
}

pub(super) fn gateway_step(step: Step) -> bool {
    matches!(
        step,
        Step::Vpn | Step::Proxy | Step::Jump(_) | Step::Ssh | Step::SshAuthentication
    )
}

impl Note {
    pub fn label(&self) -> String {
        let stage = self.stage_label(self.current);
        if self.failed {
            rustterm::trf!(key::CONNECTIONS_STEP_FAILED, stage = stage)
        } else {
            rustterm::trf!(key::CONNECTIONS_STEP_PENDING, stage = stage)
        }
    }

    pub fn detail(&self) -> String {
        let mut steps = self
            .completed
            .iter()
            .map(|step| self.stage_label(*step))
            .collect::<Vec<_>>();
        steps.push(self.label());
        steps.join(" → ")
    }

    fn stage_label(&self, step: Step) -> String {
        if matches!(step, Step::Vpn | Step::Proxy)
            && let Some(protocol) = self.route.gateway
        {
            return protocol.label().into();
        }
        tr(match step {
            Step::Vpn => key::CONNECTIONS_STEP_VPN,
            Step::Proxy => key::WORKSPACE_STEP_PROXY,
            Step::Jump(hop) => return rustterm::trf!(key::CONNECTIONS_STEP_JUMP, hop = hop),
            Step::Ssh if self.route.via == Some(SshHop::Tunnel) => key::RDP_STAGE_SSH_TUNNEL,
            Step::Ssh => key::CONNECTIONS_STEP_SSH,
            Step::SshAuthentication => key::CONNECTIONS_SSH_AUTHENTICATION,
            Step::Shell => key::CONNECTIONS_STEP_SHELL,
            Step::Destination => key::CONNECTIONS_STEP_DESTINATION,
            Step::Service => {
                return rustterm::trf!(
                    key::CONNECTIONS_STEP_SERVICE,
                    service = self.route.service_name()
                );
            }
            Step::DatabaseFile => key::CONNECTIONS_STEP_DATABASE_FILE,
            Step::Rdp(ConnectionStage::Resolve) => key::CONNECTIONS_STEP_DNS,
            Step::Rdp(ConnectionStage::Negotiation) => key::CONNECTIONS_STEP_NEGOTIATION,
            Step::Rdp(ConnectionStage::Tls) => key::CONNECTIONS_STEP_TLS,
            Step::Rdp(ConnectionStage::Authentication) => key::CONNECTIONS_STEP_RDP_AUTH,
            Step::Rdp(ConnectionStage::SessionSetup) => key::CONNECTIONS_STEP_SESSION,
            Step::Rdp(stage) => return stage.to_string(),
        })
        .into()
    }
}
