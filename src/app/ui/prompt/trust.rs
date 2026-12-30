//! Server identity checks shared by profile tests and live RDP connections.
use super::{CertificateService, CertificateUse, SshHostContext, confirm_ssh_host};
use crate::app::interaction::WindowState;
use futures_util::future::Either;
use gpui::{App, AsyncApp, PromptResponse, WeakEntity, Window};
use rustterm::{rdp::CertificateDecision, session::HostKeyChallenge};
use std::time::Duration;
use tokio::sync::oneshot;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum TrustChoice {
    Reject,
    Once,
    Save,
}

pub(crate) enum TrustOrigin<'a> {
    ProfileTest,
    Rdp(&'a str, u16),
}

pub(crate) enum ServerTrust {
    Ssh(HostKeyChallenge),
    Rdp {
        endpoint: String,
        previous_fingerprint: Option<String>,
        fingerprint: String,
        reply: oneshot::Sender<CertificateDecision>,
    },
}

impl ServerTrust {
    fn is_closed(&self) -> bool {
        match self {
            Self::Ssh(challenge) => challenge.reply.is_closed(),
            Self::Rdp { reply, .. } => reply.is_closed(),
        }
    }

    async fn closed(&mut self) {
        match self {
            Self::Ssh(challenge) => challenge.reply.closed().await,
            Self::Rdp { reply, .. } => reply.closed().await,
        }
    }

    pub(crate) async fn review<V: 'static>(
        &mut self,
        origin: TrustOrigin<'_>,
        view: &WeakEntity<V>,
        cx: &mut AsyncApp,
        owner: impl Fn(&V, &App) -> Option<(WindowState, bool)>,
    ) -> Option<TrustChoice> {
        // A tab can move while waiting. The permit belongs to the window that opens the prompt.
        let (window, permit) = loop {
            if self.is_closed() {
                return None;
            }
            let (state, visible) = view.read_with(cx, &owner).ok()??;
            if visible
                && state.content_visible()
                && let Some(permit) = state.prompts.acquire()
            {
                break (state.handle, permit);
            }
            cx.background_executor()
                .timer(Duration::from_millis(100))
                .await;
        };
        let (answer, dialog) = window
            .update(cx, |_, window, cx| {
                let answer = self.prompt(origin, window, cx);
                let dialog = super::current_dialog(window, cx).map(|dialog| dialog.downgrade());
                (answer, dialog)
            })
            .ok()?;
        let choice = tokio::select! {
            biased;
            _ = self.closed() => {
                // Only close this challenge, even if the window already has another prompt.
                if let Some(dialog) = dialog {
                    let _ = dialog.update(cx, |dialog, cx| {
                        if let Some(cancel) = dialog.cancel {
                            cx.emit(PromptResponse(cancel));
                        }
                    });
                }
                return None;
            }
            choice = answer => choice,
        };
        let (state, _) = view.read_with(cx, owner).ok()??;
        (permit.is_valid() && state.handle == window && !state.is_locked()).then_some(choice)
    }

    fn prompt(
        &self,
        origin: TrustOrigin<'_>,
        window: &mut Window,
        cx: &mut App,
    ) -> impl Future<Output = TrustChoice> + use<> {
        match self {
            Self::Ssh(challenge) => {
                let context = match origin {
                    TrustOrigin::ProfileTest => SshHostContext::Probe,
                    TrustOrigin::Rdp(host, port) => SshHostContext::Rdp(host, port),
                };
                let accepted = confirm_ssh_host(challenge, context, window, cx);
                Either::Left(async move {
                    if accepted.await {
                        TrustChoice::Save
                    } else {
                        TrustChoice::Reject
                    }
                })
            }
            Self::Rdp {
                endpoint,
                previous_fingerprint,
                fingerprint,
                ..
            } => {
                let usage = match origin {
                    TrustOrigin::ProfileTest => CertificateUse::ProfileTest,
                    TrustOrigin::Rdp(..) => CertificateUse::Connection,
                };
                Either::Right(CertificateService::Rdp.confirm(
                    endpoint,
                    previous_fingerprint.as_deref(),
                    fingerprint,
                    usage,
                    window,
                    cx,
                ))
            }
        }
    }

    pub(crate) fn respond(self, choice: TrustChoice) {
        match self {
            Self::Ssh(challenge) => {
                let _ = challenge.reply.send(choice == TrustChoice::Save);
            }
            Self::Rdp { reply, .. } => {
                let _ = reply.send(match choice {
                    TrustChoice::Once => CertificateDecision::Once,
                    TrustChoice::Save => CertificateDecision::Save,
                    TrustChoice::Reject => CertificateDecision::Reject,
                });
            }
        }
    }
}
