use super::*;
use crate::config::{Group, QuickCommand, Settings, known_hosts::TrustedHost};
use serde_json::Map;

const DEVICE_SETTINGS: &[&str] = &[
    "window_width",
    "window_height",
    "sidebar_width",
    "files_width",
    "update_proxy",
    "auto_download_portable_updates",
];

fn portable_settings(settings: &Settings) -> Result<Value> {
    let mut fields = serde_json::to_value(settings)?;
    let map = fields
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("Invalid settings"))?;
    for field in DEVICE_SETTINGS {
        map.remove(*field);
    }
    if settings.font_family == Settings::default().font_family {
        map.remove("font_family");
    }
    Ok(fields)
}

pub(super) fn restore_settings(settings: &Settings, portable: &Value) -> Result<Settings> {
    let device = serde_json::to_value(settings)?;
    let mut full = serde_json::to_value(Settings::default())?;
    let object = full
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("Invalid settings"))?;
    let incoming = portable
        .as_object()
        .ok_or_else(|| anyhow::anyhow!("Invalid synchronized settings"))?;
    ensure!(
        incoming
            .keys()
            .all(|k| !DEVICE_SETTINGS.contains(&k.as_str())),
        "Device settings cannot be imported"
    );
    object.extend(incoming.clone());
    for field in DEVICE_SETTINGS {
        match device.get(*field) {
            Some(value) => {
                object.insert((*field).into(), value.clone());
            }
            None => {
                object.remove(*field);
            }
        }
    }
    Ok(serde_json::from_value(full)?)
}

pub(super) fn portable_profile(original: &Profile) -> Option<Profile> {
    let mut profile = original.clone();
    match &mut profile.connection {
        Connection::Local(_) | Connection::Sqlite(_) => return None,
        Connection::Ssh(ssh) => {
            match &mut ssh.auth {
                AuthMethod::PrivateKey { .. } => ssh.auth = AuthMethod::UnboundPrivateKey,
                AuthMethod::Agent { socket } => *socket = None,
                _ => {}
            }
            for hop in &mut ssh.jump_hosts {
                if hop.identity_file.take().is_some() {
                    hop.unbound_identity = true;
                }
                hop.agent_socket = None;
            }
        }
        Connection::Rdp(rdp) => {
            copy_rdp_local_settings(rdp, &Default::default());
        }
        Connection::Pve(pve) => pve.ca_file = None,
        Connection::Elasticsearch(es) => es.ca_file = None,
        _ => {}
    }
    profile.connection.set_credential(None);
    if let Some(account) = profile.connection.rdp_gateway_account_mut() {
        account.credential = None;
    }
    if let Some(vpn) = profile.connection.vpn_gateway_mut() {
        vpn.set_credential(None);
    }
    Some(profile)
}

fn positioned<T: Serialize>(
    entries: impl Iterator<Item = (Uuid, T)>,
) -> Result<BTreeMap<Uuid, Positioned>> {
    entries
        .enumerate()
        .map(|(position, (id, item))| {
            Ok((
                id,
                Positioned {
                    position,
                    value: serde_json::to_value(item)?,
                },
            ))
        })
        .collect()
}

pub(super) fn profile_entries(profiles: &[Profile]) -> Result<BTreeMap<Uuid, Positioned>> {
    positioned(
        profiles
            .iter()
            .filter_map(portable_profile)
            .map(|p| (p.id, p)),
    )
}

pub(super) fn document(config: &AppConfig) -> Result<Document> {
    Ok(Document {
        version: 1,
        settings: portable_settings(&config.settings)?,
        profiles: profile_entries(&config.profiles)?,
        groups: positioned(config.groups.iter().map(|g| (g.id, g)))?,
        commands: positioned(config.quick_commands.iter().map(|c| (c.id, c)))?,
        hosts: BTreeMap::new(),
        credentials: None,
        keys: None,
    })
}

pub fn same_portable_config(a: &AppConfig, b: &AppConfig) -> bool {
    let (Ok(a_document), Ok(b_document)) = (document(a), document(b)) else {
        return false;
    };
    fn references(
        config: &AppConfig,
    ) -> impl Iterator<
        Item = (
            Uuid,
            Option<crate::config::CredentialRef>,
            Option<crate::config::CredentialRef>,
        ),
    > + '_ {
        config
            .profiles
            .iter()
            .filter(|p| !matches!(p.connection, Connection::Local(_) | Connection::Sqlite(_)))
            .map(|p| {
                (
                    p.id,
                    p.connection.credential_ref(),
                    p.connection
                        .vpn_gateway()
                        .and_then(|g| g.credential())
                        .or_else(|| {
                            p.connection
                                .rdp_gateway_account()
                                .and_then(|a| a.credential)
                        }),
                )
            })
    }
    a_document == b_document && references(a).eq(references(b))
}

pub(super) fn hosts_map(hosts: &KnownHosts) -> Result<BTreeMap<String, Value>> {
    hosts
        .entries()
        .iter()
        .map(|h| {
            Ok((
                crate::config::ssh::endpoint(&h.host, h.port),
                serde_json::to_value(h)?,
            ))
        })
        .collect()
}

pub(super) fn read_hosts(data: &BTreeMap<String, Value>) -> Result<KnownHosts> {
    let mut hosts = KnownHosts::default();
    for (id, entry) in data {
        let record: TrustedHost = serde_json::from_value(entry.clone())?;
        ensure!(
            id == &crate::config::ssh::endpoint(&record.host, record.port)
                && (1..=32).contains(&record.keys.len()),
            "Invalid synchronized host trust record"
        );
        for key in record.keys {
            hosts.trust_explicit(&record.host, record.port, &key.algorithm, &key.public_key)?;
        }
    }
    ensure!(
        &hosts_map(&hosts)? == data,
        "Invalid duplicate or noncanonical synchronized host key"
    );
    Ok(hosts)
}

pub(super) fn auth_identity(connection: &Value) -> Vec<Value> {
    // Endpoint and authentication selectors only. Changing the target, its TLS
    // trust, account or route must never carry an unrelated saved password over.
    let options = &connection["options"];
    let mut fields = Map::new();
    for key in [
        "host",
        "endpoint",
        "port",
        "username",
        "domain",
        "database",
        "tls",
        "auth",
        "token_id",
        "ssh_profile",
        "gateway",
        "gateway_account",
        "security",
        "load_balance_info",
        "broker_targets",
        "vpn",
        "jump_hosts",
        "nodes",
        "topology",
        "sentinel_service",
        "sentinel_username",
        "certificate_sha256",
    ] {
        if let Some(value) = options.get(key) {
            fields.insert(key.into(), value.clone());
        }
    }
    for key in ["preconnection_id", "preconnection_blob", "multiparty"] {
        if let Some(value) = options["session"].get(key) {
            fields.insert(key.into(), value.clone());
        }
    }
    if options
        .pointer("/session/public_mode")
        .and_then(Value::as_bool)
        == Some(true)
    {
        fields.insert("public_mode".into(), Value::Bool(true));
    }
    vec![connection["type"].clone(), Value::Object(fields)]
}

pub(super) fn materialize(data: &Document, current: &AppConfig) -> Result<AppConfig> {
    fn ordered<T: serde::de::DeserializeOwned>(
        entries: &BTreeMap<Uuid, Positioned>,
        id: impl Fn(&T) -> Uuid,
    ) -> Result<Vec<T>> {
        let mut ordered: Vec<_> = entries.iter().collect();
        ordered.sort_by_key(|(key, e)| (e.position, **key));
        ordered
            .into_iter()
            .map(|(key, e)| {
                let object = serde_json::from_value(e.value.clone())?;
                ensure!(*key == id(&object), "Inconsistent synced object ID");
                Ok(object)
            })
            .collect()
    }
    let mut result = current.clone();
    result.settings = restore_settings(&current.settings, &data.settings)?;
    result.groups = ordered(&data.groups, |g: &Group| g.id)?;
    result.quick_commands = ordered(&data.commands, |c: &QuickCommand| c.id)?;
    let mut remote = ordered(&data.profiles, |p: &Profile| p.id)?;
    let old: BTreeMap<_, _> = current.profiles.iter().map(|p| (p.id, p)).collect();
    for p in &mut remote {
        let sanitized = portable_profile(p)
            .ok_or_else(|| anyhow::anyhow!("A device-local connection cannot be imported"))?;
        ensure!(
            p.connection == sanitized.connection,
            "Unexpected device-local data in synchronized profile"
        );
        if let Some(original) = old.get(&p.id) {
            ensure!(
                !matches!(
                    &original.connection,
                    Connection::Local(_) | Connection::Sqlite(_)
                ),
                "Synchronized connection conflicts with a device-local connection"
            );
            if device_identity_matches(data, p, original, &old)? {
                restore_device_fields(&mut p.connection, &original.connection);
            }
        }
    }
    let mut remote = remote.into_iter();
    result.profiles = current
        .profiles
        .iter()
        .filter_map(|old| {
            if matches!(old.connection, Connection::Local(_) | Connection::Sqlite(_)) {
                let mut local = old.clone();
                if local.group.is_some_and(|id| !data.groups.contains_key(&id)) {
                    local.group = None;
                }
                Some(local)
            } else {
                remote.next()
            }
        })
        .collect();
    result.profiles.extend(remote);
    result.validate()?;
    Ok(result)
}

fn device_identity_matches(
    data: &Document,
    target: &Profile,
    original: &Profile,
    old: &BTreeMap<Uuid, &Profile>,
) -> Result<bool> {
    fn matches(data: &Document, local: &Profile) -> Result<bool> {
        let Some(portable) = portable_profile(local) else {
            return Ok(false);
        };
        let Some(entry) = data.profiles.get(&local.id) else {
            return Ok(false);
        };
        Ok(auth_identity(&entry.value["connection"])
            == auth_identity(&serde_json::to_value(portable.connection)?))
    }
    if !matches(data, original)? {
        return Ok(false);
    }
    if let Some(route) = target.connection.ssh_profile() {
        return old
            .get(&route)
            .map_or(Ok(false), |previous| matches(data, previous));
    }
    Ok(true)
}

fn restore_device_fields(target: &mut Connection, local: &Connection) {
    match (target, local) {
        (Connection::Ssh(to), Connection::Ssh(from)) => {
            match (&mut to.auth, &from.auth) {
                (AuthMethod::UnboundPrivateKey, AuthMethod::PrivateKey { .. }) => {
                    to.auth = from.auth.clone()
                }
                (AuthMethod::Agent { socket }, AuthMethod::Agent { socket: old }) => {
                    socket.clone_from(old)
                }
                _ => {}
            }
            for hop in &mut to.jump_hosts {
                if let Some(old) = from.jump_hosts.iter().find(|h| {
                    h.host == hop.host && h.port == hop.port && h.username == hop.username
                }) {
                    if hop.unbound_identity && old.identity_file.is_some() {
                        hop.identity_file.clone_from(&old.identity_file);
                        hop.unbound_identity = false;
                    }
                    hop.agent_socket.clone_from(&old.agent_socket);
                }
            }
        }
        (Connection::Rdp(to), Connection::Rdp(from)) => {
            copy_rdp_local_settings(to, from);
        }
        (Connection::Pve(to), Connection::Pve(from)) => to.ca_file.clone_from(&from.ca_file),
        (Connection::Elasticsearch(to), Connection::Elasticsearch(from)) => {
            to.ca_file.clone_from(&from.ca_file)
        }
        _ => {}
    }
}

fn copy_rdp_local_settings(to: &mut crate::config::RdpConfig, from: &crate::config::RdpConfig) {
    to.shared_folders.clone_from(&from.shared_folders);
    to.local_monitors.clone_from(&from.local_monitors);
    to.camera = from.camera;
    to.camera_devices.clone_from(&from.camera_devices);
    to.smart_card = from.smart_card;
    to.webauthn = from.webauthn;
    to.location = from.location;
    to.printer = from.printer;
    to.printer_queues.clone_from(&from.printer_queues);
    to.persistent_bitmap_cache = from.persistent_bitmap_cache;
    to.serial_ports.clone_from(&from.serial_ports);
    to.parallel_ports.clone_from(&from.parallel_ports);
    to.portable = from.portable;
    to.portable_devices.clone_from(&from.portable_devices);
    to.usb_devices.clone_from(&from.usb_devices);
}
