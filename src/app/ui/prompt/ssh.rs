use futures_util::future::Either;
use gpui::{App, PromptButton, PromptLevel, Window};
use rustterm::{
    i18n::{self, messages as key, tr},
    session::{HostKeyChallenge, HostKeyFingerprint},
};

#[derive(Clone, Copy)]
pub enum SshHostContext<'a> {
    Terminal,
    Probe,
    Rdp(&'a str, u16),
    Database(&'a str, u16),
    Redis(&'a str, u16),
    Elasticsearch,
    Pve,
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

    Either::Right(first_ssh_host_key(
        (&challenge.host, challenge.port),
        &challenge.algorithm,
        &challenge.fingerprint,
        context,
        window,
        cx,
    ))
}

pub fn first_ssh_host_key(
    (host, port): (&str, u16),
    algorithm: &str,
    fingerprint: &str,
    context: SshHostContext<'_>,
    window: &mut Window,
    cx: &mut App,
) -> impl Future<Output = bool> + use<> {
    let title = match context {
        SshHostContext::Terminal => key::TERMINAL_FIRST_CONNECTION_VERIFY_THE_HOST_KEY,
        SshHostContext::Probe => key::CONNECTIONS_VERIFY_SSH_HOST_KEY,
        _ => key::REDIS_VERIFY_THE_SSH_TUNNEL_HOST_KEY,
    };
    let (detail, target) = match context {
        SshHostContext::Terminal | SshHostContext::Probe => {
            (key::CONNECTIONS_SSH_FINGERPRINT_CONFIRMATION, None)
        }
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
        SshHostContext::Pve => (key::PVE_TUNNEL_FINGERPRINT, None),
        SshHostContext::Elasticsearch => (key::ES_TUNNEL_FINGERPRINT, None),
    };
    let mut arguments = vec![("host", host.into()), ("port", port.into())];
    if let Some((host, port)) = target {
        arguments.extend([("target", host.into()), ("target_port", port.into())]);
    }
    let response = super::prompt_with_fields(
        PromptLevel::Warning,
        tr(title),
        &i18n::format(detail, &arguments),
        vec![super::CopyField {
            label: rustterm::trf!(
                key::CONNECTIONS_SSH_FINGERPRINT_SHA256,
                algorithm = algorithm
            ),
            value: fingerprint.into(),
        }],
        &[
            PromptButton::cancel(tr(key::COMMON_CANCEL)),
            PromptButton::new(tr(key::TERMINAL_TRUST_AND_SAVE)),
        ],
        window,
        cx,
    );
    async move { response.await == Some(1) }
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

/// Serialize trust prompts with the window's other prompts and reject stale answers.
pub fn tunnel_trust<V: 'static>(
    context: SshHostContext<'static>,
    cx: &mut gpui::Context<V>,
    state: impl for<'a> Fn(
        &'a mut V,
        bool,
        &mut gpui::Context<V>,
    ) -> Option<(&'a crate::app::interaction::WindowState, bool)>
    + Copy
    + 'static,
) -> (tokio::sync::mpsc::Sender<HostKeyChallenge>, gpui::Task<()>) {
    let (sender, mut receiver) = tokio::sync::mpsc::channel::<HostKeyChallenge>(1);
    let task = cx.spawn(async move |view, cx| {
        while let Some(challenge) = receiver.recv().await {
            let (host, permit) = loop {
                if challenge.reply.is_closed() {
                    return;
                }
                let result = view
                    .update(cx, |view, cx| {
                        state(view, true, cx).map(|(state, visible)| {
                            if visible && state.content_visible() {
                                state.prompts.acquire().map(|permit| (state.handle, permit))
                            } else {
                                None
                            }
                        })
                    })
                    .ok()
                    .flatten();
                match result {
                    Some(Some(permit)) => break permit,
                    Some(None) => {
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(100))
                            .await;
                    }
                    None => return,
                }
            };
            let Ok(answer) = host.update(cx, |_, window, cx| {
                confirm_ssh_host(&challenge, context, window, cx)
            }) else {
                return;
            };
            let view = view.clone();
            cx.spawn(async move |cx| {
                let trusted = answer.await;
                let current = view
                    .update(cx, |view, cx| state(view, false, cx).is_some())
                    .unwrap_or(false);
                let _ = challenge
                    .reply
                    .send(trusted && current && permit.is_valid());
            })
            .detach();
        }
    });
    (sender, task)
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::FutureExt;

    #[gpui::test]
    fn first_ssh_host_copy_keeps_probe_and_tunnel_approval_pending(app: &mut gpui::TestAppContext) {
        let cx = app.add_empty_window();
        cx.update(|window, cx| {
            window.activate_window();
            super::super::install(cx);
        });
        let cases = [
            (SshHostContext::Probe, None),
            (
                SshHostContext::Rdp("rdp.example", 3389),
                Some("rdp.example"),
            ),
            (
                SshHostContext::Database("db.example", 5432),
                Some("db.example"),
            ),
            (
                SshHostContext::Redis("redis.example", 6379),
                Some("redis.example"),
            ),
            (SshHostContext::Elasticsearch, Some("Elasticsearch")),
            (SshHostContext::Pve, None),
        ];
        for (index, (context, target)) in cases.into_iter().enumerate() {
            let challenge = HostKeyChallenge {
                previous: vec![],
                is_jump: false,
                host: "gateway.example".into(),
                port: 2222,
                algorithm: "ssh-ed25519".into(),
                fingerprint: format!("SHA256:abc+def/{index}"),
                reply: tokio::sync::oneshot::channel().0,
            };
            let mut answer = std::pin::pin!(
                cx.update(|window, cx| { confirm_ssh_host(&challenge, context, window, cx) })
            );
            cx.run_until_parked();
            let copy = cx
                .debug_bounds("prompt-copy-0")
                .expect("copy the SSH fingerprint");
            let detail = cx.update(|window, cx| super::super::open_detail(window, cx).unwrap());
            assert!(detail.contains(&challenge.host));
            assert!(!detail.contains(&challenge.fingerprint));
            if let Some(target) = target {
                assert!(detail.contains(target), "{detail}");
            }
            if matches!(context, SshHostContext::Probe) {
                cx.simulate_keystrokes("ctrl-insert");
            } else {
                cx.simulate_click(copy.center(), Default::default());
            }
            assert_eq!(
                cx.read_from_clipboard().and_then(|item| item.text()),
                Some(challenge.fingerprint)
            );
            assert!(answer.as_mut().now_or_never().is_none());
            let (keys, accepted) = match context {
                SshHostContext::Probe => ("enter", false),
                SshHostContext::Pve => ("end enter", true),
                _ => ("tab enter", false),
            };
            cx.simulate_keystrokes(keys);
            assert_eq!(answer.now_or_never(), Some(accepted));
        }
    }

    fn review(host: &str, cx: &mut gpui::VisualTestContext) -> impl Future<Output = bool> + use<> {
        let answer = cx.update(|window, cx| {
            window.activate_window();
            review_ssh_host_key(
                (host, 22),
                false,
                &[HostKeyFingerprint {
                    algorithm: "ssh-ed25519".into(),
                    fingerprint: "SHA256:saved".into(),
                }],
                "ssh-ed25519",
                &format!("SHA256:{host}"),
                window,
                cx,
            )
        });
        cx.run_until_parked();
        answer
    }

    #[gpui::test]
    fn double_click_approves_only_the_host_under_review(app: &mut gpui::TestAppContext) {
        let cx = app.add_empty_window();
        let first = review("old.example", cx);
        let point = cx.debug_bounds("prompt-answer-1").unwrap().center();
        cx.simulate_click(point, Default::default());
        assert_eq!(first.now_or_never(), Some(true));
        let mut second = std::pin::pin!(review("new.example", cx));
        assert!(cx.debug_bounds("prompt-answer-1").unwrap().contains(&point));
        crate::app::second_click(cx, point);
        assert!(second.as_mut().now_or_never().is_none());
        cx.simulate_click(point, Default::default());
        assert_eq!(second.now_or_never(), Some(true));
    }

    #[gpui::test]
    fn leaving_a_pressed_trust_button_requires_a_fresh_click(app: &mut gpui::TestAppContext) {
        let cx = app.add_empty_window();
        let mut answer = std::pin::pin!(review("dev.example", cx));
        let point = cx.debug_bounds("prompt-answer-1").unwrap().center();
        cx.simulate_mouse_down(point, gpui::MouseButton::Left, Default::default());
        crate::app::switch_windows(cx);
        cx.simulate_mouse_up(point, gpui::MouseButton::Left, Default::default());
        assert!(answer.as_mut().now_or_never().is_none());
        cx.simulate_keystrokes("escape");
        assert_eq!(answer.now_or_never(), Some(false));
    }

    #[gpui::test]
    fn clicking_copy_moves_keyboard_selection_off_the_trust_action(app: &mut gpui::TestAppContext) {
        let cx = app.add_empty_window();
        let mut answer = std::pin::pin!(review("dev.example", cx));
        cx.simulate_keystrokes("end");
        let point = cx.debug_bounds("prompt-copy-1").unwrap().center();
        cx.simulate_click(point, Default::default());
        cx.update(|_, cx| {
            assert_eq!(
                cx.read_from_clipboard()
                    .and_then(|item| item.text())
                    .as_deref(),
                Some("SHA256:dev.example")
            );
        });
        cx.simulate_keystrokes("enter");
        assert!(answer.as_mut().now_or_never().is_none());
        cx.simulate_keystrokes("tab enter");
        assert_eq!(answer.now_or_never(), Some(false));
    }

    #[gpui::test]
    fn keyboard_review_reveals_the_selected_fingerprint(app: &mut gpui::TestAppContext) {
        let cx = app.add_empty_window();
        cx.simulate_resize(gpui::size(gpui::px(360.), gpui::px(270.)));
        let answer = review("dev.example", cx);
        let scroll = cx.update(|window, cx| {
            super::super::current_dialog(window, cx)
                .unwrap()
                .read(cx)
                .scroll
                .clone()
        });
        let visible = |cx: &mut gpui::VisualTestContext, selector| {
            let button = cx.debug_bounds(selector).unwrap();
            crate::app::ui::fully_visible(button, scroll.bounds())
        };
        assert!(!visible(cx, "prompt-copy-1"));
        cx.simulate_keystrokes("shift-tab");
        cx.run_until_parked();
        assert!(visible(cx, "prompt-copy-1"));
        cx.simulate_keystrokes("home");
        cx.run_until_parked();
        assert!(visible(cx, "prompt-copy-0"));
        cx.simulate_keystrokes("escape");
        assert_eq!(answer.now_or_never(), Some(false));
    }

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
