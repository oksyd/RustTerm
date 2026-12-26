//! Transient feedback for one launch. No timers or subscriptions survive a retry.
use gpui::{App, Context, Task};
use rustterm::{
    config::Uuid,
    connection_progress::{Path, Progress, SshOutage, Step},
    i18n::{messages as key, tr},
    rdp::ConnectionStage,
};
use std::time::{Duration, Instant};
use tokio::sync::watch;

pub(super) struct Attempt {
    pub id: Uuid,
    path: watch::Receiver<Path>,
    visible_at: Instant,
    _watch: Task<()>,
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Note {
    completed: Vec<Step>,
    pub current: Step,
    pub failed: bool,
    pub can_review: bool,
}

impl Attempt {
    pub fn start<T: 'static>(cx: &mut Context<T>) -> (Progress, Self) {
        let (progress, path) = Progress::channel();
        let mut changes = path.clone();
        let delay = Duration::from_millis(750);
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
                path,
                visible_at,
                _watch: task,
            },
        )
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
        if !failed && cx.background_executor().now() < self.visible_at {
            return None;
        }
        Some(Note {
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
        let stage = stage_label(self.current);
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
            .map(|step| stage_label(*step))
            .collect::<Vec<_>>();
        steps.push(self.label());
        steps.join(" → ")
    }
}

fn stage_label(step: Step) -> String {
    tr(match step {
        Step::Vpn => key::CONNECTIONS_STEP_VPN,
        Step::Proxy => key::WORKSPACE_STEP_PROXY,
        Step::Jump(hop) => return rustterm::trf!(key::CONNECTIONS_STEP_JUMP, hop = hop),
        Step::Ssh => key::CONNECTIONS_STEP_SSH,
        Step::SshAuthentication => key::CONNECTIONS_SSH_AUTHENTICATION,
        Step::Shell => key::CONNECTIONS_STEP_SHELL,
        Step::Destination => key::CONNECTIONS_STEP_DESTINATION,
        Step::Service => key::CONNECTIONS_STEP_SERVICE,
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
