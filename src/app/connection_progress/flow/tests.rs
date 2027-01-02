use super::*;
use rustterm::config::{
    CstpGateway, Profile, RdpConfig, SshConfig, Uuid, VpnGateway, WireGuardGateway,
};

impl Note {
    fn at(route: Route, current: Step) -> Self {
        Self {
            attempt: Uuid::new_v4(),
            route,
            current,
            completed: Vec::new(),
            failed: false,
            can_review: false,
        }
    }

    pub(in crate::app) fn desktop_fixture() -> Self {
        let ssh = Profile::ssh(
            "Gateway",
            SshConfig {
                vpn: Some(VpnGateway::AnyConnect(CstpGateway {
                    url: "https://vpn.example".into(),
                    username: "private-user".into(),
                    credential: None,
                })),
                ..Default::default()
            },
        );
        let desktop = Profile::rdp(
            "Desktop",
            RdpConfig {
                ssh_profile: Some(ssh.id),
                ..Default::default()
            },
        );
        Self {
            completed: vec![Step::Vpn, Step::Ssh],
            ..Self::at(Route::to(&desktop, Some(&ssh)), Step::SshAuthentication)
        }
    }
}

#[test]
fn desktop_progress_requires_evidence_and_keeps_authentication_on_its_own_hop() {
    let mut note = Note::desktop_fixture();
    let labels = note
        .route
        .nodes(Node::Tunnel)
        .map(|(_, label, _)| label)
        .collect::<Vec<_>>();
    assert_eq!(
        labels,
        [
            "CSTP",
            tr(key::RDP_STAGE_SSH_TUNNEL),
            tr(key::PORTS_TARGET_PORT),
            "RDP"
        ]
    );
    assert!(!note.detail().contains("private-user"));
    assert!(!note.detail().contains("vpn.example"));
    assert_eq!(note.state(Node::Gateway), State::Passed);
    assert_eq!(note.state(Node::Tunnel), State::Running);
    assert_eq!(note.state(Node::Port), State::Waiting);
    note.failed = true;
    assert_eq!(note.state(Node::Tunnel), State::Failed);
    assert_eq!(note.state(Node::Target), State::Waiting);
    note.failed = false;
    note.completed
        .extend([Step::SshAuthentication, Step::Destination]);
    for stage in [
        ConnectionStage::Negotiation,
        ConnectionStage::Tls,
        ConnectionStage::Authentication,
        ConnectionStage::SessionSetup,
    ] {
        note.current = Step::Rdp(stage);
        assert_eq!(note.state(Node::Target), State::Running);
        assert_eq!(note.state(Node::Tunnel), State::Passed);
        assert_eq!(note.state(Node::Port), State::Passed);
        note.completed.push(note.current);
    }
    // A redirected connection has to open the target port again.
    note.completed.truncate(3);
    note.current = Step::Destination;
    assert_eq!(note.state(Node::Port), State::Running);
    assert_eq!(note.state(Node::Target), State::Waiting);
}

#[test]
fn a_jump_chain_and_the_rdp_tunnel_share_one_active_stop() {
    let mut note = Note::desktop_fixture();
    note.completed = vec![Step::Vpn, Step::Jump(1)];
    note.current = Step::Jump(2);
    assert!(note.caption().contains('2'));
    assert_eq!(note.state(Node::Tunnel), State::Running);
    assert_eq!(note.state(Node::Port), State::Waiting);
    note.completed.push(note.current);
    note.current = Step::Rdp(ConnectionStage::SshTunnel);
    assert_eq!(note.caption(), tr(key::RDP_STAGE_SSH_TUNNEL));
    assert_eq!(note.state(Node::Tunnel), State::Running);
    assert_eq!(note.state(Node::Target), State::Waiting);
}

#[test]
fn a_jump_chain_finishes_before_the_target_ssh_handshake() {
    let profile = Profile::ssh(
        "Jump",
        SshConfig {
            jump_hosts: rustterm::config::ssh::parse_jump_hosts(
                "first.invalid,second.invalid",
                "user",
            )
            .unwrap(),
            ..Default::default()
        },
    );
    let mut note = Note::at(Route::to(&profile, None), Step::Jump(2));
    assert_eq!(
        note.route
            .nodes(Node::Jump)
            .map(|(node, _, _)| node)
            .collect::<Vec<_>>(),
        [Node::Jump, Node::Target, Node::Authentication, Node::Shell]
    );
    note.completed.push(Step::Jump(1));
    assert!(note.caption().contains('2'));
    assert_eq!(note.state(Node::Jump), State::Running);
    assert_eq!(note.state(Node::Target), State::Waiting);
    note.completed.push(note.current);
    note.current = Step::Ssh;
    assert_eq!(note.state(Node::Jump), State::Passed);
    assert_eq!(note.state(Node::Target), State::Running);
}

#[test]
fn an_ssh_session_reports_handshake_authentication_and_shell_separately() {
    let mut note = Note::at(Route::direct(ConnectionKind::Ssh), Step::Ssh);
    let stops = note
        .route
        .nodes(Node::Target)
        .map(|(_, label, _)| label)
        .collect::<Vec<_>>();
    assert_eq!(
        stops,
        [
            "SSH",
            tr(key::CONNECTIONS_FLOW_SIGN_IN),
            tr(key::WORKSPACE_SHELL)
        ]
    );
    assert_eq!(
        note.route
            .for_probe()
            .nodes(Node::Target)
            .map(|(node, _, _)| node)
            .collect::<Vec<_>>(),
        [Node::Target, Node::Authentication],
    );
    for (step, active) in [
        (Step::Ssh, 0),
        (Step::SshAuthentication, 1),
        (Step::Shell, 2),
    ] {
        note.current = step;
        let states = note
            .route
            .nodes(Node::Target)
            .map(|(node, _, _)| note.state(node))
            .collect::<Vec<_>>();
        assert!(states[..active].iter().all(|state| *state == State::Passed));
        assert_eq!(states[active], State::Running);
        assert!(
            states[active + 1..]
                .iter()
                .all(|state| *state == State::Waiting)
        );
        note.completed.push(step);
    }
}

#[test]
fn a_tunneled_database_separates_port_rejection_from_a_service_failure() {
    let mut note = Note::desktop_fixture();
    note.route.target = Some(ConnectionKind::Postgres);
    note.completed.push(Step::SshAuthentication);
    note.current = Step::Destination;
    note.failed = true;
    assert_eq!(note.state(Node::Tunnel), State::Passed);
    assert_eq!(note.state(Node::Port), State::Failed);
    assert_eq!(note.state(Node::Target), State::Waiting);
    note.completed.push(Step::Destination);
    note.current = Step::Service;
    assert_eq!(note.state(Node::Port), State::Passed);
    assert_eq!(note.state(Node::Target), State::Failed);
}

#[test]
fn service_progress_and_copied_failures_name_the_protocol_even_without_the_diagram() {
    for kind in [
        ConnectionKind::Mysql,
        ConnectionKind::Postgres,
        ConnectionKind::ClickHouse,
        ConnectionKind::Pve,
        ConnectionKind::Elasticsearch,
        ConnectionKind::Redis,
        ConnectionKind::Sqlite,
    ] {
        let step = if kind == ConnectionKind::Sqlite {
            Step::DatabaseFile
        } else {
            Step::Service
        };
        let mut note = Note::at(Route::direct(kind), step);
        assert_eq!(note.state(Node::Target), State::Running);
        assert!(
            note.route
                .nodes(Node::Target)
                .all(|(stop, _, _)| stop == Node::Target)
        );
        assert!(note.caption().contains(kind.label()), "{}", note.caption());
        note.failed = true;
        assert!(note.detail().contains(kind.label()), "{}", note.detail());
    }
}

#[test]
fn direct_desktop_starts_at_the_port_without_a_gateway() {
    let note = Note::at(
        Route::direct(ConnectionKind::Rdp),
        Step::Rdp(ConnectionStage::Resolve),
    );
    assert_eq!(note.caption(), tr(key::CONNECTIONS_STEP_DNS));
    assert_eq!(note.state(Node::Port), State::Running);
    assert_eq!(
        note.route
            .nodes(Node::Port)
            .map(|(stop, _, _)| stop)
            .collect::<Vec<_>>(),
        [Node::Port, Node::Target]
    );
}

#[test]
fn a_wireguard_probe_only_displays_its_gateway() {
    let gateway = VpnGateway::WireGuard(WireGuardGateway {
        endpoint: "private.example:51820".into(),
        credential: None,
    });
    let route = Route::gateway(&gateway);
    let labels = route
        .nodes(Node::Gateway)
        .map(|(_, label, _)| label)
        .collect::<Vec<_>>();
    assert_eq!(labels, ["WireGuard"]);
}

#[test]
fn route_captions_follow_the_handshake_and_the_copy_keeps_the_steps() {
    let mut note = Note::desktop_fixture();
    note.completed.clear();
    for (step, caption) in [
        (Step::Vpn, key::CONNECTIONS_FLOW_CSTP),
        (Step::Ssh, key::CONNECTIONS_FLOW_SSH_GATEWAY),
        (Step::SshAuthentication, key::CONNECTIONS_FLOW_SSH_AUTH),
        (Step::Destination, key::CONNECTIONS_FLOW_PORT),
        (
            Step::Rdp(ConnectionStage::Negotiation),
            key::CONNECTIONS_FLOW_NEGOTIATION,
        ),
        (Step::Rdp(ConnectionStage::Tls), key::CONNECTIONS_FLOW_TLS),
        (
            Step::Rdp(ConnectionStage::Authentication),
            key::CONNECTIONS_FLOW_RDP_AUTH,
        ),
        (
            Step::Rdp(ConnectionStage::SessionSetup),
            key::CONNECTIONS_FLOW_SESSION,
        ),
    ] {
        note.current = step;
        assert_eq!(note.caption(), tr(caption));
        note.completed.push(step);
    }
    note.completed.pop();
    note.failed = true;
    let detail = note.detail();
    assert!(detail.starts_with("CSTP → "));
    assert!(detail.contains(tr(key::CONNECTIONS_STEP_TLS)));
    assert!(detail.ends_with(&note.caption()));
}

#[test]
fn a_proxy_target_failure_does_not_blame_the_gateway() {
    let route = Route::gateway(&VpnGateway::Proxy(rustterm::config::ProxyGateway {
        protocol: rustterm::config::ProxyProtocol::Socks5,
        endpoint: "proxy.example:1080".into(),
        username: String::new(),
        credential: None,
    }));
    let mut note = Note::at(route, Step::Destination);
    note.completed.push(Step::Proxy);
    note.failed = true;
    let nodes = note
        .route
        .nodes(note.route.node(note.current))
        .map(|(node, label, _)| (label, note.state(node)))
        .collect::<Vec<_>>();
    assert_eq!(
        nodes,
        [
            ("SOCKS5", State::Passed),
            (tr(key::PORTS_TARGET_PORT), State::Failed)
        ]
    );
}
