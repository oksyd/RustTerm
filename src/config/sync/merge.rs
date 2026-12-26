use super::*;
use serde_json::{Map, json};
use std::{collections::BTreeSet, fmt};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Local,
    Remote,
}

#[derive(Clone, Debug)]
pub struct MergeConflict {
    pub paths: Vec<String>,
}
impl fmt::Display for MergeConflict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Configuration conflict: {}", self.paths.join(", "))
    }
}
impl std::error::Error for MergeConflict {}

fn concise(text: &str, limit: usize) -> String {
    let mut chars = text.chars().filter(|c| {
        let bidi = matches!(
            c,
            '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
        );
        !c.is_control() && !bidi
    });
    let mut out: String = chars.by_ref().take(limit).collect();
    if chars.next().is_some() {
        out.push('…');
    }
    out
}

fn field_summary(field: &str, value: Option<&Value>) -> Option<String> {
    if !matches!(
        field,
        "name"
            | "host"
            | "port"
            | "font_family"
            | "font_size"
            | "app_theme"
            | "certificate_sha256"
            | "tab_switch_order"
            | "theme_scheme"
    ) {
        return None;
    }
    match value {
        None | Some(Value::Null) => Some("—".into()),
        Some(Value::String(s)) => Some(concise(s, 96)),
        Some(Value::Number(n)) => Some(n.to_string()),
        _ => None,
    }
}

fn with_values(field: &str, local: &str, remote: &str) -> String {
    crate::trf!(
        crate::i18n::messages::SYNC_CONFLICT_VALUES,
        field = field,
        local = local,
        remote = remote
    )
}

fn host_fingerprints(record: Option<&Value>) -> String {
    let Some(keys) = record.and_then(|v| v.get("keys")).and_then(Value::as_array) else {
        return "—".into();
    };
    keys.iter()
        .take(32)
        .filter_map(|v| {
            serde_json::from_value::<crate::config::HostKey>(v.clone())
                .ok()?
                .fingerprint()
                .ok()
        })
        .collect::<Vec<_>>()
        .join(", ")
}

struct Merge {
    choice: Option<Side>,
    conflicts: Vec<String>,
}
impl Merge {
    fn select<'a, T: Eq>(
        &mut self,
        path: &str,
        base: Option<&T>,
        local: Option<&'a T>,
        remote: Option<&'a T>,
        trust: bool,
    ) -> Option<&'a T> {
        if local == remote {
            return local;
        }
        if remote == base {
            return local;
        }
        if local == base && !(trust && local.is_some()) {
            return remote;
        }
        if self.choice.is_none() {
            self.conflicts.push(concise(path, 240));
        }
        if self.choice == Some(Side::Remote) {
            remote
        } else {
            local
        }
    }

    fn object(
        &mut self,
        path: &str,
        base: Option<&Value>,
        local: Option<&Value>,
        remote: Option<&Value>,
    ) -> Option<Value> {
        if let (Some(l), Some(r)) = (
            local.and_then(Value::as_object),
            remote.and_then(Value::as_object),
        ) {
            if ["type", "method", "protocol"]
                .into_iter()
                .any(|tag| l.get(tag) != r.get(tag) && (l.contains_key(tag) || r.contains_key(tag)))
            {
                // Different tagged variants carry different option schemas.
                fn pin(object: &Map<String, Value>) -> Option<&str> {
                    object.get("options")?.get("certificate_sha256")?.as_str()
                }
                let (old, new) = (pin(l), pin(r));
                let trust = old.is_some() && old != new;
                let before = self.conflicts.len();
                let selection = self.select(path, base, local, remote, trust).cloned();
                if trust
                    && self.conflicts.len() > before
                    && let Some(entry) = self.conflicts.last_mut()
                {
                    *entry = with_values(
                        entry,
                        &concise(old.unwrap_or("—"), 96),
                        &concise(new.unwrap_or("—"), 96),
                    );
                }
                return selection;
            }
            let b = base.and_then(Value::as_object);
            let keys: BTreeSet<_> = b
                .into_iter()
                .flat_map(Map::keys)
                .chain(l.keys())
                .chain(r.keys())
                .collect();
            let object = keys
                .into_iter()
                .filter_map(|k| {
                    let next = format!("{path}.{k}");
                    self.object(&next, b.and_then(|v| v.get(k)), l.get(k), r.get(k))
                        .map(|v| (k.clone(), v))
                })
                .collect();
            return Some(Value::Object(object));
        }
        // Certificates are explicit decisions even if the local copy still
        // equals the merge base. A local change already present remotely is safe.
        let trust = path.ends_with(".certificate_sha256") && local.is_some_and(Value::is_string);
        let before = self.conflicts.len();
        let selection = self.select(path, base, local, remote, trust).cloned();
        if self.conflicts.len() > before
            && let Some((_, leaf)) = path.rsplit_once('.')
            && let (Some(l), Some(r)) = (field_summary(leaf, local), field_summary(leaf, remote))
            && let Some(entry) = self.conflicts.last_mut()
        {
            *entry = with_values(entry, &l, &r);
        }
        selection
    }

    fn entries(
        &mut self,
        kind: &str,
        base: &BTreeMap<Uuid, Positioned>,
        local: &BTreeMap<Uuid, Positioned>,
        remote: &BTreeMap<Uuid, Positioned>,
    ) -> BTreeMap<Uuid, Positioned> {
        let keys: BTreeSet<_> = base
            .keys()
            .chain(local.keys())
            .chain(remote.keys())
            .collect();
        keys.into_iter()
            .filter_map(|id| {
                let (b, l, r) = (base.get(id), local.get(id), remote.get(id));
                let name = l
                    .or(r)
                    .and_then(|item| item.value.get("name"))
                    .and_then(Value::as_str);
                let path = name.map_or_else(
                    || format!("{kind}/{id}"),
                    |name| format!("{kind}/{} ({id})", concise(name, 64)),
                );
                let value = self.object(
                    &path,
                    b.map(|v| &v.value),
                    l.map(|v| &v.value),
                    r.map(|v| &v.value),
                )?;
                let pos = self
                    .select(
                        &format!("{path}.position"),
                        b.map(|v| &v.position),
                        l.map(|v| &v.position),
                        r.map(|v| &v.position),
                        false,
                    )
                    .copied()
                    .unwrap_or_default();
                Some((
                    *id,
                    Positioned {
                        position: pos,
                        value,
                    },
                ))
            })
            .collect()
    }

    fn map<K: Ord + Clone + fmt::Display, T: Eq + Clone>(
        &mut self,
        kind: &str,
        base: Option<&BTreeMap<K, T>>,
        local: &BTreeMap<K, T>,
        remote: &BTreeMap<K, T>,
        trust: bool,
    ) -> BTreeMap<K, T> {
        let keys: BTreeSet<_> = base
            .into_iter()
            .flat_map(BTreeMap::keys)
            .chain(local.keys())
            .chain(remote.keys())
            .collect();
        keys.into_iter()
            .filter_map(|k| {
                self.select(
                    &format!("{kind}/{k}"),
                    base.and_then(|v| v.get(k)),
                    local.get(k),
                    remote.get(k),
                    trust,
                )
                .map(|v| (k.clone(), v.clone()))
            })
            .collect()
    }

    fn secrets<K: Ord + Clone + fmt::Display, T: Eq + Clone>(
        &mut self,
        kind: &str,
        base: Option<&BTreeMap<K, T>>,
        local: Option<&BTreeMap<K, T>>,
        remote: Option<&BTreeMap<K, T>>,
    ) -> Option<BTreeMap<K, T>> {
        match (local, remote) {
            (Some(l), Some(r)) => Some(self.map(kind, base, l, r, false)),
            (l, r) => l.or(r).cloned(),
        }
    }
}

impl Snapshot {
    pub fn merge(
        base: Option<&Self>,
        local: &Self,
        remote: &Self,
        choice: Option<Side>,
    ) -> Result<Self, MergeConflict> {
        let invalid = || MergeConflict {
            paths: vec!["Unsupported or invalid synchronization document".into()],
        };
        for item in [base, Some(local), Some(remote)].into_iter().flatten() {
            item.data.validate_header().map_err(|_| invalid())?;
        }
        let empty = Document {
            version: 1,
            settings: portable::document(&AppConfig::default())
                .map_err(|_| invalid())?
                .settings,
            profiles: BTreeMap::new(),
            vpn_gateways: BTreeMap::new(),
            groups: BTreeMap::new(),
            commands: BTreeMap::new(),
            hosts: BTreeMap::new(),
            credentials: None,
            keys: None,
        };
        let base = base.map_or(&empty, |s| &s.data);
        let (l, r) = (&local.data, &remote.data);
        let mut m = Merge {
            choice,
            conflicts: Vec::new(),
        };
        // A profile can retain its credential reference after a keyring item
        // was lost. Such a device has no local edit to that credential.
        let mut local_credentials = l.credentials.as_ref().map(std::borrow::Cow::Borrowed);
        if let (Some(entries), Some(prior)) = (&mut local_credentials, &base.credentials) {
            for slot in &local.missing_credentials {
                if let Some(original) = prior.get(slot) {
                    entries.to_mut().insert(slot.clone(), original.clone());
                }
            }
        }
        let mut merged = Document {
            version: 1,
            settings: m
                .object(
                    "settings",
                    Some(&base.settings),
                    Some(&l.settings),
                    Some(&r.settings),
                )
                .unwrap_or_else(|| json!({})),
            profiles: m.entries("connection", &base.profiles, &l.profiles, &r.profiles),
            vpn_gateways: m.entries("VPN", &base.vpn_gateways, &l.vpn_gateways, &r.vpn_gateways),
            groups: m.entries("group", &base.groups, &l.groups, &r.groups),
            commands: m.entries("command", &base.commands, &l.commands, &r.commands),
            hosts: m.map(
                "SSH fingerprint",
                Some(&base.hosts),
                &l.hosts,
                &r.hosts,
                true,
            ),
            credentials: m.secrets(
                "saved credential",
                base.credentials.as_ref(),
                local_credentials.as_deref(),
                r.credentials.as_ref(),
            ),
            keys: m.secrets(
                "SSH key",
                base.keys.as_ref(),
                l.keys.as_ref(),
                r.keys.as_ref(),
            ),
        };
        if !m.conflicts.is_empty() {
            for summary in &mut m.conflicts {
                if let Some(host) = summary.strip_prefix("SSH fingerprint/") {
                    let l = host_fingerprints(l.hosts.get(host));
                    let r = host_fingerprints(r.hosts.get(host));
                    *summary = with_values(summary, &l, &r);
                }
            }
            return Err(MergeConflict { paths: m.conflicts });
        }
        // A credential from one side must not be redirected to an endpoint or
        // jump host edited on the other, even when the merge was conflict-free.
        if let Some(mut credentials) = merged.credentials.take() {
            credentials.retain(|slot, secret| {
                let Some((id, role)) = Role::parse_slot(slot) else {
                    return false;
                };
                merged.binding(id, role).as_ref() == Some(&secret.binding)
            });
            merged.credentials = Some(credentials);
        }
        if let Some(keys) = &mut merged.keys {
            // Imported keys are content-addressed and immutable. Removing a
            // local copy does not remove a shared key still named by a profile.
            for known in [r.keys.as_ref(), l.keys.as_ref()].into_iter().flatten() {
                for (id, original) in known {
                    keys.entry(*id).or_insert_with(|| original.clone());
                }
            }
            let profiles: Vec<_> = merged
                .profiles
                .values()
                .map(|p| serde_json::from_value(p.value.clone()))
                .collect::<Result<_, _>>()
                .map_err(|_| invalid())?;
            let referenced = managed_ids(&profiles);
            keys.retain(|id, _| referenced.contains(id));
        }
        Ok(Self {
            data: merged,
            reviewed_hosts: Some(l.hosts.clone()),
            reviewed_pins: Some(l.certificate_pins()),
            missing_credentials: BTreeSet::new(),
        })
    }
}

/// Preserve edits completed by a live session while the sync commit ran on the
/// worker. Session state and the lock always come from the live workspace.
pub fn rebase_local_edits(
    before: &AppConfig,
    current: &AppConfig,
    mut applied: AppConfig,
) -> Result<AppConfig> {
    let mut merge = Merge {
        choice: Some(Side::Local),
        conflicts: Vec::new(),
    };
    fn value<T: Serialize + serde::de::DeserializeOwned>(
        merge: &mut Merge,
        b: &T,
        l: &T,
        r: &T,
    ) -> Result<T> {
        let result = merge.object(
            "",
            Some(&serde_json::to_value(b)?),
            Some(&serde_json::to_value(l)?),
            Some(&serde_json::to_value(r)?),
        );
        Ok(serde_json::from_value(result.unwrap_or(Value::Null))?)
    }
    fn list<T: Serialize + serde::de::DeserializeOwned>(
        merge: &mut Merge,
        b: &[T],
        l: &[T],
        r: &[T],
        id: impl Fn(&T) -> Uuid,
    ) -> Result<Vec<T>> {
        let map = |items: &[T]| -> Result<BTreeMap<Uuid, Positioned>> {
            items
                .iter()
                .enumerate()
                .map(|(position, t)| {
                    Ok((
                        id(t),
                        Positioned {
                            position,
                            value: serde_json::to_value(t)?,
                        },
                    ))
                })
                .collect()
        };
        let merged = merge.entries("", &map(b)?, &map(l)?, &map(r)?);
        let mut sorted: Vec<_> = merged.into_values().collect();
        sorted.sort_by_key(|t| t.position);
        sorted
            .into_iter()
            .map(|t| Ok(serde_json::from_value(t.value)?))
            .collect()
    }
    fn unresolved(config: &AppConfig) -> std::borrow::Cow<'_, [Profile]> {
        let mut profiles = std::borrow::Cow::Borrowed(config.profiles.as_slice());
        if !config.vpn_gateways.is_empty() {
            for profile in profiles.to_mut() {
                profile.clear_resolved_vpn();
            }
        }
        profiles
    }
    let mut profiles = list(
        &mut merge,
        &unresolved(before),
        &unresolved(current),
        &unresolved(&applied),
        |p: &Profile| p.id,
    )?;
    let mut gateways = list(
        &mut merge,
        &before.vpn_gateways,
        &current.vpn_gateways,
        &applied.vpn_gateways,
        |p| p.id,
    )?;
    // A late credential write must not attach to a newly restored destination.
    let remote = portable::document(&applied)?;
    let local = portable::document(current)?;
    let old_refs = credential_index(before);
    let current_refs = credential_index(current);
    let applied_refs = credential_index(&applied);
    let live: BTreeMap<_, _> = current.profiles.iter().map(|p| (p.id, p)).collect();
    for profile in &mut profiles {
        if let Some(now) = live.get(&profile.id)
            && Role::ALL.into_iter().any(|role| {
                let slot = (profile.id, role);
                old_refs.get(&slot) != current_refs.get(&slot)
            })
            && Role::ALL
                .into_iter()
                .any(|role| remote.binding(profile.id, role) != local.binding(profile.id, role))
        {
            profile.connection = now.connection.clone();
            profile.vpn_profile = now.vpn_profile;
        }
    }
    let mut combined = remote.clone();
    combined.profiles = portable::profile_entries(&profiles)?;
    combined.vpn_gateways = portable::vpn_entries(&gateways)?;
    let original = portable::document(before)?;
    let valid = |id, role, reference| {
        let slot = (id, role);
        let binding = combined.binding(id, role);
        if old_refs.get(&slot) == Some(&reference) {
            return binding.is_some() && original.binding(id, role) == binding;
        }
        [(&current_refs, &local), (&applied_refs, &remote)]
            .into_iter()
            .any(|(items, doc)| {
                items.get(&slot) == Some(&reference)
                    && binding.is_some()
                    && doc.binding(id, role) == binding
            })
    };
    for vpn in &mut gateways {
        if let Some(reference) = vpn.gateway.credential()
            && !valid(vpn.id, Role::Gateway, reference)
        {
            vpn.gateway.set_credential(None);
        }
    }
    for profile in &mut profiles {
        for role in Role::ALL {
            if matches!(role, Role::Login)
                && matches!(&profile.connection,Connection::Ssh(c) if matches!(c.auth,AuthMethod::PrivateKey{..}))
            {
                continue;
            }
            let Some(reference) = role.reference(profile) else {
                continue;
            };
            if !valid(profile.id, role, reference) {
                role.assign(profile, None);
            }
        }
    }
    applied.profiles = profiles;
    applied.vpn_gateways = gateways;
    applied.resolve_vpn_profiles()?;
    applied.groups = list(
        &mut merge,
        &before.groups,
        &current.groups,
        &applied.groups,
        |g| g.id,
    )?;
    applied.quick_commands = list(
        &mut merge,
        &before.quick_commands,
        &current.quick_commands,
        &applied.quick_commands,
        |c| c.id,
    )?;
    applied.settings = value(
        &mut merge,
        &before.settings,
        &current.settings,
        &applied.settings,
    )?;
    applied.app_lock = current.app_lock.clone();
    applied.rdp_views = current.rdp_views.clone();
    applied.validate()?;
    Ok(applied)
}
