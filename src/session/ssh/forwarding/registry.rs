use super::*;
use crate::config::{SshJumpHost, VpnGateway};
use std::collections::HashMap;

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
    stop: CancellationToken,
    task: JoinHandle<()>,
}
impl Drop for Entry {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

impl ForwardRegistry {
    pub(in crate::session::ssh) async fn acquire(
        &self,
        id: Uuid,
        mut options: SshOptions,
    ) -> ForwardController {
        // Never retain the registry in the actor's options: that would form a
        // cycle and keep listeners alive after their workspace is destroyed.
        options.forwarding_registry = None;
        let _acquisition = self.0.acquisition.lock().await;
        let vpn = options.vpn.as_ref().map(|route| route.gateway());
        let old = {
            let mut entries = self.0.entries.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = entries.get(&id)
                && entry.target.matches(
                    &options.host,
                    options.port,
                    &options.username,
                    &options.jump_hosts,
                    vpn,
                )
                && entry.controller.protection == options.production_protection.into()
                && !entry.task.is_finished()
            {
                // New terminal authentication can refresh credentials without
                // interrupting established forwarded connections.
                let _ = entry
                    .controller
                    .control
                    .try_send(Control::Credentials(Box::new(options)));
                return entry.controller.clone();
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
        let (controller, task) = start(options, stop.clone());
        self.0
            .entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                id,
                Entry {
                    target,
                    controller: controller.clone(),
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
            .map(|(id, e)| (*id, e.controller.clone()))
            .collect()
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
    use super::*;
    use crate::config::{CredentialRef, CstpGateway, Secret, SshConfig};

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
        let direct = registry.acquire(id, options(&profile)).await;
        assert!(registry.matches_target(id, &profile));
        profile.vpn = Some(VpnGateway::AnyConnect(CstpGateway {
            url: "https://vpn.example.test/staff".into(),
            username: "vpn-user".into(),
            credential: None,
        }));
        assert!(!registry.matches_target(id, &profile));
        let vpn = registry.acquire(id, options(&profile)).await;
        assert!(!vpn.same_instance(&direct));
        assert!(registry.matches_target(id, &profile));

        profile
            .vpn
            .as_mut()
            .unwrap()
            .set_credential(Some(CredentialRef::new()));
        assert!(
            registry
                .acquire(id, options(&profile))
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
                .acquire(id, options(&profile))
                .await
                .same_instance(&vpn)
        );
        registry.stop_all();
    }
}
