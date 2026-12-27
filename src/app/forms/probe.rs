use crate::app::{
    connection_progress::{Attempt, Note},
    ui,
};
use gpui::{InteractiveElement, Task};
use rustterm::{
    connection_probe::{ProbeKind, ProbeOutcome},
    i18n::{Message, messages as i18n_key, tr},
};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProbeScope {
    Destination,
    Gateway,
}

impl ProbeScope {
    pub(crate) fn button(
        self,
        test: Option<&ProfileTest>,
        label: &'static str,
    ) -> gpui::Stateful<gpui::Div> {
        let name = match self {
            Self::Destination => "test-profile",
            Self::Gateway => "test-vpn-gateway",
        };
        // A press on Cancel belongs to that attempt, even if it finishes before release.
        let (id, label, unavailable) = match test.filter(|test| test.is_running()) {
            Some(test) if test.scope == self => (
                gpui::ElementId::from((name, test.id)),
                i18n_key::CONNECTIONS_CANCEL_TEST,
                None,
            ),
            Some(_) => (
                name.into(),
                label,
                Some(i18n_key::CONNECTIONS_WAIT_FOR_TEST),
            ),
            None => (name.into(), label, None),
        };
        ui::text_button_with_reason(id, label, ui::ButtonStyle::Neutral, unavailable)
            .debug_selector(move || name.into())
    }
}

pub(crate) struct ProfileTest {
    pub(crate) id: usize,
    pub(crate) scope: ProbeScope,
    status: TestStatus,
    cancel: CancellationToken,
    _task: Task<()>,
    attempt: Attempt,
}

enum TestStatus {
    Running,
    Success(ProbeOutcome, Duration),
    Failed(Message),
}

impl ProfileTest {
    pub(crate) fn new(
        id: usize,
        scope: ProbeScope,
        cancel: CancellationToken,
        task: Task<()>,
        attempt: Attempt,
    ) -> Self {
        Self {
            id,
            scope,
            status: TestStatus::Running,
            cancel,
            _task: task,
            attempt,
        }
    }

    pub(crate) fn finish(&mut self, result: Result<ProbeOutcome, Message>, elapsed: Duration) {
        self.status = match result {
            Ok(outcome) => TestStatus::Success(outcome, elapsed),
            Err(error) => TestStatus::Failed(error),
        };
    }

    pub(crate) fn is_running(&self) -> bool {
        matches!(self.status, TestStatus::Running)
    }

    pub(crate) fn failed(&self) -> bool {
        matches!(self.status, TestStatus::Failed(_))
    }

    pub(crate) fn note(&self, cx: &gpui::App) -> Option<Note> {
        self.attempt.note(self.failed(), cx)
    }

    pub(crate) fn color(&self) -> u32 {
        match self.status {
            TestStatus::Running => ui::colors().muted,
            TestStatus::Success(..) => ui::colors().success,
            TestStatus::Failed(_) => ui::colors().danger,
        }
    }

    pub(crate) fn message(&self) -> String {
        match &self.status {
            TestStatus::Running if self.scope == ProbeScope::Gateway => {
                tr(i18n_key::CONNECTIONS_TESTING_VPN_GATEWAY).into()
            }
            TestStatus::Running => tr(i18n_key::DATABASE_TESTING_CONNECTION).into(),
            TestStatus::Failed(error) => error.render(),
            TestStatus::Success(outcome, elapsed) => success_message(outcome, *elapsed),
        }
    }
}

fn success_message(outcome: &ProbeOutcome, elapsed: Duration) -> String {
    let result_key = match outcome.kind {
        ProbeKind::VpnGateway => i18n_key::CONNECTIONS_VPN_GATEWAY_TEST_SUCCEEDED,
        ProbeKind::ProxyTunnel => i18n_key::CONNECTIONS_PROXY_TEST_SUCCEEDED,
        ProbeKind::Authenticated => i18n_key::CONNECTIONS_SSH_HOST_VERIFICATION_AND_AUTHENTICATION_SUCCEEDED,
        ProbeKind::DatabaseReady => i18n_key::CONNECTIONS_DATABASE_AUTHENTICATION_AND_QUERY_SUCCEEDED,
        ProbeKind::PveReady => i18n_key::PVE_TEST_OK,
        ProbeKind::ElasticsearchReady => i18n_key::ES_CONNECT_OK,
        ProbeKind::SqliteReady => i18n_key::DATABASE_DATABASE_ACCESS_CHECK_SUCCEEDED,
        ProbeKind::TelnetReachable => i18n_key::CONNECTIONS_TELNET_PORT_IS_REACHABLE_LOGIN_WAS_NOT_TESTED,
        ProbeKind::RdpAuthenticated => i18n_key::CONNECTIONS_RDP_TLS_AND_NLA_AUTHENTICATION_SUCCEEDED_DESKTOP_ACTIVATION_WAS_NOT,
    };
    let result = tr(result_key);
    if let Some(server) = &outcome.server {
        rustterm::trf!(
            i18n_key::CONNECTIONS_RESULT_VERSION_ELAPSED_MS,
            result = result,
            product = server.product,
            version = server
                .version
                .as_deref()
                .unwrap_or_else(|| tr(i18n_key::CONNECTIONS_VERSION_UNAVAILABLE)),
            elapsed = elapsed.as_millis(),
        )
    } else {
        rustterm::trf!(
            i18n_key::CONNECTIONS_RESULT_ELAPSED_MS,
            result = result,
            elapsed = elapsed.as_millis(),
        )
    }
}

impl Drop for ProfileTest {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustterm::connection_probe::ServerVersion;

    #[test]
    fn test_feedback_preserves_success_version_and_elapsed_time() {
        let mut outcome = ProbeOutcome {
            kind: ProbeKind::ElasticsearchReady,
            server: Some(ServerVersion {
                product: "Elasticsearch",
                version: Some("7.4.2".into()),
            }),
        };
        let text = success_message(&outcome, Duration::from_millis(42));
        assert!(text.contains(tr(i18n_key::ES_CONNECT_OK)));
        assert!(text.contains("Elasticsearch 7.4.2"));
        assert!(text.contains("42"));
        outcome.server.as_mut().unwrap().version = None;
        let text = success_message(&outcome, Duration::from_millis(42));
        assert!(text.contains(tr(i18n_key::ES_CONNECT_OK)));
        assert!(text.contains(tr(i18n_key::CONNECTIONS_VERSION_UNAVAILABLE)));
        assert!(!text.contains("7.4.2"));
    }

    #[test]
    fn telnet_and_rdp_keep_their_actual_test_scope() {
        for (kind, message) in [
            (ProbeKind::VpnGateway, i18n_key::CONNECTIONS_VPN_GATEWAY_TEST_SUCCEEDED),
            (ProbeKind::ProxyTunnel, i18n_key::CONNECTIONS_PROXY_TEST_SUCCEEDED),
            (ProbeKind::TelnetReachable, i18n_key::CONNECTIONS_TELNET_PORT_IS_REACHABLE_LOGIN_WAS_NOT_TESTED),
            (ProbeKind::RdpAuthenticated, i18n_key::CONNECTIONS_RDP_TLS_AND_NLA_AUTHENTICATION_SUCCEEDED_DESKTOP_ACTIVATION_WAS_NOT),
        ] {
            let text = success_message(&ProbeOutcome { kind, server: None }, Duration::from_millis(42));
            assert!(text.contains(tr(message)));
            assert!(!text.contains(tr(i18n_key::CONNECTIONS_VERSION_UNAVAILABLE)));
        }
    }
}
