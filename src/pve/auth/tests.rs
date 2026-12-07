use super::*;

#[test]
fn only_methods_in_the_signed_challenge_are_offered() {
    let challenge = |payload: &str| {
        let encoded =
            percent_encoding::utf8_percent_encode(payload, percent_encoding::NON_ALPHANUMERIC);
        TicketReply {
            ticket: format!("PVE:!tfa!{encoded}:ABC::signature"),
            username: Some("alice@pam".into()),
            csrf: None,
            need_tfa: false,
        }
    };
    let choices = challenge(r#"{"totp":true,"recovery":[0,2],"webauthn":{"string":"&+a"}}"#)
        .factors()
        .unwrap()
        .unwrap();
    assert_eq!(choices.answer("000123").unwrap().expose(), "totp:000123");
    assert_eq!(
        choices.answer("abcd-ef01-2345-6789").unwrap().expose(),
        "recovery:abcd-ef01-2345-6789"
    );
    let only_totp = challenge(r#"{"totp":true,"recovery":[]}"#)
        .factors()
        .unwrap()
        .unwrap();
    assert!(only_totp.answer("abcd-ef01-2345-6789").is_err());
    let only_recovery = challenge(r#"{"recovery":[3]}"#).factors().unwrap().unwrap();
    assert!(only_recovery.answer("123456").is_err());
    assert!(matches!(
        challenge(r#"{"webauthn":{},"recovery":[]}"#).factors(),
        Err(PveError::UnsupportedFactor)
    ));
}

use crate::connection_probe::{self, ProbeKind, ProbeRequest};
use crate::pve::{
    PveClient,
    tests::{ApiRequest, endpoint, exchange},
};
use tokio::sync::mpsc;

const USER: &str = "alice@pam";
const PASSWORD: &str = " punctuation +&=% 密码 ";
const TICKET: &str = "PVE:alice@pam:1234::ab+/=";
const RENEWED: &str = "PVE:alice@pam:5678::cd+/=";
const TICKET_PATH: &str = "POST /api2/json/access/ticket";
const VERSION: &str = "GET /api2/json/version";
const RESOURCES: &str = "GET /api2/json/cluster/resources?type=vm";

fn login_form(request: &ApiRequest) -> std::collections::HashMap<String, String> {
    assert!(!request.headers.contains_key("authorization"));
    assert!(!request.headers.contains_key("cookie"));
    assert!(!request.headers.contains_key("csrfpreventiontoken"));
    assert_eq!(
        request.headers["content-type"],
        "application/x-www-form-urlencoded"
    );
    let fields: std::collections::HashMap<_, _> =
        form_urlencoded::parse(&request.body).into_owned().collect();
    assert_eq!(fields["username"], USER);
    fields
}

fn verify_read(req: &ApiRequest, ticket: &str) {
    assert!(!req.headers.contains_key("authorization"));
    assert!(!req.headers.contains_key("csrfpreventiontoken"));
    assert!(req.body.is_empty());
    let cookie = req.headers["cookie"]
        .strip_prefix("PVEAuthCookie=")
        .unwrap();
    assert_eq!(percent_decode_str(cookie).decode_utf8().unwrap(), ticket);
}

fn session(ticket: &str) -> String {
    serde_json::json!({"ticket":ticket,"username":USER,"CSRFPreventionToken":"csrf"}).to_string()
}

#[tokio::test]
async fn password_probe_completes_the_servers_second_factor_before_reporting_its_version() {
    for (methods, answer, expected) in [
        (r#"{"totp":true}"#, "000123", "totp:000123"),
        (
            r#"{"recovery":[1,3]}"#,
            "abcd-0123-abcd-0123",
            "recovery:abcd-0123-abcd-0123",
        ),
    ] {
        let (mut config, listener, acceptor) = endpoint().await;
        config.auth = PveAuth::Password(USER.into());
        let host = listener.local_addr().unwrap().to_string();
        let server = tokio::spawn(async move {
            let payload = utf8_percent_encode(methods, NON_ALPHANUMERIC);
            let partial = format!("PVE:!tfa!{payload}:1234::+/=");
            let req = exchange(
                &listener,
                &acceptor,
                TICKET_PATH,
                "200 OK",
                &session(&partial),
            )
            .await;
            let fields = login_form(&req);
            assert_eq!(fields["password"], PASSWORD);
            assert_eq!(fields["new-format"], "1");
            let completed = serde_json::json!({"ticket":TICKET}).to_string();
            let req = exchange(&listener, &acceptor, TICKET_PATH, "200 OK", &completed).await;
            let fields = login_form(&req);
            assert_eq!(fields["password"], expected);
            assert_eq!(fields["tfa-challenge"], partial);
            let req = exchange(
                &listener,
                &acceptor,
                VERSION,
                "200 OK",
                r#"{"version":"9.1"}"#,
            )
            .await;
            verify_read(&req, TICKET);
        });
        let (prompts, mut rx) = mpsc::channel::<AuthenticationChallenge>(1);
        let ui = tokio::spawn(async move {
            let prompt = rx.recv().await.unwrap();
            assert_eq!(prompt.service, AuthenticationService::Pve);
            assert_eq!(prompt.host, host);
            assert_eq!(prompt.username, USER);
            assert_eq!(prompt.prompts.len(), 1);
            assert!(!prompt.prompts[0].echo);
            assert!(prompt.reply.send(vec![Secret::new(answer.into())]).is_ok());
            prompt.cancelled.cancelled().await;
            assert!(rx.recv().await.is_none());
        });
        let result = connection_probe::test_with_authentication(
            ProbeRequest {
                profile: crate::config::Profile::pve("Lab", config),
                secret: Secret::new(PASSWORD.into()),
                vpn_secret: None,
                sentinel_secret: None,
                ssh: None,
            },
            mpsc::channel(1).0,
            mpsc::channel(1).0,
            Some(prompts),
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(result.kind, ProbeKind::PveReady);
        assert_eq!(result.server.unwrap().version.as_deref(), Some("9.1"));
        server.await.unwrap();
        ui.await.unwrap();
    }
}

#[tokio::test]
async fn concurrent_reads_renew_once_then_a_rejected_write_expires_the_session_without_replay() {
    let (mut config, listener, acceptor) = endpoint().await;
    config.auth = PveAuth::Password(USER.into());
    let server = tokio::spawn(async move {
        let first = exchange(
            &listener,
            &acceptor,
            TICKET_PATH,
            "200 OK",
            &session(TICKET),
        )
        .await;
        assert_eq!(login_form(&first)["password"], PASSWORD);
        let req = exchange(
            &listener,
            &acceptor,
            VERSION,
            "200 OK",
            r#"{"version":"9.1"}"#,
        )
        .await;
        verify_read(&req, TICKET);
        let renew = exchange(
            &listener,
            &acceptor,
            TICKET_PATH,
            "200 OK",
            &session(RENEWED),
        )
        .await;
        assert_eq!(login_form(&renew)["password"], TICKET);
        for _ in 0..2 {
            let req = exchange(&listener, &acceptor, RESOURCES, "200 OK", "[]").await;
            verify_read(&req, RENEWED);
        }
        let req = exchange(
            &listener,
            &acceptor,
            "POST /api2/json/nodes/alpha/qemu/101/status/start",
            "401 Unauthorized",
            "null",
        )
        .await;
        assert_eq!(req.headers["csrfpreventiontoken"], "csrf");
        listener
    });
    let client = PveClient::connect(config, Secret::new(PASSWORD.into()), None)
        .await
        .unwrap();
    let Authentication::Session(slot) = &client.http.authentication else {
        panic!("expected ticket credentials")
    };
    let old_cookie = {
        let mut state = slot.lock().await;
        let ticket = state.as_mut().unwrap();
        ticket.renew_at = Instant::now();
        ticket.cookie.clone()
    };
    let (one, two) = tokio::join!(client.vms(), client.vms());
    assert!(one.unwrap().is_empty() && two.unwrap().is_empty());
    assert!(matches!(
        client.http.authentication.reject_cookie(&old_cookie).await,
        PveError::Http(401)
    ));
    let vm = crate::pve::tests::sample_vm();
    assert!(matches!(
        client.power(&vm, crate::pve::PowerAction::Start).await,
        Err(PveError::SessionExpired)
    ));
    assert!(matches!(client.vms().await, Err(PveError::SessionExpired)));
    let listener = server.await.unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(60), listener.accept())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn password_probe_checks_the_private_node_certificate_before_sending_credentials() {
    use crate::connection_probe::{ProbeError, ProbePrompts};
    use tokio::io::AsyncReadExt;
    for trust in [false, true] {
        let (mut config, listener, acceptor) = endpoint().await;
        config.auth = PveAuth::Password(USER.into());
        config.ca_file = None;
        let address = listener.local_addr().unwrap();
        let (certificates, mut challenges) = mpsc::channel(1);
        let probe = connection_probe::test_with_prompts(
            ProbeRequest {
                profile: crate::config::Profile::pve("Lab", config),
                secret: Secret::new(PASSWORD.into()),
                vpn_secret: None,
                sentinel_secret: None,
                ssh: None,
            },
            ProbePrompts {
                host_keys: mpsc::channel(1).0,
                rdp_certificates: mpsc::channel(1).0,
                authentication: None,
                pve_certificates: Some(certificates),
            },
            CancellationToken::new(),
        );
        let operator = async {
            let challenge = challenges
                .recv()
                .await
                .expect("expected a certificate to review");
            assert_eq!(challenge.host, address.ip().to_string());
            assert_eq!(challenge.port, address.port());
            assert_eq!(challenge.previous_fingerprint, None);
            assert_eq!(
                challenge.fingerprint,
                "834f7ab2ffd3db9ba6a7a82b883304eaa240ef4b087a688d1823c0b65a8c3277"
            );
            challenge.reply.send(trust).unwrap();
        };
        let server = async {
            if trust {
                let login = exchange(
                    &listener,
                    &acceptor,
                    TICKET_PATH,
                    "200 OK",
                    &session(TICKET),
                )
                .await;
                assert_eq!(login_form(&login)["password"], PASSWORD);
                let get = exchange(
                    &listener,
                    &acceptor,
                    VERSION,
                    "200 OK",
                    r#"{"version":"9.1"}"#,
                )
                .await;
                verify_read(&get, TICKET);
            } else {
                let (tcp, _) = listener.accept().await.unwrap();
                let mut tls = acceptor.accept(tcp).await.unwrap();
                let mut received = Vec::new();
                match tls.read_to_end(&mut received).await {
                    Ok(_) => {}
                    Err(error) => assert_eq!(error.kind(), std::io::ErrorKind::UnexpectedEof),
                }
                assert!(
                    received.is_empty(),
                    "HTTP data was sent before trust was granted"
                );
            }
        };
        let (result, (), ()) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(probe, operator, server)
        })
        .await
        .unwrap();
        if trust {
            let outcome = result.unwrap();
            assert_eq!(outcome.kind, ProbeKind::PveReady);
            assert_eq!(outcome.server.unwrap().version.as_deref(), Some("9.1"));
        } else {
            assert!(matches!(result, Err(ProbeError::Pve(PveError::Cancelled))));
        }
    }
}
