use rustterm::config::{Connection, Profile, SshSessionPosition, Uuid};
use std::collections::HashMap;

/// Live pane instances reserve their numbers, independent of tab order and profile names.
#[derive(Default)]
pub(super) struct SessionNames {
    panes: HashMap<usize, SessionName>,
}

struct SessionName {
    owner: Uuid,
    number: u64,
    alias: Option<String>,
}

// Only a separate, complete suffix identifies a session. A host:port is an address.
pub(super) fn matches_session_number(number: u64, query: &str) -> bool {
    if number <= 1 || !query.contains(':') {
        return false;
    }
    let suffix = format!(":{number}");
    query.split_whitespace().any(|term| term == suffix)
}

impl SessionNames {
    pub fn assign(&mut self, id: usize, profile: &Profile, saved: Option<SshSessionPosition>) {
        if !matches!(profile.connection, Connection::Ssh(_)) {
            self.remove(id);
            return;
        }
        if self
            .panes
            .get(&id)
            .is_some_and(|entry| entry.owner == profile.id)
        {
            return; // Reconnecting keeps the instance's number.
        }
        self.remove(id);
        let available = |number| {
            number != 0
                && !self
                    .panes
                    .values()
                    .any(|entry| entry.owner == profile.id && entry.number == number)
        };
        let number = if let Some(saved) =
            saved.filter(|saved| available(saved.number) && saved.last >= saved.number)
        {
            saved.number
        } else {
            // Fill the lowest free slot; a closed tab no longer reserves its number.
            let mut next = 1;
            while !available(next) {
                next += 1;
            }
            next
        };
        self.panes.insert(
            id,
            SessionName {
                owner: profile.id,
                number,
                alias: None,
            },
        );
    }

    pub fn remove(&mut self, id: usize) {
        self.panes.remove(&id);
    }

    pub fn position(&self, id: usize) -> Option<SshSessionPosition> {
        let &SessionName { owner, number, .. } = self.panes.get(&id)?;
        Some(SshSessionPosition {
            number,
            // Retain the snapshot format used by earlier builds. This value is
            // not an allocation counter; only currently open panes occupy slots.
            last: self
                .panes
                .values()
                .filter_map(|entry| (entry.owner == owner).then_some(entry.number))
                .max()
                .unwrap_or(number),
        })
    }

    pub fn suffix(&self, id: usize) -> String {
        match self.panes.get(&id) {
            Some(entry) if entry.number > 1 => format!(":{}", entry.number),
            _ => String::new(),
        }
    }

    pub fn matches_number(&self, id: usize, query: &str) -> bool {
        self.panes
            .get(&id)
            .is_some_and(|entry| matches_session_number(entry.number, query))
    }

    pub fn contains(&self, id: usize) -> bool {
        self.panes.contains_key(&id)
    }

    pub fn alias(&self, id: usize) -> Option<&str> {
        self.panes.get(&id)?.alias.as_deref()
    }

    pub fn valid_alias(value: &str) -> bool {
        value.trim().chars().take(65).count() <= 64
            && matches!(
                crate::app::ui::escaped_name(value),
                std::borrow::Cow::Borrowed(_)
            )
    }

    pub fn set_alias(&mut self, id: usize, value: &str) {
        if !Self::valid_alias(value) {
            return;
        }
        if let Some(entry) = self.panes.get_mut(&id) {
            let value = value.trim();
            entry.alias = (!value.is_empty()).then(|| value.to_owned());
        }
    }

    pub fn original(&self, id: usize, name: &str) -> String {
        format!("{name}{}", self.suffix(id))
    }

    pub fn name(&self, id: usize, original: &str) -> String {
        self.alias(id)
            .map_or_else(|| self.original(id, original), str::to_owned)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aliases_do_not_reserve_extra_numbers_or_leak_into_restored_sessions() {
        let profile = Profile::ssh("deploy", Default::default());
        let mut names = SessionNames::default();
        names.assign(1, &profile, None);
        names.assign(2, &profile, None);
        let saved = names.position(2);
        names.set_alias(2, "  logs  ");
        names.assign(3, &profile, None);
        assert_eq!(names.name(3, "deploy"), "deploy:3");
        assert_eq!(names.name(2, "deploy"), "logs");
        assert_eq!(names.original(2, "deploy"), "deploy:2");
        assert!(names.matches_number(2, "deploy :2"));
        assert!(!names.matches_number(2, "deploy:2 :22"));
        assert!(!names.matches_number(1, "deploy :1"));
        for invalid in ["two\nlines", "abc\u{202e}def", &"a".repeat(65)] {
            names.set_alias(2, invalid);
            assert_eq!(names.name(2, "deploy"), "logs");
        }
        names.remove(2);
        names.assign(2, &profile, saved);
        assert_eq!(names.name(2, "deploy"), "deploy:2");
    }

    #[test]
    fn closing_the_second_ssh_tab_reuses_suffix_two_on_every_reopen() {
        let profile = Profile::ssh("server", Default::default());
        let mut names = SessionNames::default();
        names.assign(1, &profile, None);
        for id in 2..6 {
            names.assign(id, &profile, None);
            assert_eq!(names.name(id, &profile.name), "server:2");
            names.remove(id);
        }
        assert_eq!(names.name(1, &profile.name), "server");
    }

    #[test]
    fn closed_ssh_numbers_are_reused_without_renumbering_live_sessions() {
        let profile = Profile::ssh("生产服务器", Default::default());
        let mut names = SessionNames::default();
        for id in [10, 20, 30] {
            names.assign(id, &profile, None);
        }
        assert_eq!(names.name(10, &profile.name), "生产服务器");
        assert_eq!(names.name(20, &profile.name), "生产服务器:2");
        assert_eq!(names.name(30, &profile.name), "生产服务器:3");
        names.assign(20, &profile, None);
        assert_eq!(names.name(20, &profile.name), "生产服务器:2");
        names.remove(20);
        names.assign(40, &profile, None);
        assert_eq!(names.name(40, &profile.name), "生产服务器:2");
        assert_eq!(names.name(10, &profile.name), "生产服务器");
        assert_eq!(names.name(30, &profile.name), "生产服务器:3");
        names.remove(40);
        names.assign(50, &profile, None);
        assert_eq!(names.name(50, &profile.name), "生产服务器:2");
        names.remove(10);
        names.assign(60, &profile, None);
        assert_eq!(names.name(60, &profile.name), "生产服务器");
        assert_eq!(names.name(30, &profile.name), "生产服务器:3");
        for id in [30, 50, 60] {
            names.remove(id);
        }
        names.assign(70, &profile, None);
        assert_eq!(names.name(70, &profile.name), "生产服务器");
        assert_eq!(profile.name, "生产服务器");
    }

    #[test]
    fn restoring_reordered_panes_preserves_live_numbers_and_reuses_gaps() {
        let profile = Profile::ssh("server", Default::default());
        let mut names = SessionNames::default();
        for id in [1, 2, 3, 4] {
            names.assign(id, &profile, None);
        }
        names.remove(2);
        names.remove(4);
        let third = names.position(3).unwrap();
        let first = names.position(1).unwrap();
        let mut restored = SessionNames::default();
        restored.assign(100, &profile, Some(third));
        restored.assign(101, &profile, Some(first));
        restored.assign(102, &profile, None);
        assert_eq!(restored.name(100, &profile.name), "server:3");
        assert_eq!(restored.name(101, &profile.name), "server");
        assert_eq!(restored.name(102, &profile.name), "server:2");
        restored.assign(103, &profile, None);
        assert_eq!(restored.name(103, &profile.name), "server:4");
    }

    #[test]
    fn numbering_uses_profile_identity_and_leaves_other_protocols_unchanged() {
        let profile = Profile::ssh("server", Default::default());
        let other = Profile::ssh("server", Default::default());
        let rdp = Profile::rdp("server", Default::default());
        let mut names = SessionNames::default();
        names.assign(1, &profile, None);
        names.assign(2, &profile, None);
        names.assign(3, &other, None);
        names.assign(4, &rdp, None);
        assert_eq!(names.name(2, &profile.name), "server:2");
        assert_eq!(names.name(3, &other.name), "server");
        assert_eq!(names.position(4), None);
        let mut renamed = profile.clone();
        renamed.name = "renamed:host".into();
        names.assign(2, &renamed, None);
        assert_eq!(names.name(2, &renamed.name), "renamed:host:2");
    }

    #[test]
    fn conflicting_restored_numbers_do_not_create_identical_session_names() {
        let profile = Profile::ssh("server", Default::default());
        let saved = SshSessionPosition { number: 2, last: 3 };
        let mut names = SessionNames::default();
        names.assign(1, &profile, Some(saved));
        names.assign(2, &profile, Some(saved));
        assert_eq!(names.name(1, &profile.name), "server:2");
        assert_eq!(names.name(2, &profile.name), "server");
    }

    #[test]
    fn old_snapshot_counter_does_not_skip_available_numbers() {
        let profile = Profile::ssh("server", Default::default());
        let mut names = SessionNames::default();
        names.assign(
            1,
            &profile,
            Some(SshSessionPosition {
                number: 1,
                last: 99,
            }),
        );
        names.assign(2, &profile, None);
        assert_eq!(names.name(2, &profile.name), "server:2");
    }
}
