use super::Workspace;
use crate::app::workspace::NoticeSource;
use gpui::Context;
use rustterm::config::{AppConfig, CredentialStore, sync::rebase_local_edits};
use rustterm::config::{CredentialRef, ProcessCredentialStore, Profile};
use rustterm::i18n::Message;
use rustterm::i18n::messages as i18n_key;
use std::collections::HashSet;

/// Exactly one configuration snapshot can be in flight. A live session may
/// request a follow-up save while an editor or Git writes a different candidate.
#[derive(Default)]
pub(super) struct ConfigWriter {
    state: WriteState,
    error: Option<Message>,
}

#[derive(Default)]
enum WriteState {
    #[default]
    Idle,
    Writing,
    Queued,
}

impl ConfigWriter {
    pub(super) fn saving(&self) -> bool {
        !matches!(self.state, WriteState::Idle)
    }

    pub(super) fn failed(&self) -> bool {
        self.error.is_some()
    }

    pub(super) fn error(&self) -> Option<&Message> {
        self.error.as_ref()
    }

    pub(super) fn begin(&mut self, config: &AppConfig) -> Option<AppConfig> {
        if self.saving() {
            self.state = WriteState::Queued;
            return None;
        }
        self.state = WriteState::Writing;
        Some(config.clone())
    }

    /// Release the writer and report whether another edit arrived.
    pub(super) fn finish(&mut self) -> bool {
        matches!(std::mem::take(&mut self.state), WriteState::Queued)
    }
}

impl Workspace {
    pub(super) fn clear_save_failure(&mut self) {
        self.notices.resolve(NoticeSource::Save);
        if let Some(previous) = self.config_writer.error.take()
            && self.primary.ui.dialog.error.as_ref() == Some(&previous)
        {
            self.primary.ui.dialog.error = None;
        }
    }

    pub(super) fn record_save_failure(&mut self, error: Message) -> Message {
        let message = rustterm::msg!(
            i18n_key::WORKSPACE_CONFIGURATION_NEEDS_ATTENTION_ERROR,
            error = error
        );
        self.config_writer.error = Some(message.clone());
        self.notices.report(NoticeSource::Save, message.clone());
        message
    }

    pub(super) fn adopt_config_write(
        &mut self,
        rebase_from: Option<&AppConfig>,
        applied: AppConfig,
        durable: bool,
        cx: &mut Context<Self>,
    ) -> anyhow::Result<()> {
        let config = if let Some(original) = rebase_from {
            // Keep the disk snapshot's credentials until its replacement is durable.
            self.persisted_credentials
                .extend(applied.credential_references());
            rebase_local_edits(original, &self.config, applied)?
        } else {
            applied
        };
        self.adopt_committed_config(config, durable && rebase_from.is_none(), cx);
        // An uncertain commit must remain visible until the user retries.
        if durable && rebase_from.is_some() {
            self.save(cx);
        }
        Ok(())
    }

    pub(super) fn save(&mut self, cx: &mut Context<Self>) {
        self.invalidate_connection_results();
        let Some(config) = self.config_writer.begin(&self.config) else {
            return;
        };
        let paths = self.paths.clone();
        let task = cx.background_executor().spawn(async move {
            let result = paths.save_config(&config);
            (config, result)
        });
        cx.spawn(async move |this, cx| {
            let (saved, result) = task.await;
            let _ = this.update(cx, |this, cx| {
                let queued = this.config_writer.finish();
                match result {
                    Ok(()) => {
                        this.clear_save_failure();
                        this.persisted_credentials = saved.credential_references().collect();
                        this.cleanup_credentials(cx);
                        this.note_git_config_saved();
                    }
                    Err(error) => {
                        if error.was_committed() {
                            this.persisted_credentials
                                .extend(saved.credential_references());
                        }
                        this.record_save_failure(Message::from_error(error));
                    }
                }
                if queued {
                    this.save(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }
    pub(super) fn cleanup_credentials(&mut self, cx: &mut Context<Self>) {
        let removable: Vec<_> = self
            .credential_cleanup
            .iter()
            .copied()
            .filter(|reference| {
                cleanup_allowed(*reference, &self.persisted_credentials, &self.config)
            })
            .take(4usize.saturating_sub(self.pending_credentials))
            .collect();
        for reference in removable {
            self.credential_cleanup.remove(&reference);
            self.pending_credentials += 1;
            let task = cx
                .background_executor()
                .spawn(async move { ProcessCredentialStore::new().delete(reference) });
            cx.spawn(async move |this, cx| {
                let result = task.await;
                let _ = this.update(cx, |this, cx| {
                    this.pending_credentials = this.pending_credentials.saturating_sub(1);
                    if let Err(error) = result {
                        let message = rustterm::msg!(
                            i18n_key::CONNECTIONS_CREDENTIAL_CLEANUP_COULD_NOT_BE_CONFIRMED_ERROR,
                            error = Message::from_error(error)
                        );
                        this.notices.report(NoticeSource::Workspace, message);
                    }
                    this.cleanup_credentials(cx);
                    cx.notify();
                });
            })
            .detach();
        }
    }
}
fn cleanup_allowed(
    reference: CredentialRef,
    committed: &HashSet<CredentialRef>,
    current: &rustterm::config::AppConfig,
) -> bool {
    !committed.contains(&reference) && !current.uses_credential(reference)
}
pub(super) fn profile_reference(profile: &Profile) -> Option<CredentialRef> {
    profile.connection.credential_ref()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustterm::config::AuthMethod;
    #[test]
    fn credentials_survive_unsaved_removal_and_shared_references() {
        let reference = CredentialRef::new();
        let committed = HashSet::from([reference]);
        let mut config = rustterm::config::AppConfig::default();
        // In-memory deletion is insufficient: the on-disk config can still need this secret.
        assert!(!cleanup_allowed(reference, &committed, &config));
        let shared = Profile::ssh(
            "other profile",
            rustterm::config::SshConfig {
                host: "example.invalid".into(),
                username: "fixture".into(),
                auth: AuthMethod::Password {
                    credential: Some(reference),
                },
                ..Default::default()
            },
        );
        config.profiles.push(shared);
        assert!(!cleanup_allowed(reference, &HashSet::new(), &config));
        config.profiles.clear();
        assert!(cleanup_allowed(reference, &HashSet::new(), &config));
    }
}
