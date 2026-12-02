use futures_util::future::Either;
use gpui::{App, PromptLevel, Window};
use rustterm::{
    i18n::{self, messages as key, tr},
    session::{HostKeyChallenge, HostKeyFingerprint},
};

pub enum SshHostContext<'a> {
    Probe,
    Rdp(&'a str, u16),
    Database(&'a str, u16),
    Redis(&'a str, u16),
    Elasticsearch,
}

pub fn confirm_ssh_host(
    challenge: &HostKeyChallenge,
    context: SshHostContext<'_>,
    window: &mut Window,
    cx: &mut App,
) -> impl Future<Output = bool> + use<> {
    if !challenge.previous.is_empty() {
        return Either::Left(review_ssh_host_key(
            (&challenge.host, challenge.port),
            challenge.is_jump,
            &challenge.previous,
            &challenge.algorithm,
            &challenge.fingerprint,
            window,
            cx,
        ));
    }

    let title = if matches!(context, SshHostContext::Probe) {
        key::CONNECTIONS_VERIFY_SSH_HOST_KEY
    } else {
        key::REDIS_VERIFY_THE_SSH_TUNNEL_HOST_KEY
    };
    let (detail, target) = match context {
        SshHostContext::Probe => (key::CONNECTIONS_SSH_FINGERPRINT_CONFIRMATION, None),
        SshHostContext::Rdp(host, port) => {
            (key::CONNECTIONS_SSH_FINGERPRINT_TUNNEL, Some((host, port)))
        }
        SshHostContext::Database(host, port) => (
            key::CONNECTIONS_SSH_FINGERPRINT_DATABASE_TUNNEL,
            Some((host, port)),
        ),
        SshHostContext::Redis(host, port) => (
            key::CONNECTIONS_SSH_FINGERPRINT_REDIS_TUNNEL,
            Some((host, port)),
        ),
        SshHostContext::Elasticsearch => (key::ES_TUNNEL_FINGERPRINT, None),
    };
    let mut arguments = vec![
        ("host", (&challenge.host).into()),
        ("port", challenge.port.into()),
        ("algorithm", (&challenge.algorithm).into()),
        ("fingerprint", (&challenge.fingerprint).into()),
    ];
    if let Some((host, port)) = target {
        arguments.extend([("target", host.into()), ("target_port", port.into())]);
    }
    let response = window.prompt(
        PromptLevel::Warning,
        tr(title),
        Some(&i18n::format(detail, &arguments)),
        &[tr(key::COMMON_CANCEL), tr(key::TERMINAL_TRUST_AND_SAVE)],
        cx,
    );
    Either::Right(async move { response.await == Ok(1) })
}

pub fn changed_ssh_host_title(host: &str, port: u16, is_jump: bool) -> String {
    let key = if is_jump {
        key::TERMINAL_SSH_JUMP_HOST_IDENTITY_CHANGED
    } else {
        key::TERMINAL_SSH_HOST_IDENTITY_CHANGED
    };
    rustterm::trf!(key, endpoint = rustterm::config::ssh::endpoint(host, port))
}

pub fn review_ssh_host_key(
    (host, port): (&str, u16),
    is_jump: bool,
    previous: &[HostKeyFingerprint],
    algorithm: &str,
    fingerprint: &str,
    window: &mut Window,
    cx: &mut App,
) -> impl Future<Output = bool> + use<> {
    let (fields, confirm) = review_fields(previous, algorithm, fingerprint);
    super::confirm_with_fields(
        &changed_ssh_host_title(host, port, is_jump),
        tr(key::TERMINAL_SSH_VERIFY_CHANGED_HOST_KEY),
        fields,
        confirm,
        window,
        cx,
    )
}

fn review_fields(
    previous: &[HostKeyFingerprint],
    algorithm: &str,
    fingerprint: &str,
) -> (Vec<super::CopyField>, &'static str) {
    let fields = previous
        .iter()
        .map(|saved| super::CopyField {
            label: format!(
                "{} · {}",
                tr(key::TERMINAL_SSH_PREVIOUS_HOST_KEY),
                saved.algorithm
            ),
            value: saved.fingerprint.clone(),
        })
        .chain(std::iter::once(super::CopyField {
            label: format!("{} · {algorithm}", tr(key::TERMINAL_SSH_PRESENTED_HOST_KEY)),
            value: fingerprint.to_owned(),
        }))
        .collect();
    let confirm = if previous.iter().any(|saved| saved.algorithm == algorithm) {
        key::TERMINAL_SSH_REPLACE_AND_CONTINUE
    } else {
        key::TERMINAL_SSH_TRUST_AND_CONNECT
    };
    (fields, confirm)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_key_review_shows_algorithms_and_copies_each_complete_fingerprint() {
        let previous = [HostKeyFingerprint {
            algorithm: "ssh-rsa".into(),
            fingerprint: "SHA256:saved".into(),
        }];
        for (algorithm, action) in [
            ("ssh-rsa", key::TERMINAL_SSH_REPLACE_AND_CONTINUE),
            ("ssh-ed25519", key::TERMINAL_SSH_TRUST_AND_CONNECT),
        ] {
            let (fields, confirm) = review_fields(&previous, algorithm, "SHA256:presented");
            assert_eq!(confirm, action);
            assert_eq!(fields.len(), 2);
            assert!(fields[0].label.contains("ssh-rsa"));
            assert!(fields[1].label.contains(algorithm));
            assert_eq!(fields[0].value, "SHA256:saved");
            assert_eq!(fields[1].value, "SHA256:presented");
        }
    }
}
