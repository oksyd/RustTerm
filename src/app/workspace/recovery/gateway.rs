//! Group only explicit VPN, proxy setup or SSH transport failures on the same saved route.
//! Never infer an outage from localised error messages or target login failures.
use super::{StoppedRetry, Workspace};
use crate::app::connection_kind::ConnectionKind;
use crate::app::{pane::PaneEvent, ui};
use gpui::{App, Context, Div, Window, div, prelude::*, px, rgb};
use rustterm::{
    config::Uuid,
    connection_progress::{SshOutage, Step},
    i18n::messages as key,
};
use std::{
    cmp::Reverse,
    collections::{HashMap, HashSet, VecDeque},
    time::Instant,
};

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Gateway {
    Ssh { profile: Uuid, failure: SshOutage },
    Vpn(Uuid),
    Proxy(Uuid),
}

impl Gateway {
    fn matches_route(self, workspace: &Workspace, id: usize) -> bool {
        match self {
            Self::Ssh { profile, .. } => workspace.ssh_route(id) == Some(profile),
            Self::Vpn(profile) | Self::Proxy(profile) => {
                workspace.pane_profiles.vpn_route(id) == Some(profile)
            }
        }
    }

    fn reached(self, attempt: &crate::app::connection_progress::Attempt) -> bool {
        match self {
            Self::Ssh { .. } => attempt.gateway_reached(),
            Self::Vpn(_) | Self::Proxy(_) => attempt.completed(self.step()),
        }
    }

    fn step(self) -> Step {
        match self {
            Self::Vpn(_) => Step::Vpn,
            Self::Proxy(_) => Step::Proxy,
            Self::Ssh { failure, .. } => match failure {
                SshOutage::Gateway => Step::Ssh,
                SshOutage::Jump(index) => Step::Jump(index),
            },
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
struct Issue {
    gateway: Gateway,
    members: Vec<usize>,
    epoch: u64,
}

/// Only the explicit group action may queue an interactive reconnect. A failed
/// first hop or cancelled login must not prompt for every other session.
pub(super) struct Batch {
    gateway: Gateway,
    pub(super) current: usize,
    waiting: VecDeque<usize>,
    epoch: u64,
}

#[derive(Clone, Copy)]
enum Action {
    Pause,
    Retry,
    Review,
}

impl Workspace {
    fn ssh_route(&self, id: usize) -> Option<Uuid> {
        self.pane_profiles.current(&id)?.connection.ssh_profile()
    }

    fn failed_gateway(&self, id: usize, cx: &App) -> Option<Gateway> {
        let attempt = self.panes.mounted(id)?.ui.attempt.as_ref()?;
        let pane = self.panes.get(&id)?;
        let gateway = if let Some(failure) = attempt.ssh_outage() {
            Gateway::Ssh {
                profile: self.ssh_route(id)?,
                failure,
            }
        } else if pane.connection_failed(cx) {
            // Target refusals after a successful handshake are individual failures.
            let profile = self.pane_profiles.vpn_route(id)?;
            match attempt.current()? {
                Step::Vpn => Gateway::Vpn(profile),
                Step::Proxy => Gateway::Proxy(profile),
                _ => return None,
            }
        } else {
            return None;
        };
        if pane.is_running(cx)
            || self
                .pane_profiles
                .change(id, &self.config.profiles)
                .is_some()
        {
            return None;
        }
        Some(gateway)
    }

    pub(super) fn ssh_gateway_failed(&self, id: usize, cx: &App) -> bool {
        matches!(self.failed_gateway(id, cx), Some(Gateway::Ssh { .. }))
    }

    pub(in crate::app::workspace) fn gateway_issue_step(
        &self,
        id: usize,
        cx: &App,
    ) -> Option<Step> {
        self.failed_gateway(id, cx).map(Gateway::step)
    }

    pub(in crate::app::workspace) fn grouped_gateway(&self, id: usize, cx: &App) -> bool {
        self.failed_gateway(id, cx).is_some_and(|gateway| {
            self.panes
                .keys()
                .any(|&other| other != id && self.failed_gateway(other, cx) == Some(gateway))
        })
    }

    fn gateway_issue(&self, id: usize, cx: &App) -> Option<Issue> {
        let gateway = self.failed_gateway(id, cx)?;
        let mut members: Vec<_> = self
            .panes
            .keys()
            .copied()
            .filter(|&other| self.failed_gateway(other, cx) == Some(gateway))
            .collect();
        members.sort_unstable();
        (members.len() > 1).then(|| Issue {
            gateway,
            members,
            epoch: self.primary.state.prompts.lock_epoch(),
        })
    }

    fn gateway_impact(&self, issue: &Issue) -> String {
        let protocols = issue
            .members
            .iter()
            .filter_map(|id| self.pane_profiles.current(id))
            .map(|profile| ConnectionKind::of(&profile.connection))
            .collect::<Vec<_>>();
        let services = ConnectionKind::ALL
            .into_iter()
            .filter_map(|kind| {
                let count = protocols
                    .iter()
                    .filter(|&&protocol| protocol == kind)
                    .count();
                (count > 0).then(|| format!("{} × {count}", kind.label()))
            })
            .collect::<Vec<_>>()
            .join(" · ");
        rustterm::trf!(
            key::WORKSPACE_GATEWAY_IMPACT,
            count = issue.members.len(),
            services = services
        )
    }

    /// Use one of the already eligible sessions as the probe. Non-retryable
    /// sessions (in particular SQL editors) never enter the automatic queue.
    pub(super) fn gateway_waiters(
        &mut self,
        foreground: gpui::AnyWindowHandle,
        cx: &App,
    ) -> HashSet<usize> {
        let mut routes = HashMap::<Gateway, Vec<usize>>::new();
        for &id in self.panes.keys() {
            if let Some(key) = self.failed_gateway(id, cx)
                && !self.recovery.stopped.contains_key(&id)
                && self.may_auto_reconnect(id, cx)
            {
                routes.entry(key).or_default().push(id);
            }
        }
        let mut waiting = HashSet::new();
        for (key, ids) in routes {
            // The active probe has a new attempt, so it no longer appears in
            // the failed group while negotiating with the gateway.
            if self
                .panes
                .iter()
                .any(|(&id, pane)| pane.is_connecting(cx) && key.matches_route(self, id))
            {
                waiting.extend(ids);
                continue;
            }
            // Prefer the active pane on the first failure. Once a probe owns
            // the countdown, switching tabs must not restart its retry budget.
            let Some(&leader) = ids.iter().min_by_key(|&&id| {
                let attempts = self.recovery.retries.get(&id).map(|retry| retry.attempts);
                let priority = self.recovery_priority(id, foreground).unwrap_or(u8::MAX);
                (Reverse(attempts), priority, id)
            }) else {
                continue;
            };
            if self
                .recovery
                .retries
                .get(&leader)
                .is_some_and(|retry| retry.attempts >= super::MAX_RETRIES)
            {
                for id in ids {
                    self.recovery.stop_reconnect(id, StoppedRetry::Summary);
                }
            } else {
                waiting.extend(ids.into_iter().filter(|&id| id != leader));
            }
        }
        self.recovery.retries.retain(|id, _| !waiting.contains(id));
        waiting
    }

    pub(in crate::app::workspace) fn render_gateway_issue(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let id = self.host(window).focused();
        let issue = self.gateway_issue(id, cx)?;
        let (title, review) = match issue.gateway {
            Gateway::Ssh { profile, .. } => {
                let route = self.config.profiles.iter().find(|p| p.id == profile)?;
                (
                    rustterm::trf!(
                        key::WORKSPACE_GATEWAY_OUTAGE,
                        name = ui::display_name(&route.name)
                    ),
                    key::WORKSPACE_GATEWAY_REVIEW,
                )
            }
            Gateway::Vpn(profile) | Gateway::Proxy(profile) => {
                let route = self.config.vpn_gateways.iter().find(|p| p.id == profile)?;
                let name = ui::display_name(&route.name);
                if matches!(issue.gateway, Gateway::Proxy(_)) {
                    (
                        rustterm::trf!(key::WORKSPACE_PROXY_OUTAGE, name = name),
                        key::WORKSPACE_PROXY_REVIEW,
                    )
                } else {
                    (
                        rustterm::trf!(key::WORKSPACE_VPN_OUTAGE, name = name),
                        key::WORKSPACE_VPN_REVIEW,
                    )
                }
            }
        };
        let mut impact = self.gateway_impact(&issue);
        if let Some(progress) = issue.members.iter().find_map(|&member| {
            self.recovery.retries.get(&member)?;
            self.recovery.progress(member, Instant::now())
        }) {
            impact.push_str(" · ");
            impact.push_str(&progress.label());
        }
        let running = self
            .recovery
            .gateway_retries
            .iter()
            .any(|batch| batch.gateway == issue.gateway);
        let can_pause = running
            || (self.config.settings.auto_reconnect
                && issue.members.iter().any(|&id| {
                    !self.recovery.stopped.contains_key(&id) && self.may_auto_reconnect(id, cx)
                }));
        let button = |name: &'static str, label, action, style| {
            let issue = issue.clone();
            ui::text_button(name, label, style)
                .debug_selector(move || name.into())
                .tab_index(0)
                .on_click(cx.listener(move |ws, _, window, cx| {
                    if ws.host(window).focused() == id
                        && ws.gateway_issue(id, cx).as_ref() == Some(&issue)
                        && !ws.closing
                        && !ws.lock_screen.locked
                        && !ws.retry_window_busy(id, window, cx)
                    {
                        ws.gateway_action(id, &issue, action, window, cx);
                    }
                }))
        };
        Some(
            div()
                .flex()
                .flex_wrap()
                .flex_shrink_0()
                .items_center()
                .gap(px(6.))
                .px(px(10.))
                .py(px(6.))
                .text_size(px(12.))
                .bg(rgb(ui::colors().raised))
                .border_b_1()
                .border_color(rgb(ui::colors().border))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w(px(160.))
                        .child(div().truncate().child(title))
                        .child(
                            div()
                                .truncate()
                                .text_color(rgb(ui::colors().muted))
                                .child(impact),
                        ),
                )
                .child(button(
                    "gateway-review",
                    review,
                    Action::Review,
                    ui::ButtonStyle::Neutral,
                ))
                .when(can_pause, |d| {
                    d.child(button(
                        "gateway-pause",
                        key::WORKSPACE_GATEWAY_PAUSE,
                        Action::Pause,
                        ui::ButtonStyle::Neutral,
                    ))
                })
                .when(!running, |d| {
                    d.child(button(
                        "gateway-retry",
                        key::WORKSPACE_GATEWAY_RETRY,
                        Action::Retry,
                        ui::ButtonStyle::Primary,
                    ))
                }),
        )
    }

    fn gateway_action(
        &mut self,
        id: usize,
        issue: &Issue,
        action: Action,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(action, Action::Review) {
            self.review_connection(id, window, cx);
            return;
        }
        for &member in &issue.members {
            self.recovery.stop_reconnect(member, StoppedRetry::Summary);
        }
        self.recovery
            .gateway_retries
            .retain(|batch| batch.gateway != issue.gateway);
        if matches!(action, Action::Retry) {
            self.recovery.gateway_retries.push(Batch {
                gateway: issue.gateway,
                current: id,
                waiting: issue
                    .members
                    .iter()
                    .copied()
                    .filter(|&other| other != id)
                    .collect(),
                epoch: issue.epoch,
            });
            self.pane_event(&PaneEvent::Reconnect(id), window, cx);
        }
        cx.notify();
    }

    pub(super) fn advance_gateway_retries(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for batch in std::mem::take(&mut self.recovery.gateway_retries) {
            self.advance_gateway_retry(batch, window, cx);
        }
    }

    fn advance_gateway_retry(
        &mut self,
        mut batch: Batch,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = batch.current;
        if batch.epoch != self.primary.state.prompts.lock_epoch()
            || !batch.gateway.matches_route(self, id)
            || self
                .pane_profiles
                .change(id, &self.config.profiles)
                .is_some()
        {
            return;
        }
        if self.retry_window_busy(id, window, cx)
            || self
                .panes
                .get(&id)
                .is_some_and(|pane| pane.is_connecting(cx))
        {
            self.recovery.gateway_retries.push(batch);
            return;
        }
        let reached = self
            .panes
            .mounted(id)
            .and_then(|entry| entry.ui.attempt.as_ref())
            .is_some_and(|attempt| batch.gateway.reached(attempt));
        if !reached {
            cx.notify();
            return;
        }
        while let Some(&next) = batch.waiting.front() {
            if self.failed_gateway(next, cx) != Some(batch.gateway) {
                batch.waiting.pop_front();
                continue;
            }
            if self.retry_window_busy(next, window, cx) {
                self.recovery.gateway_retries.push(batch);
                return;
            }
            batch.waiting.pop_front();
            let gateway = batch.gateway;
            batch.current = next;
            self.recovery.gateway_retries.push(batch);
            self.in_pane_window(next, window, cx, move |ws, window, cx| {
                if ws
                    .recovery
                    .gateway_retries
                    .iter()
                    .any(|batch| batch.current == next)
                    && ws.failed_gateway(next, cx) == Some(gateway)
                {
                    ws.pane_event(&PaneEvent::Reconnect(next), window, cx);
                }
            });
            return;
        }
        cx.notify();
    }
}
