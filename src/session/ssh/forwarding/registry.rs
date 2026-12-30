use super::*;
use crate::config::{SshJumpHost, VpnGateway};
use std::{collections::HashMap, sync::Weak};
use tokio::sync::watch;

/// Workspace ownership keeps forwarding independent of individual terminal tabs.
#[derive(Clone, Default)]
pub struct ForwardRegistry(Arc<Registry>);

#[derive(Default)]
struct Registry {
    entries: Mutex<HashMap<Uuid, Entry>>,
    acquisition: tokio::sync::Mutex<()>,
    stop: CancellationToken,
}
struct Target {
    host: String,
    port: u16,
    username: String,
    jump_hosts: Vec<SshJumpHost>,
    vpn: Option<VpnGateway>,
}

impl Target {
    fn matches(
        &self,
        host: &str,
        port: u16,
        username: &str,
        jumps: &[SshJumpHost],
        vpn: Option<&VpnGateway>,
    ) -> bool {
        self.host == host
            && self.port == port
            && self.username == username
            && self.jump_hosts == jumps
            && VpnGateway::same_route(self.vpn.as_ref(), vpn)
    }
}

struct Entry {
    target: Target,
    controller: ForwardController,
    credentials: Option<watch::Sender<SshOptions>>,
    tabs: Vec<CancellationToken>,
    stop: CancellationToken,
    task: JoinHandle<()>,
}
impl Drop for Entry {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

pub(super) struct Profile {
    registry: Weak<Registry>,
    id: Uuid,
}

impl Profile {
    // Called only while the manager needs no transport. A new tab can attach
    // while we wait, so check and retire under the same lock as acquisition.
    pub(super) async fn retire_when_detached(&self, active: &ForwardController) {
        loop {
            let tab = {
                let Some(registry) = self.registry.upgrade() else {
                    return;
                };
                let mut entries = registry.entries.lock().unwrap_or_else(|e| e.into_inner());
                let Some(entry) = entries.get_mut(&self.id) else {
                    return;
                };
                if !entry.controller.same_instance(active) {
                    return;
                }
                let Some(tab) = entry.tabs.iter().find(|tab| !tab.is_cancelled()) else {
                    // Keep the final settings until the workspace saves them.
                    // Neither the closed controller nor the target owns auth.
                    entry.credentials.take();
                    entry.tabs.clear();
                    return;
                };
                tab.clone()
            };
            tab.cancelled().await;
        }
    }
}

impl ForwardRegistry {
    pub(in crate::session::ssh) async fn acquire(
        &self,
        id: Uuid,
        mut options: SshOptions,
        tab_stop: CancellationToken,
    ) -> ForwardController {
        // Never retain the registry in the actor's options: that would form a
        // cycle and keep listeners alive after their workspace is destroyed.
        options.forwarding_registry = None;
        let _acquisition = self.0.acquisition.lock().await;
        let vpn = options.vpn.as_ref().map(|route| route.gateway());
        let old = {
            let mut entries = self.0.entries.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = entries.get_mut(&id)
                && entry.target.matches(
                    &options.host,
                    options.port,
                    &options.username,
                    &options.jump_hosts,
                    vpn,
                )
                && entry.controller.protection == options.production_protection.into()
            {
                if let Some(credentials) = &entry.credentials
                    && !entry.task.is_finished()
                {
                    entry.tabs.retain(|tab| !tab.is_cancelled());
                    entry.tabs.push(tab_stop);
                    // Replace credentials independently of the bounded rule-edit
                    // queue. Established transports keep running until reconnect.
                    credentials.send_modify(|current| {
                        current.auth = options.auth;
                        current.authentication = options.authentication;
                        current.keepalive_secs = options.keepalive_secs;
                        current.keepalive_max = options.keepalive_max;
                    });
                    return entry.controller.clone();
                }
                // Reopening before the next workspace poll must not undo the
                // last edit, particularly when it stopped a listener.
                let settings = entry.controller.settings();
                options.forwards = settings.rules;
                options.auto_forward = settings.automatic;
            }
            entries.remove(&id)
        };
        if let Some(mut entry) = old {
            entry.stop.cancel();
            if tokio::time::timeout(Duration::from_secs(5), &mut entry.task)
                .await
                .is_err()
            {
                entry.task.abort();
                let _ = (&mut entry.task).await;
            }
        }
        let stop = self.0.stop.child_token();
        let target = Target {
            host: options.host.clone(),
            port: options.port,
            username: options.username.clone(),
            jump_hosts: options.jump_hosts.clone(),
            vpn: vpn.cloned(),
        };
        let profile = Profile {
            registry: Arc::downgrade(&self.0),
            id,
        };
        let mut entries = self.0.entries.lock().unwrap_or_else(|e| e.into_inner());
        let (controller, task, credentials) = managed::start(options, stop.clone(), Some(profile));
        entries.insert(
            id,
            Entry {
                target,
                controller: controller.clone(),
                credentials: Some(credentials),
                tabs: vec![tab_stop],
                stop,
                task,
            },
        );
        controller
    }

    pub fn get(&self, id: Uuid) -> Option<ForwardController> {
        self.0
            .entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&id)
            .filter(|entry| entry.credentials.is_some())
            .map(|e| e.controller.clone())
    }
    pub fn matches_target(&self, id: Uuid, config: &crate::config::SshConfig) -> bool {
        self.0
            .entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&id)
            .is_some_and(|entry| {
                entry.target.matches(
                    &config.host,
                    config.port,
                    &config.username,
                    &config.jump_hosts,
                    config.vpn.as_ref(),
                )
            })
    }
    pub fn connections(&self) -> Vec<(Uuid, ForwardController)> {
        self.0
            .entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|(_, entry)| entry.credentials.is_some())
            .map(|(id, e)| (*id, e.controller.clone()))
            .collect()
    }

    /// Include retired controllers for one last settings sync. Capture the
    /// retirement flag before reading settings to avoid missing a later edit.
    pub fn controllers_for_sync(&self) -> Vec<(Uuid, ForwardController, bool)> {
        self.0
            .entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|(id, e)| (*id, e.controller.clone(), e.credentials.is_none()))
            .collect()
    }

    pub fn forget_retired(&self, id: Uuid, controller: &ForwardController) {
        let mut entries = self.0.entries.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = entries.get(&id)
            && entry.credentials.is_none()
            && entry.controller.same_instance(controller)
        {
            entries.remove(&id);
        }
    }
    pub fn stop_all(&self) {
        self.0.stop.cancel();
        self.0
            .entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }
    pub fn remove(&self, id: Uuid) {
        self.0
            .entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&id);
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::options;
    use super::*;
    use crate::config::{CredentialRef, CstpGateway, Secret, SshConfig};

    #[tokio::test]
    async fn new_tab_replaces_credentials_even_when_rule_edits_fill_the_queue() {
        let registry = ForwardRegistry::default();
        let id = Uuid::new_v4();
        let mut profile = options(22, Vec::new());
        let (old, mut old_prompts) = mpsc::channel(1);
        profile.authentication = Some(old);
        let controller = registry
            .acquire(id, profile, CancellationToken::new())
            .await;
        let settings = controller.settings();
        while controller.configure(settings.clone()).is_ok() {}

        let mut fresh = options(22, Vec::new());
        let (new, new_prompts) = mpsc::channel(1);
        fresh.authentication = Some(new);
        let other = registry.acquire(id, fresh, CancellationToken::new()).await;
        assert!(controller.same_instance(&other));
        assert!(!new_prompts.is_closed(), "discarded the new authentication");
        tokio::time::timeout(Duration::from_secs(1), old_prompts.recv())
            .await
            .expect("still holding the previous authentication");
    }

    #[tokio::test]
    async fn idle_manager_releases_authentication_when_the_last_tab_closes() {
        let registry = ForwardRegistry::default();
        let id = Uuid::new_v4();
        let first = CancellationToken::new();
        let second = CancellationToken::new();
        let mut profile = options(22, Vec::new());
        profile.production_protection = true;
        profile.auto_forward.enabled = true;
        let controller = registry.acquire(id, profile.clone(), first.clone()).await;
        let (authentication, mut prompts) = mpsc::channel(1);
        profile.authentication = Some(authentication);
        let other = registry.acquire(id, profile, second.clone()).await;
        assert!(controller.same_instance(&other));
        second.cancel();
        tokio::task::yield_now().await;
        assert!(!prompts.is_closed());
        assert!(registry.get(id).is_some());

        first.cancel();
        tokio::time::timeout(Duration::from_secs(1), prompts.recv())
            .await
            .expect("idle manager retained authentication after the last tab closed");
        assert!(registry.get(id).is_none());
        assert!(controller.configure(controller.settings()).is_err());
        registry.forget_retired(id, &controller);
        assert!(registry.controllers_for_sync().is_empty());
    }

    #[tokio::test]
    async fn queued_manual_forward_outlives_the_tab_until_it_is_disabled() {
        tokio::time::timeout(Duration::from_secs(3), async {
            let server = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
            let registry = ForwardRegistry::default();
            let id = Uuid::new_v4();
            let tab = CancellationToken::new();
            let mut rules =
                crate::config::ssh::parse_forwards("L 127.0.0.1:8080 target:80").unwrap();
            rules[0].enabled = false;
            let mut profile = options(server.local_addr().unwrap().port(), rules);
            profile.production_protection = true;
            let mut saved = profile.clone();
            saved.forwards[0].enabled = true;
            let (authentication, mut prompts) = mpsc::channel(1);
            profile.authentication = Some(authentication);
            let controller = registry.acquire(id, profile, tab.clone()).await;
            controller.set_enabled(0, true).unwrap();
            tab.cancel();
            let _pending = server.accept().await.unwrap();
            assert!(registry.get(id).unwrap().same_instance(&controller));
            assert!(!prompts.is_closed());

            controller.set_enabled(0, false).unwrap();
            assert!(prompts.recv().await.is_none());
            assert!(registry.get(id).is_none());
            assert!(registry.connections().is_empty());
            let snapshots = registry.controllers_for_sync();
            assert_eq!(snapshots.len(), 1, "lost the final edit before config sync");
            assert_eq!(snapshots[0].0, id);
            assert!(!snapshots[0].1.settings().rules[0].enabled);
            assert!(snapshots[0].2);

            let reopened = registry.acquire(id, saved, CancellationToken::new()).await;
            assert!(!controller.same_instance(&reopened));
            assert!(!reopened.settings().rules[0].enabled);
            registry.forget_retired(id, &controller);
            assert!(registry.get(id).unwrap().same_instance(&reopened));
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn forwarded_ports_follow_the_profile_when_its_vpn_route_changes() {
        let registry = ForwardRegistry::default();
        let id = Uuid::new_v4();
        let secret = Secret::new(String::new());
        let mut profile = SshConfig {
            host: "build.example.test".into(),
            username: "operator".into(),
            ..Default::default()
        };
        let options =
            |config: &SshConfig| SshOptions::from_config(config, &secret, Default::default());
        let tab = CancellationToken::new();
        let direct = registry.acquire(id, options(&profile), tab.clone()).await;
        assert!(registry.matches_target(id, &profile));
        profile.vpn = Some(VpnGateway::AnyConnect(CstpGateway {
            url: "https://vpn.example.test/staff".into(),
            username: "vpn-user".into(),
            credential: None,
        }));
        assert!(!registry.matches_target(id, &profile));
        let vpn = registry.acquire(id, options(&profile), tab.clone()).await;
        assert!(!vpn.same_instance(&direct));
        assert!(registry.matches_target(id, &profile));

        profile
            .vpn
            .as_mut()
            .unwrap()
            .set_credential(Some(CredentialRef::new()));
        assert!(
            registry
                .acquire(id, options(&profile), tab.clone())
                .await
                .same_instance(&vpn)
        );
        let Some(VpnGateway::AnyConnect(gateway)) = &mut profile.vpn else {
            panic!()
        };
        gateway.username = "another-user".into();
        assert!(!registry.matches_target(id, &profile));
        assert!(
            !registry
                .acquire(id, options(&profile), tab)
                .await
                .same_instance(&vpn)
        );
        registry.stop_all();
    }
}
