use super::{CertificateService, CertificateUse, TrustChoice};
use crate::app::interaction::WindowState;
use gpui::{App, Context};
use rustterm::pve::CertificateChallenge;
use std::time::Duration;
use tokio::sync::mpsc;

/// Only the initiating pane or profile test can authorize this handshake.
pub(crate) fn pve_certificate_prompt<V: 'static>(
    usage: CertificateUse,
    host: impl Fn(&V, &App) -> Option<(WindowState, bool)> + 'static,
    remember: impl FnOnce(&mut V, &CertificateChallenge, &mut Context<V>) -> bool + 'static,
    cx: &mut Context<V>,
) -> mpsc::Sender<CertificateChallenge> {
    let (sender, mut receiver) = mpsc::channel::<CertificateChallenge>(1);
    cx.spawn(async move |view, cx| {
        let Some(challenge) = receiver.recv().await else {
            return;
        };
        let (window, permit) = loop {
            if challenge.reply.is_closed() || challenge.cancelled.is_cancelled() {
                return;
            }
            let current = view.update(cx, |view, cx| host(view, cx)).ok().flatten();
            match current {
                None => return,
                Some((state, true)) if state.content_visible() => {
                    if let Some(permit) = state.prompts.acquire() {
                        break (state.handle, permit);
                    }
                }
                _ => {}
            }
            tokio::select! {
                _ = challenge.cancelled.cancelled() => return,
                _ = cx.background_executor().timer(Duration::from_millis(100)) => {}
            }
        };
        let endpoint = rustterm::config::ssh::endpoint(&challenge.host, challenge.port);
        let Ok(answer) = window.update(cx, |_, window, cx| {
            CertificateService::Pve.confirm(
                &endpoint,
                challenge.previous_fingerprint.as_deref(),
                &challenge.fingerprint,
                usage,
                window,
                cx,
            )
        }) else {
            return;
        };
        let decision = tokio::select! {
            biased;
            _ = challenge.cancelled.cancelled() => {
                let _ = window.update(cx, |_, window, cx| super::dismiss(window, cx));
                return;
            },
            decision = answer => decision,
        };
        let accepted = view
            .update(cx, |view, cx| {
                if !permit.is_valid()
                    || !host(view, cx).is_some_and(|(state, visible)| {
                        visible && state.content_visible() && state.handle == window
                    })
                    || challenge.reply.is_closed()
                    || challenge.cancelled.is_cancelled()
                {
                    return false;
                }
                match decision {
                    TrustChoice::Once => true,
                    TrustChoice::Save => remember(view, &challenge, cx),
                    TrustChoice::Reject => false,
                }
            })
            .unwrap_or(false);
        let _ = challenge.reply.send(accepted);
    })
    .detach();
    sender
}

#[cfg(test)]
mod tests {
    use super::*;
    #[gpui::test]
    fn checking_a_pve_certificate_starts_on_cancel_and_can_copy_both_fingerprints(
        app: &mut gpui::TestAppContext,
    ) {
        use futures_util::FutureExt;
        let cx = app.add_empty_window();
        let ask = |window: &mut gpui::Window, cx: &mut App| {
            CertificateService::Pve.confirm(
                "node:8006",
                Some("aa12"),
                "bb34",
                CertificateUse::Connection,
                window,
                cx,
            )
        };
        let cancelled = cx.update(ask);
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        assert_eq!(cancelled.now_or_never(), Some(TrustChoice::Reject));
        let answer = cx.update(ask);
        cx.run_until_parked();
        cx.simulate_keystrokes("home enter");
        cx.update(|_, cx| {
            assert_eq!(
                cx.read_from_clipboard().and_then(|item| item.text()),
                Some("AA:12".into())
            )
        });
        cx.simulate_keystrokes("right enter");
        cx.update(|_, cx| {
            assert_eq!(
                cx.read_from_clipboard().and_then(|item| item.text()),
                Some("BB:34".into())
            )
        });
        cx.simulate_keystrokes("end enter");
        assert_eq!(answer.now_or_never(), Some(TrustChoice::Save));
    }

    #[gpui::test]
    fn certificate_decisions_belong_to_the_live_unlocked_test(app: &mut gpui::TestAppContext) {
        use gpui::AppContext;
        use tokio::sync::oneshot;
        use tokio_util::sync::CancellationToken;
        let cx = app.add_empty_window();
        let dir = tempfile::tempdir().unwrap();
        let paths = rustterm::config::AppPaths::discover(Some(dir.path().join("config"))).unwrap();
        let state = cx.update(|window, _| WindowState::new(window, &paths));
        for (keys, interrupted, accepted, saved) in [
            ("right enter", false, true, false),
            ("end enter", false, true, true),
            ("end enter", true, false, false),
        ] {
            let (owner, sender) = cx.update(|_, cx| {
                let prompt_state = state.clone();
                let owner = cx.new(|_| false);
                let sender = owner.update(cx, |_, cx| {
                    pve_certificate_prompt(
                        CertificateUse::ProfileTest,
                        move |_, _| Some((prompt_state.clone(), true)),
                        |saved, _, _| {
                            *saved = true;
                            true
                        },
                        cx,
                    )
                });
                (owner, sender)
            });
            let (reply, mut answer) = oneshot::channel();
            sender
                .try_send(CertificateChallenge {
                    host: "node.example".into(),
                    port: 8006,
                    previous_fingerprint: None,
                    fingerprint: "AA:34".into(),
                    reply,
                    cancelled: CancellationToken::new(),
                })
                .ok()
                .unwrap();
            cx.run_until_parked();
            assert!(state.prompts.is_busy());
            if interrupted {
                state.set_locked(true);
                state.set_locked(false);
            }
            cx.simulate_keystrokes(keys);
            cx.run_until_parked();
            assert_eq!(answer.try_recv().unwrap(), accepted);
            cx.update(|_, cx| assert_eq!(*owner.read(cx), saved));
            assert!(!state.prompts.is_busy());
        }
    }
}
