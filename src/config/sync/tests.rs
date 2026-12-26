use super::*;
use crate::config::{Connection, Group, Profile, SshConfig, SystemCredentialStore};
use russh::keys::ssh_key;

fn machine() -> (tempfile::TempDir, AppPaths) {
    let dir = tempfile::tempdir().unwrap();
    let paths = AppPaths::discover(Some(dir.path().join("config"))).unwrap();
    (dir, paths)
}

fn capture(config: &AppConfig, paths: &AppPaths) -> Snapshot {
    Snapshot::capture(config, paths, &SystemCredentialStore::new(), false, false).unwrap()
}

fn ssh() -> Profile {
    Profile::ssh(
        "development",
        SshConfig {
            host: "dev.example".into(),
            username: "user".into(),
            ..SshConfig::default()
        },
    )
}

#[test]
fn separate_devices_merge_independent_edits_and_keep_local_only_state() {
    let (_temp, paths) = machine();
    let mut config = AppConfig::default();
    let profile = ssh();
    let id = profile.id;
    config.profiles.push(profile);
    let base = capture(&config, &paths);
    let mut local = config.clone();
    local.settings.window_width = 900.;
    local.profiles[1].name = "updated".into();
    let Connection::Ssh(remote) = &mut config.profiles[1].connection else {
        unreachable!()
    };
    remote.port = 2222;
    let merged = Snapshot::merge(
        Some(&base),
        &capture(&local, &paths),
        &capture(&config, &paths),
        None,
    )
    .unwrap();
    let restored = merged
        .restore(&local, &paths, &SystemCredentialStore::new(), false, false)
        .unwrap();
    assert_eq!(restored.settings.window_width, 900.);
    let entry = restored.profiles.iter().find(|p| p.id == id).unwrap();
    assert_eq!(entry.name, "updated");
    assert!(matches!(&entry.connection, Connection::Ssh(c) if c.port == 2222));
    assert_eq!(restored.profiles.len(), 2);
    let mut third = local.clone();
    third.profiles[1].name = "other".into();
    let conflict = Snapshot::merge(
        Some(&base),
        &capture(&local, &paths),
        &capture(&third, &paths),
        None,
    )
    .err()
    .unwrap();
    assert!(conflict.paths.iter().any(|path| path.contains("name")));
}

#[test]
fn workspace_and_local_shell_are_not_part_of_a_portable_snapshot() {
    let (_temp, paths) = machine();
    let mut config = AppConfig::default();
    let original = capture(&config, &paths);
    config.settings.window_width = 1490.;
    let Connection::Local(local) = &mut config.profiles[0].connection else {
        unreachable!()
    };
    local.shell = "/machine/private/shell".into();
    assert!(original == capture(&config, &paths));
    let serialized = serde_json::to_string(&original).unwrap();
    assert!(!serialized.contains("password_hash"));
    assert!(!serialized.contains("window_width"));
    assert!(!serialized.contains("/machine/private"));
    config.groups.push(Group::new("Lab"));
    assert!(original != capture(&config, &paths));
}

#[derive(Default)]
struct TestVault(std::cell::RefCell<BTreeMap<Uuid, String>>);
impl CredentialStore for TestVault {
    fn get(
        &self,
        id: crate::config::CredentialRef,
    ) -> Result<crate::config::Secret, CredentialError> {
        self.0
            .borrow()
            .get(&id.0)
            .cloned()
            .map(crate::config::Secret::new)
            .ok_or(CredentialError::Missing)
    }
    fn set(
        &self,
        id: crate::config::CredentialRef,
        secret: &crate::config::Secret,
    ) -> Result<(), CredentialError> {
        self.0.borrow_mut().insert(id.0, secret.expose().into());
        Ok(())
    }
    fn delete(&self, id: crate::config::CredentialRef) -> Result<(), CredentialError> {
        self.0.borrow_mut().remove(&id.0);
        Ok(())
    }
}

#[test]
fn opting_in_on_a_second_device_recovers_password_and_later_clear_propagates() {
    use crate::config::{CredentialRef, Secret};
    let (_a, pa) = machine();
    let (_b, pb) = machine();
    let (va, vb) = (TestVault::default(), TestVault::default());
    let mut config = AppConfig::default();
    let mut account = ssh();
    let id = CredentialRef::new();
    va.set(id, &Secret::new("example-secret".into())).unwrap();
    account.connection.set_credential(Some(id));
    let profile_id = account.id;
    config.profiles.push(account);
    let remote = Snapshot::capture(&config, &pa, &va, true, false).unwrap();
    let mut b = AppConfig::default();
    let local = Snapshot::capture(&b, &pb, &vb, false, false).unwrap();
    let first = Snapshot::merge(None, &local, &remote, None).unwrap();
    b = first.restore(&b, &pb, &vb, false, false).unwrap();
    assert!(
        !b.profiles
            .iter()
            .any(|p| p.connection.credential_ref().is_some())
    );
    let opted_out = Snapshot::capture(&b, &pb, &vb, false, false).unwrap();
    assert!(first.same_for_restore(&opted_out, false, false));
    let mut base = first.clone();
    base.limit_secret_categories(false, false);
    let opted_in = Snapshot::capture(&b, &pb, &vb, true, false).unwrap();
    let latest = Snapshot::merge(Some(&base), &opted_in, &remote, None).unwrap();
    b = latest.restore(&b, &pb, &vb, true, false).unwrap();
    let account = b.profiles.iter_mut().find(|p| p.id == profile_id).unwrap();
    let restored = account.connection.credential_ref().unwrap();
    assert_eq!(vb.get(restored).unwrap().expose(), "example-secret");
    assert_ne!(restored, id);
    account.connection.set_credential(None);
    let cleared = Snapshot::capture(&b, &pb, &vb, true, false).unwrap();
    let newest = Snapshot::merge(Some(&latest), &cleared, &remote, None).unwrap();
    assert!(newest.data.credentials.unwrap().is_empty());
}

#[test]
fn unavailable_local_secret_follows_a_password_rotation_on_the_other_device() {
    let (_a, paths) = machine();
    let vault = TestVault::default();
    let mut config = AppConfig::default();
    let mut account = ssh();
    let reference = crate::config::CredentialRef::new();
    account.connection.set_credential(Some(reference));
    config.profiles.push(account);
    let snapshot = || Snapshot::capture(&config, &paths, &vault, true, false).unwrap();
    vault
        .set(reference, &crate::config::Secret::new("old".into()))
        .unwrap();
    let base = snapshot();
    vault
        .set(reference, &crate::config::Secret::new("rotated".into()))
        .unwrap();
    let remote = snapshot();
    vault.delete(reference).unwrap();
    let local = snapshot();
    let merged = Snapshot::merge(Some(&base), &local, &remote, None).unwrap();
    assert!(merged == remote);
}

#[test]
fn deleting_an_account_on_an_opted_out_device_removes_its_encrypted_secret() {
    let (_a, paths) = machine();
    let vault = TestVault::default();
    let mut config = AppConfig::default();
    let mut p = ssh();
    let reference = crate::config::CredentialRef::new();
    p.connection.set_credential(Some(reference));
    vault
        .set(reference, &crate::config::Secret::new("saved".into()))
        .unwrap();
    config.profiles.push(p);
    let remote = Snapshot::capture(&config, &paths, &vault, true, false).unwrap();
    config.profiles.pop();
    let removed = Snapshot::capture(&config, &paths, &vault, false, false).unwrap();
    let merged = Snapshot::merge(Some(&remote), &removed, &remote, None).unwrap();
    assert!(merged.data.credentials.as_ref().unwrap().is_empty());
}

#[test]
fn a_verified_host_key_requires_review_even_if_only_the_remote_changed_it() {
    const OLD: &str =
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAILM+rvN+ot98qgEN796jTiQfZfG1KaT0PtFDJ/XFSqti";
    const NEW: &str =
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIFhmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZm";
    let (_a, pa) = machine();
    let (_b, pb) = machine();
    let current = AppConfig::default();
    let local_file = pa.config.join("known_hosts.toml");
    KnownHosts::trust_and_save(&local_file, "test.example", 22, "ssh-ed25519", OLD).unwrap();
    KnownHosts::trust_and_save(
        pb.config.join("known_hosts.toml"),
        "test.example",
        22,
        "ssh-ed25519",
        NEW,
    )
    .unwrap();
    let old = capture(&current, &pa);
    let new = capture(&current, &pb);
    let conflict = Snapshot::merge(Some(&old), &old, &new, None).err().unwrap();
    assert!(conflict.paths[0].contains("test.example"));
    let selected = Snapshot::merge(Some(&old), &old, &new, Some(Side::Remote)).unwrap();
    KnownHosts::remove_and_save(&local_file, "test.example", 22).unwrap();
    assert!(
        selected
            .restore(&current, &pa, &TestVault::default(), false, false)
            .is_err()
    );
    assert!(KnownHosts::load(&local_file).unwrap().entries().is_empty());
}

#[test]
fn replacing_a_pinned_connection_requires_review_and_shows_both_fingerprints() {
    use crate::config::{PveAuth, PveConfig, RdpConfig};
    let (_a, paths) = machine();
    let mut config = AppConfig::default();
    let old_pin = "ab".repeat(32);
    let new_pin = "cd".repeat(32);
    let profile = Profile::rdp(
        "desktop",
        RdpConfig {
            certificate_sha256: Some(old_pin.clone()),
            ..RdpConfig::default()
        },
    );
    config.profiles.push(profile);
    let old = capture(&config, &paths);
    config.profiles[1].connection = Connection::Pve(PveConfig {
        auth: PveAuth::Password("user@pam".into()),
        certificate_sha256: Some(new_pin.clone()),
        ..PveConfig::default()
    });
    let modified = capture(&config, &paths);
    let messages = Snapshot::merge(Some(&old), &old, &modified, None)
        .err()
        .unwrap()
        .paths
        .join("\n");
    assert!(messages.contains(&old_pin) && messages.contains(&new_pin));
    let accepted = Snapshot::merge(Some(&old), &old, &modified, Some(Side::Remote)).unwrap();
    assert!(accepted == modified);
}

#[test]
fn independently_valid_edits_cannot_publish_a_dangling_group_reference() {
    let (_temp, paths) = machine();
    let mut config = AppConfig::default();
    let g = Group::new("group");
    let id = g.id;
    config.groups.push(g);
    let base = capture(&config, &paths);
    let mut local = config.clone();
    local.groups.clear();
    let mut profile = ssh();
    profile.group = Some(id);
    config.profiles.push(profile);
    let merged = Snapshot::merge(
        Some(&base),
        &capture(&local, &paths),
        &capture(&config, &paths),
        None,
    )
    .unwrap();
    assert!(merged.validate_for(&local).is_err());
}

#[test]
fn external_ssh_identity_never_becomes_a_private_file_on_another_device() {
    let (_temp, paths) = machine();
    let mut config = AppConfig::default();
    let mut profile = ssh();
    let Connection::Ssh(c) = &mut profile.connection else {
        unreachable!()
    };
    c.auth = AuthMethod::PrivateKey {
        path: "/private/device/key".into(),
        passphrase: None,
    };
    config.profiles.push(profile);
    let snapshot = capture(&config, &paths);
    let encoded = serde_json::to_string(&snapshot).unwrap();
    assert!(!encoded.contains("/private/device/key"));
    let new = snapshot
        .restore(
            &AppConfig::default(),
            &paths,
            &TestVault::default(),
            false,
            false,
        )
        .unwrap();
    assert!(
        matches!(&new.profiles[1].connection,Connection::Ssh(ssh) if matches!(ssh.auth,AuthMethod::UnboundPrivateKey))
    );
}

#[test]
fn opting_into_managed_keys_fetches_a_missing_local_key_and_detects_an_invalid_payload() {
    let (_a, pa) = machine();
    let (_b, pb) = machine();
    let key = ssh_key::PrivateKey::random(&mut rand::rng(), ssh_key::Algorithm::Ed25519).unwrap();
    let source = key.to_openssh(ssh_key::LineEnding::LF).unwrap();
    let id = crate::config::managed_keys::content_id(source.as_bytes());
    let mut config = AppConfig::default();
    let mut target = ssh();
    let Connection::Ssh(c) = &mut target.connection else {
        unreachable!()
    };
    c.auth = AuthMethod::ManagedKey {
        id,
        passphrase: None,
    };
    config.profiles.push(target);
    let mut remote = capture(&config, &pa);
    remote.data.keys = Some([(id, Sensitive(STANDARD.encode(source.as_bytes())))].into());
    let mut b = AppConfig::default();
    let empty = capture(&b, &pb);
    let merged = Snapshot::merge(None, &empty, &remote, None).unwrap();
    b = merged
        .restore(&b, &pb, &TestVault::default(), false, false)
        .unwrap();
    let missing = Snapshot::capture(&b, &pb, &TestVault::default(), false, true).unwrap();
    assert!(missing.data.keys.as_ref().unwrap().is_empty());
    let mut base = merged;
    base.limit_secret_categories(false, false);
    let mut result = Snapshot::merge(Some(&base), &missing, &remote, None).unwrap();
    result.validate_for(&b).unwrap();
    assert!(result == remote);
    assert!(!result.same_for_restore(&missing, false, true));
    result
        .data
        .keys
        .as_mut()
        .unwrap()
        .insert(id, Sensitive(STANDARD.encode(b"not the key")));
    assert!(result.validate_for(&b).is_err());
}

#[test]
fn conflicts_show_ordinary_field_values_but_never_saved_secrets() {
    let (_a, paths) = machine();
    let mut config = AppConfig::default();
    let mut p = ssh();
    let id = crate::config::CredentialRef::new();
    p.connection.set_credential(Some(id));
    config.profiles.push(p);
    let vault = TestVault::default();
    let snap = |config: &AppConfig, secret: &str| {
        vault
            .set(id, &crate::config::Secret::new(secret.into()))
            .unwrap();
        Snapshot::capture(config, &paths, &vault, true, false).unwrap()
    };
    let base = snap(&config, "old-secret");
    config.profiles[1].name = "alpha".into();
    let a = snap(&config, "private-local-value");
    config.profiles[1].name = "beta".into();
    let b = snap(&config, "private-remote-value");
    let messages = Snapshot::merge(Some(&base), &a, &b, None)
        .err()
        .unwrap()
        .paths
        .join("\n");
    assert!(messages.contains("alpha") && messages.contains("beta"));
    assert!(!messages.contains("private-") && !messages.contains("old-secret"));
}

#[test]
fn a_changed_route_cannot_receive_another_servers_secret() {
    let (_a, pa) = machine();
    let (_b, pb) = machine();
    let vault = TestVault::default();
    let route = ssh();
    let mut config = AppConfig::default();
    let route_id = route.id;
    config.profiles.push(route);
    let id = crate::config::CredentialRef::new();
    let db = Profile::mysql(
        "db",
        crate::config::SqlConfig {
            host: "db.example".into(),
            ssh_profile: Some(route_id),
            credential: Some(id),
            ..crate::config::SqlConfig::mysql()
        },
    );
    config.profiles.push(db);
    vault
        .set(id, &crate::config::Secret::new("old-secret".into()))
        .unwrap();
    let original = Snapshot::capture(&config, &pa, &vault, true, false).unwrap();
    let mut target = config.clone();
    let Connection::Ssh(route) = &mut target.profiles[1].connection else {
        unreachable!()
    };
    route.host = "another.example".into();
    let changed_route = capture(&target, &pb);
    let merged = Snapshot::merge(Some(&original), &original, &changed_route, None).unwrap();
    let saved = merged.restore(&config, &pa, &vault, false, false).unwrap();
    assert!(
        saved
            .profiles
            .iter()
            .all(|p| p.connection.credential_ref().is_none())
    );
    assert!(merged.data.credentials.unwrap().is_empty());
}

#[test]
fn changing_a_preference_back_to_its_omitted_default_resets_other_devices() {
    let (_a, paths) = machine();
    let mut local = AppConfig::default();
    local.settings.tab_switch_order = crate::config::TabSwitchOrder::RecentlyUsed;
    let before = capture(&local, &paths);
    let after = capture(&AppConfig::default(), &paths);
    let merged = Snapshot::merge(Some(&before), &before, &after, None).unwrap();
    let restored = merged
        .restore(&local, &paths, &TestVault::default(), false, false)
        .unwrap();
    assert_eq!(
        restored.settings.tab_switch_order,
        crate::config::TabSwitchOrder::TabBar
    );
}

#[test]
fn live_edits_rebased_after_sync_cannot_retarget_a_restored_credential() {
    let mut original = AppConfig::default();
    original.profiles.push(ssh());
    let mut received = original.clone();
    received.profiles[1]
        .connection
        .set_credential(Some(crate::config::CredentialRef::new()));
    let mut live = original.clone();
    let Connection::Ssh(c) = &mut live.profiles[1].connection else {
        unreachable!()
    };
    c.host = "different.example".into();
    let result = rebase_local_edits(&original, &live, received).unwrap();
    assert!(
        matches!(&result.profiles[1].connection,Connection::Ssh(c) if c.host=="different.example")
    );
    assert!(result.profiles[1].connection.credential_ref().is_none());
}

#[test]
fn failed_restore_rolls_back_only_the_newly_staged_secrets() {
    use crate::config::{CredentialRef, Secret};
    let (_a, pa) = machine();
    let (_b, pb) = machine();
    let (source, destination) = (TestVault::default(), TestVault::default());
    let untouched = CredentialRef::new();
    destination
        .set(untouched, &Secret::new("untouched".into()))
        .unwrap();
    let mut config = AppConfig::default();
    let mut account = ssh();
    let password = CredentialRef::new();
    account.connection.set_credential(Some(password));
    source
        .set(password, &Secret::new("new secret".into()))
        .unwrap();
    config.profiles.push(account);
    let synced = Snapshot::capture(&config, &pa, &source, true, false).unwrap();
    let target = AppConfig::default();
    std::fs::create_dir_all(pb.config.join("config.toml")).unwrap();
    assert!(
        synced
            .restore(&target, &pb, &destination, true, false)
            .is_err()
    );
    assert_eq!(destination.0.borrow().len(), 1);
    assert_eq!(destination.get(untouched).unwrap().expose(), "untouched");
}

#[test]
fn sync_does_not_grant_a_remote_host_access_to_another_machines_devices() {
    use crate::config::RdpConfig;
    let profile = Profile::rdp(
        "desktop",
        RdpConfig {
            printer: true,
            camera: true,
            location: true,
            camera_devices: vec!["ab".repeat(32)],
            printer_queues: vec!["My office".into()],
            smart_card: true,
            webauthn: true,
            serial_ports: vec!["COM3".to_owned()],
            parallel_ports: vec!["LPT1".into()],
            portable: true,
            portable_devices: vec!["aa".repeat(32)],
            usb_devices: vec!["1234:abcd".to_owned()],
            persistent_bitmap_cache: true,
            gateway: Some("gateway.example".into()),
            ..Default::default()
        },
    );
    let portable = super::portable::portable_profile(&profile).unwrap();
    let Connection::Rdp(rdp) = portable.connection else {
        panic!()
    };
    assert!(!rdp.portable && rdp.portable_devices.is_empty());
    assert!(!rdp.location && !rdp.printer && !rdp.camera && !rdp.smart_card && !rdp.webauthn);
    assert!(rdp.camera_devices.is_empty() && rdp.printer_queues.is_empty());
    assert!(
        rdp.serial_ports.is_empty() && rdp.parallel_ports.is_empty() && rdp.usb_devices.is_empty()
    );
    assert!(!rdp.persistent_bitmap_cache);
    assert_eq!(rdp.gateway.as_deref(), Some("gateway.example"));
}

#[test]
fn redis_restores_the_wireguard_route_separately_from_its_login() {
    use crate::config::{CredentialRef, Secret};
    let (_a, pa) = machine();
    let (_b, pb) = machine();
    let (va, vb) = (TestVault::default(), TestVault::default());
    let login = CredentialRef::new();
    let gateway = CredentialRef::new();
    va.set(login, &Secret::new("redis-value".into())).unwrap();
    va.set(gateway, &Secret::new("gateway-value".into()))
        .unwrap();
    let profile = Profile::redis(
        "Cache",
        toml::from_str(&format!(
            "credential = '{}'\n[vpn]\nendpoint = 'vpn.test:51820'\ncredential = '{}'",
            login.0, gateway.0
        ))
        .unwrap(),
    );
    let id = profile.id;
    let mut config = AppConfig::default();
    config.profiles.push(profile);
    let portable = capture(&config, &pa);
    let data = serde_json::to_string(&portable).unwrap();
    assert!(data.contains("vpn.test:51820"));
    for reference in [login, gateway] {
        assert!(!data.contains(&reference.0.to_string()));
    }
    let remote = Snapshot::capture(&config, &pa, &va, true, false).unwrap();
    let restored = remote
        .restore(&AppConfig::default(), &pb, &vb, true, false)
        .unwrap();
    let profile = restored.profiles.iter().find(|p| p.id == id).unwrap();
    for (role, expected) in [
        (Role::Login, "redis-value"),
        (Role::Gateway, "gateway-value"),
    ] {
        assert_eq!(
            vb.get(role.reference(profile).unwrap()).unwrap().expose(),
            expected
        );
    }
}

fn shared_gateway(name: &str, endpoint: &str, vault: &TestVault) -> crate::config::VpnProfile {
    use crate::config::{CredentialRef, Secret, VpnGateway, VpnProfile, WireGuardGateway};
    let credential = CredentialRef::new();
    vault
        .set(credential, &Secret::new(format!("secret-{name}")))
        .unwrap();
    VpnProfile {
        id: Uuid::new_v4(),
        name: name.into(),
        gateway: VpnGateway::WireGuard(WireGuardGateway {
            endpoint: endpoint.into(),
            credential: Some(credential),
        }),
    }
}

fn proxy_config(shared: bool, vault: &TestVault) -> (AppConfig, Uuid) {
    use crate::config::{ProxyGateway, ProxyProtocol, Secret, VpnGateway};

    let proxy = CredentialRef::new();
    let login = CredentialRef::new();
    vault
        .set(proxy, &Secret::new("proxy-secret".into()))
        .unwrap();
    vault.set(login, &Secret::new("ssh-secret".into())).unwrap();
    let gateway = VpnGateway::Proxy(ProxyGateway {
        protocol: ProxyProtocol::Https,
        endpoint: "proxy.test:443".into(),
        username: "alice".into(),
        credential: Some(proxy),
    });
    let mut config = AppConfig::default();
    let mut profile = ssh();
    profile.connection.set_credential(Some(login));
    let id = if shared {
        let id = Uuid::new_v4();
        profile.vpn_profile = Some(id);
        config.vpn_gateways.push(VpnProfile {
            id,
            name: "office".into(),
            gateway,
        });
        id
    } else {
        *profile.connection.vpn_slot().unwrap() = Some(gateway);
        profile.id
    };
    config.profiles.push(profile);
    config.resolve_vpn_profiles().unwrap();
    (config, id)
}

#[test]
fn proxy_sync_never_assigns_a_password_to_an_anonymous_route() {
    use crate::config::{ProxyGateway, VpnGateway};

    fn proxy(config: &mut AppConfig) -> &mut ProxyGateway {
        let gateway = if let Some(entry) = config.vpn_gateways.first_mut() {
            &mut entry.gateway
        } else {
            config.profiles[1].connection.vpn_gateway_mut().unwrap()
        };
        let VpnGateway::Proxy(gateway) = gateway else {
            panic!()
        };
        gateway
    }

    let (_dir, paths) = machine();
    let vault = TestVault::default();
    for shared in [false, true] {
        let (mut config, id) = proxy_config(shared, &vault);
        proxy(&mut config).username.clear();
        assert!(Snapshot::capture(&config, &paths, &vault, true, false).is_err());
        proxy(&mut config).credential = None;
        config.resolve_vpn_profiles().unwrap();
        let saved = Snapshot::capture(&config, &paths, &vault, true, false).unwrap();
        assert!(saved.data.binding(id, Role::Gateway).is_none());
        let credentials = saved.data.credentials.unwrap();
        assert_eq!(credentials.len(), 1);
        assert_eq!(credentials.values().next().unwrap().value.0, "ssh-secret");
    }
}

#[test]
fn proxy_sync_binds_both_passwords_to_the_protocol_endpoint_and_account() {
    let (_dir, paths) = machine();
    let vault = TestVault::default();
    for shared in [false, true] {
        let (config, id) = proxy_config(shared, &vault);
        let saved = Snapshot::capture(&config, &paths, &vault, true, false).unwrap();
        assert_eq!(saved.data.credentials.as_ref().unwrap().len(), 2);
        let (_target, dest) = machine();
        let local = TestVault::default();
        let restored = saved
            .restore(&AppConfig::default(), &dest, &local, true, false)
            .unwrap();
        assert!(Snapshot::capture(&restored, &dest, &local, true, false).unwrap() == saved);
        let stored = std::fs::read_to_string(dest.config.join("config.toml")).unwrap();
        assert!(!stored.contains("-secret"));
        assert_eq!(stored.matches("proxy.test:443").count(), 1);
        for (key, value) in [
            ("protocol", "http"),
            ("endpoint", "other.test:443"),
            ("username", "bob"),
            ("username", ""),
        ] {
            let mut changed = capture(&config, &paths);
            let proxy = if shared {
                &mut changed.data.vpn_gateways.get_mut(&id).unwrap().value["gateway"]
            } else {
                &mut changed.data.profiles.get_mut(&id).unwrap().value["connection"]["options"]["vpn"]
            };
            proxy[key] = value.into();
            let merged = Snapshot::merge(Some(&saved), &saved, &changed, None).unwrap();
            merged.validate_for(&config).unwrap();
            assert!(merged.data.credentials.unwrap().is_empty());
        }
    }
}

#[test]
fn proxy_protocol_changes_conflict_with_concurrent_endpoint_edits() {
    let (_dir, paths) = machine();
    let (config, id) = proxy_config(true, &TestVault::default());
    let base = capture(&config, &paths);
    let mut local = base.clone();
    local.data.vpn_gateways.get_mut(&id).unwrap().value["gateway"]["protocol"] = "http".into();
    let mut remote = base.clone();
    remote.data.vpn_gateways.get_mut(&id).unwrap().value["gateway"]["endpoint"] =
        "other.test:443".into();
    assert!(Snapshot::merge(Some(&base), &local, &remote, None).is_err());
    let chosen = Snapshot::merge(Some(&base), &local, &remote, Some(Side::Remote)).unwrap();
    assert!(chosen == remote);
}

#[test]
fn shared_vpn_sync_preserves_unused_gateways_and_stores_each_secret_once() {
    let (_a, pa) = machine();
    let (_b, pb) = machine();
    let (va, vb) = (TestVault::default(), TestVault::default());
    let mut config = AppConfig::default();
    let shared = shared_gateway("office", "vpn.example:51820", &va);
    let id = shared.id;
    config.vpn_gateways = vec![
        shared,
        shared_gateway("backup", "backup.example:51820", &va),
    ];
    for name in ["build", "deploy"] {
        let mut profile = ssh();
        profile.name = name.into();
        profile.vpn_profile = Some(id);
        config.profiles.push(profile);
    }
    config.resolve_vpn_profiles().unwrap();
    let portable = capture(&config, &pa);
    let data = serde_json::to_string(&portable).unwrap();
    assert_eq!(data.matches("vpn.example:51820").count(), 1);
    assert!(data.contains("backup.example:51820"));
    assert!(!data.contains("secret-"));
    for reference in config.credential_references() {
        assert!(!data.contains(&reference.0.to_string()));
    }
    let remote = Snapshot::capture(&config, &pa, &va, true, false).unwrap();
    let serialized = serde_json::to_string(&remote).unwrap();
    assert_eq!(serialized.matches("secret-office").count(), 1);
    let restored = remote
        .restore(&AppConfig::default(), &pb, &vb, true, false)
        .unwrap();
    assert_eq!(restored.vpn_gateways.len(), 2);
    assert_eq!(vb.0.borrow().len(), 2);
    let shared = &restored.vpn_gateways[0];
    assert_eq!(shared.id, id);
    assert_eq!(
        vb.get(shared.gateway.credential().unwrap())
            .unwrap()
            .expose(),
        "secret-office"
    );
    for profile in &restored.profiles[1..] {
        assert_eq!(profile.vpn_profile, Some(id));
        assert_eq!(profile.connection.vpn_gateway(), Some(&shared.gateway));
    }
    assert!(Snapshot::capture(&restored, &pb, &vb, true, false).unwrap() == remote);

    let mut without_backup = config.clone();
    without_backup.vpn_gateways.pop();
    let change = Snapshot::capture(&without_backup, &pa, &va, true, false).unwrap();
    assert!(!change.same_for_restore(&remote, false, false));
    let remaining = change.restore(&restored, &pb, &vb, true, false).unwrap();
    assert_eq!(remaining.vpn_gateways.len(), 1);
    assert_eq!(vb.0.borrow().len(), 1);
    assert_eq!(remaining.vpn_gateways[0].gateway, shared.gateway);
}

#[test]
fn shared_vpn_sync_rejects_unresolved_routes_and_device_local_references() {
    let (_dir, paths) = machine();
    let vault = TestVault::default();
    let mut config = AppConfig::default();
    let gateway = shared_gateway("office", "vpn.example:51820", &vault);
    let id = gateway.id;
    let mut route = ssh();
    route.vpn_profile = Some(id);
    config.vpn_gateways.push(gateway);
    config.profiles.push(route);
    assert!(Snapshot::capture(&config, &paths, &vault, true, false).is_err());
    config.resolve_vpn_profiles().unwrap();
    let mut portable = capture(&config, &paths);
    let mut broken = portable.clone();
    broken.data.vpn_gateways.clear();
    assert!(broken.validate_for(&AppConfig::default()).is_err());
    portable.data.vpn_gateways.get_mut(&id).unwrap().value["gateway"]["credential"] =
        serde_json::to_value(config.vpn_gateways[0].gateway.credential()).unwrap();
    assert!(portable.validate_for(&AppConfig::default()).is_err());
}

#[test]
fn shared_vpn_sync_revalidates_credentials_for_direct_and_ssh_routes() {
    use crate::config::{CredentialRef, Secret, SqlConfig};
    let (_a, pa) = machine();
    let (_b, pb) = machine();
    let vault = TestVault::default();
    let mut config = AppConfig::default();
    let gateway = shared_gateway("office", "vpn.example:51820", &vault);
    let mut route = ssh();
    route.vpn_profile = Some(gateway.id);
    config.vpn_gateways.push(gateway);
    let db = Profile::mysql(
        "db",
        SqlConfig {
            host: "db.example".into(),
            ssh_profile: Some(route.id),
            ..SqlConfig::mysql()
        },
    );
    for mut profile in [route, db] {
        let reference = CredentialRef::new();
        vault.set(reference, &Secret::new("login".into())).unwrap();
        profile.connection.set_credential(Some(reference));
        config.profiles.push(profile);
    }
    config.resolve_vpn_profiles().unwrap();
    let original = Snapshot::capture(&config, &pa, &vault, true, false).unwrap();
    assert_eq!(original.data.credentials.as_ref().unwrap().len(), 3);
    let mut renamed = config.clone();
    renamed.vpn_gateways[0].name = "Renamed".into();
    let rename = capture(&renamed, &pb);
    let saved = rename.restore(&config, &pa, &vault, false, false).unwrap();
    assert!(
        saved
            .credential_references()
            .eq(config.credential_references())
    );
    let mut changed = config.clone();
    changed.vpn_gateways[0].gateway =
        shared_gateway("replacement", "other.example:51820", &vault).gateway;
    changed.vpn_gateways[0].gateway.set_credential(None);
    changed.resolve_vpn_profiles().unwrap();
    let target = capture(&changed, &pb);
    let merged = Snapshot::merge(Some(&original), &original, &target, None).unwrap();
    assert!(merged.data.credentials.as_ref().unwrap().is_empty());
    let restored = merged.restore(&saved, &pb, &vault, false, false).unwrap();
    assert_eq!(restored.credential_references().count(), 0);
    let rebased = rebase_local_edits(&config, &changed, config.clone()).unwrap();
    assert_eq!(rebased.vpn_gateways, changed.vpn_gateways);
    assert_eq!(rebased.credential_references().count(), 0);
}

#[test]
fn rdp_gateway_and_desktop_restore_as_separate_secrets() {
    use crate::config::{CredentialRef, RdpConfig, RdpGatewayAccount, Secret};
    let (_a, pa) = machine();
    let (_b, pb) = machine();
    let (va, vb) = (TestVault::default(), TestVault::default());
    let mut config = AppConfig::default();
    let login = CredentialRef::new();
    let gateway = CredentialRef::new();
    va.set(login, &Secret::new("desktop-value".into())).unwrap();
    va.set(gateway, &Secret::new("gateway-value".into()))
        .unwrap();
    let profile = Profile::rdp(
        "office",
        RdpConfig {
            host: "desktop.example.org".into(),
            username: "desk".into(),
            credential: Some(login),
            gateway: Some("gateway.example.org".into()),
            gateway_account: Some(Box::new(RdpGatewayAccount {
                username: "gate".into(),
                credential: Some(gateway),
            })),
            ..Default::default()
        },
    );
    let id = profile.id;
    config.profiles.push(profile);
    let remote = Snapshot::capture(&config, &pa, &va, true, false).unwrap();
    let gateway_binding = remote.data.binding(id, Role::RdpGateway).unwrap();
    let mut edited = config.clone();
    let Connection::Rdp(rdp) = &mut edited
        .profiles
        .iter_mut()
        .find(|p| p.id == id)
        .unwrap()
        .connection
    else {
        panic!()
    };
    rdp.security.restricted_admin = true;
    let edited = Snapshot::capture(&edited, &pa, &va, true, false).unwrap();
    assert_eq!(
        edited.data.binding(id, Role::RdpGateway),
        Some(gateway_binding)
    );
    assert_ne!(
        edited.data.binding(id, Role::Login),
        remote.data.binding(id, Role::Login)
    );
    let b = AppConfig::default();
    let local = Snapshot::capture(&b, &pb, &vb, true, false).unwrap();
    let merged = Snapshot::merge(None, &local, &remote, None).unwrap();
    let restored = merged.restore(&b, &pb, &vb, true, false).unwrap();
    let connection = &restored
        .profiles
        .iter()
        .find(|p| p.id == id)
        .unwrap()
        .connection;
    assert_eq!(
        vb.get(connection.credential_ref().unwrap())
            .unwrap()
            .expose(),
        "desktop-value"
    );
    assert_eq!(
        vb.get(
            connection
                .rdp_gateway_account()
                .unwrap()
                .credential
                .unwrap()
        )
        .unwrap()
        .expose(),
        "gateway-value"
    );
}

#[test]
fn synced_card_profiles_require_local_consent_before_using_the_reader() {
    use crate::config::{RdpAuthentication, RdpConfig};
    let mut config = RdpConfig {
        host: "desktop.example.org".into(),
        username: "user@example.org".into(),
        smart_card: true,
        ..Default::default()
    };
    config.security.kdc = Some("tcp://dc.example.org".into());
    config.security.authentication = RdpAuthentication::SmartCard;
    config.security.card_certificate = Some("ad".repeat(32));
    let profile = Profile::rdp("Desktop", config);
    let portable = super::portable::portable_profile(&profile).unwrap();
    let Connection::Rdp(settings) = portable.connection else {
        panic!()
    };
    settings.validate().unwrap();
    assert!(settings.security.card_logon() && !settings.smart_card);
    assert!(!settings.can_save_password());
}
