use rustterm::config::{Connection, Profile, SshConfig, Uuid};
use rustterm::i18n::messages as i18n_key;
use std::collections::HashMap;

#[derive(Clone, Copy)]
pub(super) enum TargetChange {
    Edited,
    Deleted,
}

impl TargetChange {
    pub(super) fn check(opened: &Connection, saved: Option<&Profile>) -> Option<Self> {
        match saved {
            None => Some(Self::Deleted),
            Some(profile) if opened.same_session_target(&profile.connection) => None,
            Some(_) => Some(Self::Edited),
        }
    }

    pub(super) fn message(self) -> &'static str {
        match self {
            Self::Edited => i18n_key::WORKSPACE_TARGET_CHANGED,
            Self::Deleted => i18n_key::WORKSPACE_TARGET_REMOVED,
        }
    }
}

/// All information about the destination used by a live pane is bound together.
struct PaneProfile {
    opened: Profile,
    saved: bool,
    gateway: Option<Box<SshConfig>>,
    previous_target: bool,
}

fn gateway(profiles: &[Profile], id: Uuid) -> Option<&SshConfig> {
    profiles
        .iter()
        .find_map(|profile| match &profile.connection {
            Connection::Ssh(ssh) if profile.id == id => Some(ssh),
            _ => None,
        })
}

pub(super) fn gateway_matches(profiles: &[Profile], id: Uuid, opened: &SshConfig) -> bool {
    gateway(profiles, id).is_some_and(|saved| opened.same_auth_identity(saved))
}

impl PaneProfile {
    fn route_matches(&self, profiles: &[Profile]) -> bool {
        let Some(route) = self.opened.connection.ssh_profile() else {
            return true;
        };
        self.gateway
            .as_deref()
            .is_some_and(|original| gateway_matches(profiles, route, original))
    }

    fn change(&self, saved: Option<&Profile>, profiles: &[Profile]) -> Option<TargetChange> {
        if (self.saved || saved.is_some())
            && let Some(change) = TargetChange::check(&self.opened.connection, saved)
        {
            return Some(change);
        }
        (!self.route_matches(profiles)).then_some(TargetChange::Edited)
    }
}

#[derive(Default)]
pub(super) struct PaneProfiles(HashMap<usize, PaneProfile>);

impl PaneProfiles {
    pub(super) fn get(&self, id: &usize) -> Option<&Profile> {
        self.0.get(id).map(|entry| &entry.opened)
    }

    pub(super) fn current(&self, id: &usize) -> Option<&Profile> {
        self.0
            .get(id)
            .filter(|entry| !entry.previous_target)
            .map(|entry| &entry.opened)
    }

    pub(super) fn previous_target(&self, id: usize) -> bool {
        self.0.get(&id).is_some_and(|entry| entry.previous_target)
    }

    pub(super) fn bind(&mut self, id: usize, mut profile: Profile, saved: &[Profile]) {
        let original = saved.iter().find(|item| item.id == profile.id);
        // The user's selection is restored separately from the configured default.
        if let Some(original) = original {
            match (&mut profile.connection, &original.connection) {
                (Connection::Mysql(a), Connection::Mysql(b))
                | (Connection::Postgres(a), Connection::Postgres(b))
                | (Connection::ClickHouse(a), Connection::ClickHouse(b)) => {
                    a.database.clone_from(&b.database)
                }
                (Connection::Redis(a), Connection::Redis(b)) => a.database = b.database,
                (Connection::Local(a), Connection::Local(b)) => a.cwd.clone_from(&b.cwd),
                _ => {}
            }
        }
        let mut entry = PaneProfile {
            saved: original.is_some(),
            gateway: profile
                .connection
                .ssh_profile()
                .and_then(|id| gateway(saved, id))
                .cloned()
                .map(Box::new),
            opened: profile,
            previous_target: false,
        };
        entry.previous_target = entry.change(original, saved).is_some();
        self.0.insert(id, entry);
    }

    /// Reconcile on edits, not on every frame of a desktop session. Launch and
    /// persistence still check the exact configuration being used for the operation.
    pub(super) fn refresh(&mut self, profiles: &[Profile]) {
        for entry in self.0.values_mut() {
            let saved = profiles.iter().find(|item| item.id == entry.opened.id);
            entry.previous_target = entry.change(saved, profiles).is_some();
            if !entry.previous_target
                && let Some(profile) = saved
            {
                entry.opened.name.clone_from(&profile.name);
            }
        }
    }

    pub(super) fn remove(&mut self, id: &usize) {
        self.0.remove(id);
    }

    pub(super) fn route_matches(&self, id: usize, profiles: &[Profile]) -> bool {
        self.0
            .get(&id)
            .is_some_and(|entry| entry.route_matches(profiles))
    }

    pub(super) fn change(&self, id: usize, profiles: &[Profile]) -> Option<TargetChange> {
        let entry = self.0.get(&id)?;
        let saved = profiles.iter().find(|item| item.id == entry.opened.id);
        entry.change(saved, profiles)
    }

    #[cfg(test)]
    pub(super) fn from_entries(entries: impl IntoIterator<Item = (usize, Profile)>) -> Self {
        let mut profiles = Self::default();
        for (id, profile) in entries {
            profiles.bind(id, profile, &[]);
        }
        profiles
    }
}
