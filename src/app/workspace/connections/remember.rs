//! Keep a login's opt-in separate from explicit edits to the saved profile.
use super::{Workspace, profile_reference, same_credential_owner};
use gpui::Context;
use rustterm::{
    config::{Connection, CredentialRef, Profile, Secret},
    connection_progress::Step,
};

impl Workspace {
    pub(super) fn remember_after_login(
        &mut self,
        pane: usize,
        profile: Profile,
        secret: Secret,
        cx: &mut Context<Self>,
    ) {
        let Some(attempt) = self
            .panes
            .mounted(pane)
            .and_then(|entry| entry.ui.attempt.as_ref())
        else {
            return;
        };
        let mut progress = attempt.subscribe();
        let id = profile.id;
        let predecessor = self.pending_credential_writes.get(&id).copied();
        // A second submission supersedes an earlier handshake even in another window.
        for entry in self.panes.entries_mut() {
            entry.ui.login_saves.remove(&id);
        }
        let task = cx.spawn(async move |owner, cx| {
            // SSH can authenticate before a later shell or direct-tcpip request fails.
            // Other clients mark ready only after their own handshake succeeds.
            let ssh = matches!(profile.connection, Connection::Ssh(_));
            let accepted = progress
                .wait_for(|path| {
                    if ssh {
                        path.completed.contains(&Step::SshAuthentication)
                    } else {
                        path.ready
                    }
                })
                .await
                .is_ok();
            if !accepted {
                return;
            }
            // Don't write into a snapshot already being replaced by a form or sync.
            let mut secret = Some(secret);
            while let Ok(Some((_observer, resume))) = owner.update(cx, |ws, cx| {
                if ws.modal_saving || ws.git_sync.busy {
                    let (send, receive) = tokio::sync::oneshot::channel();
                    let mut send = Some(send);
                    let observer = cx.observe_self(move |ws, _| {
                        if !ws.modal_saving
                            && !ws.git_sync.busy
                            && let Some(send) = send.take()
                        {
                            let _ = send.send(());
                        }
                    });
                    return Some((observer, receive));
                }
                if ws.login_still_current(pane, &profile, predecessor, cx)
                    && let Some(value) = secret.take()
                {
                    ws.remember_credential(&profile, value, cx);
                }
                None
            }) {
                if resume.await.is_err() {
                    break;
                }
            }
        });
        if let Some(entry) = self.panes.mounted_mut(pane) {
            entry.ui.login_saves.insert(id, task);
        }
    }

    fn login_still_current(
        &self,
        pane: usize,
        profile: &Profile,
        predecessor: Option<CredentialRef>,
        cx: &gpui::App,
    ) -> bool {
        if self.closing || self.primary.state.is_locked() || self.config_writer.failed() {
            return false;
        }
        // Cancelling the desktop handshake leaves its pane mounted. A tunnel
        // that authenticated before a destination failure is still eligible.
        if let Some(crate::app::pane::Pane::Rdp(view)) = self.panes.get(&pane) {
            let desktop = view.read(cx);
            if !desktop.is_running() && !desktop.connection_failed() {
                return false;
            }
        }
        let profiles = &self.config.profiles;
        let Some(current) = profiles.iter().find(|item| item.id == profile.id) else {
            return false;
        };
        let current_ref = profile_reference(current);
        // A prior login's in-flight write may finish during authentication. Explicit
        // replacement or removal by the profile editor always takes precedence.
        (current_ref == profile_reference(profile)
            || (predecessor.is_some() && current_ref == predecessor))
            && same_credential_owner(&current.connection, &profile.connection)
            && self.pane_profiles.route_matches(pane, profiles)
    }
}
