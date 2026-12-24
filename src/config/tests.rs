use super::*;

#[test]
fn new_configs_sample_resources_on_demand_and_existing_configs_keep_their_preference() {
    let dir = private_directory();
    let path = dir.path().join("settings.toml");
    let fresh = AppConfig::load(&path).unwrap();
    assert!(!fresh.settings.status_bar_monitoring);
    fresh.save(&path).unwrap();
    assert!(
        !AppConfig::load(&path)
            .unwrap()
            .settings
            .status_bar_monitoring
    );

    for (settings, monitoring) in [
        ("", true),
        ("[settings]\nfont_size = 15", true),
        ("[settings]\nstatus_bar_monitoring = true", true),
        ("[settings]\nstatus_bar_monitoring = false", false),
    ] {
        write_private(
            &path,
            &format!("schema_version = {SCHEMA_VERSION}\n{settings}"),
        );
        let existing = AppConfig::load(&path).unwrap();
        assert_eq!(existing.settings.status_bar_monitoring, monitoring);
        existing.save(&path).unwrap();
        assert_eq!(
            AppConfig::load(&path)
                .unwrap()
                .settings
                .status_bar_monitoring,
            monitoring
        );
    }
}

#[test]
fn elasticsearch_profiles_preserve_authentication_and_ssh_routes_without_secrets() {
    let ssh = Profile::ssh(
        "Gateway",
        SshConfig {
            host: "gateway.example.invalid".into(),
            username: "operator".into(),
            ..Default::default()
        },
    );
    let reference = CredentialRef::new();
    let options = ElasticsearchConfig {
        endpoint: "https://elastic.internal.invalid:9200/".into(),
        auth: ElasticsearchAuth::ApiKey,
        credential: Some(reference),
        ssh_profile: Some(ssh.id),
        ..Default::default()
    };
    let config = AppConfig {
        profiles: vec![
            ssh.clone(),
            Profile::elasticsearch("Search", options.clone()),
        ],
        ..Default::default()
    };
    config.validate().unwrap();
    assert!(config.uses_ssh_profile(ssh.id));
    assert!(config.uses_credential(reference));
    let text = toml::to_string(&config).unwrap();
    assert!(text.contains("type = \"elasticsearch\""));
    let mut decoded: AppConfig = toml::from_str(&text).unwrap();
    decoded.validate().unwrap();
    assert_eq!(
        decoded.profiles[1].connection,
        Connection::Elasticsearch(options)
    );
    decoded.profiles.remove(0);
    assert!(decoded.validate().is_err());
    for field in ["password", "api_key", "secret"] {
        assert!(
            toml::from_str::<ElasticsearchConfig>(&format!(
                "{field} = 'never-store-a-secret-here'"
            ))
            .is_err()
        );
    }
}

#[test]
fn sql_profiles_preserve_engine_routes_and_credential_references() {
    let ssh = Profile::ssh(
        "Gateway",
        SshConfig {
            host: "gateway.example.invalid".into(),
            username: "operator".into(),
            ..SshConfig::default()
        },
    );
    let reference = CredentialRef::new();
    let mut mysql = SqlConfig::mysql();
    assert_eq!(mysql.port, 3306);
    assert!(mysql.database.is_empty());
    mysql.ssh_profile = Some(ssh.id);
    mysql.credential = Some(reference);
    mysql.tls = true;
    let postgres = SqlConfig::postgres();
    assert_eq!(
        (postgres.port, postgres.database.as_str()),
        (5432, "postgres")
    );
    let config = AppConfig {
        profiles: vec![
            ssh.clone(),
            Profile::mysql("MySQL", mysql.clone()),
            Profile::postgres("PostgreSQL", postgres.clone()),
        ],
        ..AppConfig::default()
    };
    config.validate().unwrap();
    assert!(config.uses_ssh_profile(ssh.id));
    assert!(config.uses_credential(reference));
    let encoded = toml::to_string(&config).unwrap();
    assert!(encoded.contains("type = \"mysql\""));
    assert!(encoded.contains("type = \"postgres\""));
    let decoded: AppConfig = toml::from_str(&encoded).unwrap();
    decoded.validate().unwrap();
    assert_eq!(decoded.profiles[1].connection, Connection::Mysql(mysql));
    assert_eq!(
        decoded.profiles[2].connection,
        Connection::Postgres(postgres)
    );
    let mut missing_gateway = decoded;
    missing_gateway.profiles.remove(0);
    assert!(missing_gateway.validate().is_err());
}

#[test]
fn desktop_and_telnet_routes_validate_gateway_references_and_preserve_old_configs() {
    let ssh = Profile::ssh(
        "Gateway",
        SshConfig {
            host: "gateway.invalid".into(),
            username: "operator".into(),
            ..Default::default()
        },
    );
    let local = Profile::local("Local", LocalConfig::default());
    let old_rdp: RdpConfig =
        toml::from_str("host = 'desktop.invalid'\nusername = 'operator'").unwrap();
    let old_telnet: TelnetConfig = toml::from_str("host = 'console.invalid'").unwrap();
    assert_eq!(old_rdp.ssh_profile, None);
    assert_eq!(old_telnet.ssh_profile, None);
    for profile in [
        Profile::rdp(
            "Desktop",
            RdpConfig {
                ssh_profile: Some(ssh.id),
                ..old_rdp
            },
        ),
        Profile::telnet(
            "Console",
            TelnetConfig {
                ssh_profile: Some(ssh.id),
                ..old_telnet
            },
        ),
    ] {
        let mut config = AppConfig {
            profiles: vec![ssh.clone(), local.clone(), profile.clone()],
            ..Default::default()
        };
        config.validate().unwrap();
        assert!(config.uses_ssh_profile(ssh.id));
        let encoded = toml::to_string(&config).unwrap();
        let decoded: AppConfig = toml::from_str(&encoded).unwrap();
        decoded.validate().unwrap();
        assert_eq!(decoded.profiles[2].connection, profile.connection);
        for invalid in [Uuid::nil(), Uuid::new_v4(), local.id, profile.id] {
            match &mut config.profiles[2].connection {
                Connection::Rdp(c) => c.ssh_profile = Some(invalid),
                Connection::Telnet(c) => c.ssh_profile = Some(invalid),
                _ => unreachable!(),
            }
            assert!(config.validate().is_err());
        }
        config.profiles[2] = profile;
        config.profiles.remove(0);
        assert!(config.validate().is_err());
    }
}

#[test]
fn telnet_profiles_round_trip_without_credentials() {
    let telnet: TelnetConfig = toml::from_str("host = 'console.example.invalid'").unwrap();
    assert_eq!(telnet.port, 23);
    assert_eq!(telnet.timeout_secs, 15);
    let profile = Profile::telnet("Console", telnet.clone());
    let profile_id = profile.id;
    let config = AppConfig {
        profiles: vec![profile],
        ..AppConfig::default()
    };
    config.validate().unwrap();
    let encoded = toml::to_string(&config).unwrap();
    assert!(encoded.contains("type = \"telnet\""));
    assert!(!encoded.contains("username"));
    assert!(!encoded.contains("password"));
    assert!(!encoded.contains("credential"));
    let decoded: AppConfig = toml::from_str(&encoded).unwrap();
    decoded.validate().unwrap();
    assert_eq!(decoded.profiles[0].id, profile_id);
    assert_eq!(decoded.profiles[0].connection, Connection::Telnet(telnet));
    assert!(!decoded.uses_credential(CredentialRef::new()));

    for field in ["username", "password", "credential"] {
        assert!(
            toml::from_str::<TelnetConfig>(&format!(
                "host = 'localhost'\n{field} = 'do-not-store-this'"
            ))
            .is_err()
        );
    }
}

#[test]
fn application_lock_defaults_off_for_existing_configuration() {
    let directory = private_directory();
    let path = directory.path().join("config.toml");
    write_private(&path, "schema_version = 1");
    let config = AppConfig::load(&path).unwrap();
    config.validate().unwrap();
    assert!(config.app_lock.password_hash.is_none());
    assert_eq!(config.app_lock.idle_minutes, 0);
}

#[test]
fn application_lock_validates_persisted_hash_and_idle_timeout_without_hashing() {
    let hash = "$argon2id$v=19$m=19456,t=2,p=1$MDEyMzQ1Njc4OWFiY2RlZg$AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
    let mut config = AppConfig {
        app_lock: AppLockConfig {
            password_hash: Some(hash.into()),
            idle_minutes: 15,
        },
        ..AppConfig::default()
    };
    config.validate().unwrap();
    let encoded = toml::to_string(&config).unwrap();
    let decoded: AppConfig = toml::from_str(&encoded).unwrap();
    decoded.validate().unwrap();
    assert_eq!(decoded.app_lock.password_hash.as_deref(), Some(hash));
    assert_eq!(decoded.app_lock.idle_minutes, 15);
    for idle_minutes in [0, 1440] {
        config.app_lock.idle_minutes = idle_minutes;
        config.validate().unwrap();
    }
    config.app_lock.idle_minutes = 1441;
    assert!(config.validate().is_err());
    config.app_lock.idle_minutes = 15;
    config.app_lock.password_hash = None;
    assert!(config.validate().is_err());
    config.app_lock.idle_minutes = 0;
    config.validate().unwrap();
    config.app_lock.password_hash = Some("invalid-hash-sentinel".into());
    let error = config.validate().unwrap_err();
    assert!(!error.to_string().contains("invalid-hash-sentinel"));
    assert!(!format!("{error:?}").contains("invalid-hash-sentinel"));
}

#[test]
fn rdp_profiles_round_trip_with_vault_references_and_normalized_certificate_pins() {
    let reference = CredentialRef(Uuid::from_u128(70));
    let settings = RdpConfig {
        username: "operator".into(),
        domain: Some("WORK".into()),
        credential: Some(reference),
        certificate_sha256: Some("ab".repeat(32)),
        ..RdpConfig::default()
    };
    let profile = Profile::rdp("Desktop", settings.clone());
    let profile_id = profile.id;
    let config = AppConfig {
        profiles: vec![profile],
        ..AppConfig::default()
    };
    config.validate().unwrap();
    let encoded = toml::to_string(&config).unwrap();
    assert!(encoded.contains("type = \"rdp\""));
    assert!(!encoded.contains("password"));
    assert!(!encoded.contains("secret"));
    let decoded: AppConfig = toml::from_str(&encoded).unwrap();
    decoded.validate().unwrap();
    assert_eq!(decoded.profiles[0].id, profile_id);
    assert_eq!(
        decoded.profiles[0].connection,
        Connection::Rdp(Box::new(settings))
    );
    assert!(decoded.uses_credential(reference));
    assert!(!decoded.uses_credential(CredentialRef(Uuid::from_u128(71))));

    let uppercase_pin = "AB".repeat(32);
    let parsed: RdpConfig = toml::from_str(&format!(
        "username = 'operator'\ncertificate_sha256 = '{uppercase_pin}'\n"
    ))
    .unwrap();
    assert_eq!(parsed.certificate_sha256, Some("ab".repeat(32)));
    let serialized = toml::to_string(&RdpConfig {
        certificate_sha256: Some(uppercase_pin),
        ..parsed
    })
    .unwrap();
    assert!(serialized.contains(&"ab".repeat(32)));
}

#[test]
fn rdp_plaintext_and_certificate_bypass_options_are_rejected_without_echoing_secrets() {
    let directory = private_directory();
    let path = directory.path().join("config.toml");
    for unsupported in ["password = 'rdp-secret-sentinel'", "skip_verify = true"] {
        let source = format!(
            r#"schema_version = 1
[[profiles]]
id = "00000000-0000-0000-0000-000000000001"
name = "Desktop"
[profiles.connection]
type = "rdp"
[profiles.connection.options]
username = "operator"
{unsupported}
"#
        );
        write_private(&path, &source);
        let error = AppConfig::load(&path).unwrap_err();
        assert!(!format!("{error} {error:?}").contains("rdp-secret-sentinel"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), source);
    }
}

#[test]
fn legacy_configuration_without_language_uses_system_default() {
    let directory = private_directory();
    let path = directory.path().join("config.toml");
    let source = "schema_version = 1\n[settings]\nfont_size = 15.0\n";
    write_private(&path, source);
    let config = AppConfig::load(&path).unwrap();
    assert_eq!(config.settings.language, crate::i18n::Language::System);
    assert_eq!(config.settings.font_size, 15.0);
    assert_eq!(std::fs::read_to_string(path).unwrap(), source);
}

#[test]
fn loading_language_does_not_rename_existing_profiles() {
    let directory = private_directory();
    let path = directory.path().join("config.toml");
    let mut config = AppConfig::default();
    config.profiles[0].name = "原有名称 My host".into();
    config.settings.language = crate::i18n::Language::English;
    config.save(&path).unwrap();
    let loaded = AppConfig::load(path).unwrap();
    assert_eq!(loaded.profiles[0].name, "原有名称 My host");
    assert_eq!(loaded.profiles[0].id, config.profiles[0].id);
}

// Public-only fixtures: ssh-key upstream examples and an encoded Edwards base point.
const ED25519_A: &str =
    "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAILM+rvN+ot98qgEN796jTiQfZfG1KaT0PtFDJ/XFSqti";
const ED25519_B: &str =
    "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIFhmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZm";
const RSA_PUBLIC: &str = "ssh-rsa AAAAB3NzaC1yc2EAAAADAQABAAABgQCmjkeMm8k3JkNrf16eb5pG4bc77B6Mt3VN4saltsRV8vASpyWa/PlBgdaeldOaNJ5NK0gqU3KyiUNzHbdcc8572e7IUBDJS/rlaWARiSL4aos2VbNX0k56Z5zYp9m/bq5m9/mlb+PQkNBjIhimgpYNiq2TwBiYeA6tLb79cPtHA0cX5BLk/a5oUpLsiR4kI/f+Q98vVDKasKXXVh5YLkLobrruDB6er2A9fOcIUF0O4JCRLh/Dc161gE3fQrYTMQenbppZzfxrZfQ8YwLPvKjnqm+XRX+pbTtaJuj0EgTSzUK+EZxoSw8CNwiZpxrjwecTMVQ8w/srQmh4ABGuTqk0wP8HcI7hg+fpBv7kiejh5X/Oehxt+Puu85u9GVXb1a0av/vhJvUCBcuISvCA/z1wVJ0xdLhb1/ZiTDdTzyNbZQ0OQijzK+e1SlkNhp+3eGVZu3pNZvnTppwIXv3wg6kV1HodkWGgh1ayY7Buc52Z8okDYqvJat5CzOj5OaQNr/k=";

#[test]
fn round_trip_preserves_ids_and_never_serializes_secrets() {
    let mut config = AppConfig::default();
    let group = Group::new("生产环境");
    config.profiles[0].group = Some(group.id);
    config.groups.push(group);
    config.profiles.push(Profile::ssh(
        "same name",
        SshConfig {
            host: "example.invalid".into(),
            username: "test".into(),
            auth: AuthMethod::Password {
                credential: Some(CredentialRef::new()),
            },
            ..SshConfig::default()
        },
    ));
    let directory = private_directory();
    let path = directory.path().join("config.toml");
    config.save(&path).unwrap();
    let loaded = AppConfig::load(&path).unwrap();
    assert_eq!(loaded.profiles[0].id, config.profiles[0].id);
    assert_eq!(loaded.profiles[1].id, config.profiles[1].id);
    assert_ne!(loaded.profiles[0].id, loaded.profiles[1].id);
    assert_eq!(loaded.profiles[0].group, config.profiles[0].group);
    assert_eq!(loaded.settings.history_lines, 50_000);
    let source = std::fs::read_to_string(path).unwrap();
    assert!(source.contains("credential ="));
    assert!(!source.contains("secret ="));
}

#[test]
fn future_or_malformed_files_are_not_overwritten() {
    let directory = private_directory();
    let path = directory.path().join("config.toml");
    for source in [
        "schema_version = 999",
        "not valid toml = [",
        "schema_version = 1\npassword = 'must-not-be-accepted'",
    ] {
        write_private(&path, source);
        assert!(AppConfig::load(&path).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), source);
    }
}

#[test]
fn parse_errors_never_retain_sensitive_source() {
    let directory = private_directory();
    let path = directory.path().join("config.toml");
    for source in [
        "schema_version = 1\npassword = 'do-not-echo-secret'",
        "schema_version = 'do-not-echo-secret'\n",
        "password = ['do-not-echo-secret'",
    ] {
        write_private(&path, source);
        let error = AppConfig::load(&path).unwrap_err();
        assert!(!format!("{error} {error:?}").contains("do-not-echo-secret"));
        assert!(!error.was_committed());
    }
    assert!(ConfigError::CommitUncertain(std::io::Error::other("test")).was_committed());
}

#[test]
fn unknown_settings_are_distinct_from_syntax_errors_without_retaining_keys() {
    let directory = private_directory();
    let path = directory.path().join("config.toml");
    for source in [
        "schema_version = 1\n'do-not-echo-secret' = true\n",
        "schema_version = 1\n[settings]\napp_theme = 'do-not-echo-secret'\n",
    ] {
        write_private(&path, source);
        let error = AppConfig::load(&path).unwrap_err();
        assert!(matches!(error, ConfigError::UnsupportedData { .. }));
        assert!(!format!("{error} {error:?}").contains("do-not-echo-secret"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), source);
    }
    write_private(&path, "not valid toml = [");
    assert!(matches!(
        AppConfig::load(&path),
        Err(ConfigError::Decode { .. })
    ));
}

#[test]
fn previous_schema_loads_without_rewriting_and_next_save_advertises_new_format() {
    let directory = private_directory();
    let path = directory.path().join("config.toml");
    let source = "schema_version = 1\n[settings]\nfont_size = 17.0\n";
    write_private(&path, source);
    let config = AppConfig::load(&path).unwrap();
    assert_eq!(config.schema_version, SCHEMA_VERSION);
    assert_eq!(config.settings.font_size, 17.0);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), source);
    config.save(&path).unwrap();
    let written: toml::Value = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(
        written["schema_version"].as_integer(),
        Some(i64::from(SCHEMA_VERSION))
    );
    assert!(written["schema_version"].as_integer().unwrap() > 1);
}

#[test]
fn stale_host_management_confirmation_cannot_remove_new_trust() {
    let directory = private_directory();
    let path = directory.path().join("known-hosts.toml");
    KnownHosts::trust_and_save(&path, "example.invalid", 22, "ssh-ed25519", ED25519_A).unwrap();
    let original = KnownHosts::load(&path).unwrap().entries()[0].keys.clone();
    let mut changed = KnownHosts::load(&path).unwrap();
    changed
        .trust_explicit("example.invalid", 22, "ssh-ed25519", ED25519_B)
        .unwrap();
    changed.save(&path).unwrap();
    assert!(
        KnownHosts::remove_if_unchanged_and_save(&path, "example.invalid", 22, &original).is_err()
    );
    let current = KnownHosts::load(&path).unwrap().entries()[0].keys.clone();
    assert_eq!(current[0].public_key, ED25519_B);
    assert!(
        KnownHosts::remove_if_unchanged_and_save(&path, "example.invalid", 22, &current).unwrap()
    );
}

#[test]
fn reviewed_host_key_changes_require_the_same_record_and_preserve_other_keys() {
    let directory = private_directory();
    let path = directory.path().join("hosts.toml");
    let host = "example.invalid";
    let ed = |public_key: &str| HostKey {
        algorithm: "ssh-ed25519".into(),
        public_key: public_key.into(),
    };
    let original = [ed(ED25519_A)];
    let replacement = ed(ED25519_B);
    let rsa = HostKey {
        algorithm: "ssh-rsa".into(),
        public_key: RSA_PUBLIC.into(),
    };
    KnownHosts::trust_and_save(&path, host, 2222, "ssh-ed25519", ED25519_A).unwrap();
    let approve = |keys: &[HostKey], candidate: &HostKey| {
        KnownHosts::replace_if_unchanged_and_save(&path, "EXAMPLE.invalid.", 22, keys, candidate)
            .unwrap()
    };
    assert!(approve(&[], &original[0]));
    assert!(approve(&[], &original[0]));
    assert!(!approve(&[], &replacement));
    assert!(approve(&original, &rsa));
    assert!(!approve(&original, &replacement));
    let reloaded = KnownHosts::load(&path).unwrap();
    let reviewed = reloaded
        .entries()
        .iter()
        .find(|record| record.port == 22)
        .unwrap()
        .keys
        .clone();
    assert_eq!(reviewed, [ed(ED25519_A), rsa.clone()]);
    assert!(approve(&reviewed, &replacement));
    assert!(approve(&reviewed, &replacement));

    let reloaded = KnownHosts::load(&path).unwrap();
    assert_eq!(
        reloaded.check(host, 22, "ssh-ed25519", ED25519_B),
        HostKeyStatus::Trusted
    );
    assert_eq!(
        reloaded.check(host, 22, "ssh-rsa", RSA_PUBLIC),
        HostKeyStatus::Trusted
    );
    assert_eq!(
        reloaded.check(host, 2222, "ssh-ed25519", ED25519_A),
        HostKeyStatus::Trusted
    );
    assert!(matches!(
        reloaded.check(host, 22, "ssh-ed25519", ED25519_A),
        HostKeyStatus::Changed { .. }
    ));

    KnownHosts::remove_and_save(&path, host, 22).unwrap();
    assert!(!approve(&reviewed, &replacement));
    assert_eq!(
        KnownHosts::load(&path)
            .unwrap()
            .check(host, 22, "ssh-ed25519", ED25519_B),
        HostKeyStatus::Unknown
    );
}

#[test]
fn migration_backs_up_valid_legacy_config() {
    let directory = private_directory();
    let path = directory.path().join("config.toml");
    let old = "profiles = []\ngroups = []\n[settings]\nfont_size = 17.0\n";
    write_private(&path, old);
    let loaded = AppConfig::load(&path).unwrap();
    assert_eq!(loaded.schema_version, SCHEMA_VERSION);
    assert_eq!(loaded.settings.font_size, 17.);
    assert_eq!(
        std::fs::read_to_string(directory.path().join("config.toml.v0.bak")).unwrap(),
        old
    );
    assert!(
        std::fs::read_to_string(path)
            .unwrap()
            .contains(&format!("schema_version = {SCHEMA_VERSION}"))
    );
}

#[test]
fn invalid_saves_leave_previous_configuration_intact() {
    let directory = private_directory();
    let path = directory.path().join("config.toml");
    let mut config = AppConfig::default();
    config.save(&path).unwrap();
    let previous = std::fs::read(&path).unwrap();
    config.settings.font_size = f32::NAN;
    assert!(config.save(&path).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), previous);
}

#[test]
fn validation_rejects_duplicate_ids_dangling_groups_and_bad_budgets() {
    let mut config = AppConfig::default();
    config.profiles.push(config.profiles[0].clone());
    assert!(config.validate().is_err());
    config.profiles.pop();
    config.profiles[0].group = Some(Uuid::new_v4());
    assert!(config.validate().is_err());
    config.profiles[0].group = None;
    config.settings.global_history_bytes = 100;
    assert!(config.validate().is_err());
}

#[test]
fn host_trust_checks_target_port_algorithm_and_full_key() {
    let mut hosts = KnownHosts::default();
    assert_eq!(
        hosts.check("EXAMPLE.invalid.", 22, "ssh-ed25519", ED25519_A),
        HostKeyStatus::Unknown
    );
    hosts
        .trust("EXAMPLE.invalid.", 22, "ssh-ed25519", ED25519_A)
        .unwrap();
    assert_eq!(
        hosts.check("example.invalid", 22, "ssh-ed25519", ED25519_A),
        HostKeyStatus::Trusted
    );
    assert_eq!(
        hosts.check("example.invalid", 2222, "ssh-ed25519", ED25519_A),
        HostKeyStatus::Unknown
    );
    assert!(matches!(
        hosts.check("example.invalid", 22, "ssh-ed25519", ED25519_B),
        HostKeyStatus::Changed { .. }
    ));
    assert!(
        hosts
            .trust("example.invalid", 22, "ssh-ed25519", ED25519_B)
            .is_err()
    );
    assert!(
        hosts
            .trust("example.invalid", 22, "ssh-rsa", RSA_PUBLIC)
            .is_err()
    );
    hosts
        .trust_explicit("example.invalid", 22, "ssh-rsa", RSA_PUBLIC)
        .unwrap();
    assert_eq!(
        hosts.check("example.invalid", 22, "ssh-ed25519", ED25519_A),
        HostKeyStatus::Trusted
    );
    assert_eq!(
        hosts.check("example.invalid", 22, "ssh-rsa", RSA_PUBLIC),
        HostKeyStatus::Trusted
    );
}

#[test]
fn corrupt_host_file_does_not_become_empty_trust() {
    let directory = private_directory();
    let path = directory.path().join("hosts.toml");
    write_private(&path, "broken trust file");
    assert!(KnownHosts::load(&path).is_err());
    assert!(
        KnownHosts::load(directory.path().join("missing"))
            .unwrap()
            .entries()
            .is_empty()
    );
}

#[test]
fn malformed_host_keys_and_algorithm_mismatches_preserve_original_file() {
    let directory = private_directory();
    let path = directory.path().join("hosts.toml");
    let mismatched_header = ED25519_A.replacen("ssh-ed25519", "ssh-rsa", 1);
    for (algorithm, key) in [
        ("ssh-ed25519", "ssh-ed25519 not-base64!"),
        ("ssh-ed25519", "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAAQ=="),
        ("ssh-rsa", ED25519_A),
        ("rsa-sha2-512", RSA_PUBLIC),
        ("ssh-ed25519", mismatched_header.as_str()),
    ] {
        let source = format!(
            "version = 1\n[[hosts]]\nhost = \"example.invalid\"\nport = 22\n[[hosts.keys]]\nalgorithm = {algorithm:?}\npublic_key = {key:?}\n"
        );
        write_private(&path, &source);
        assert!(KnownHosts::load(&path).is_err());
        assert!(
            KnownHosts::trust_and_save(&path, "another.invalid", 22, "ssh-ed25519", ED25519_A)
                .is_err()
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), source);
        let mut empty = KnownHosts::default();
        assert!(empty.trust("example.invalid", 22, algorithm, key).is_err());
        assert!(empty.entries().is_empty());
    }
}

#[test]
fn host_records_round_trip_and_normalize_ipv6() {
    let directory = private_directory();
    let path = directory.path().join("hosts.toml");
    let mut hosts = KnownHosts::default();
    hosts.trust("[::1]", 22, "ssh-ed25519", ED25519_A).unwrap();
    hosts.save(&path).unwrap();
    let mut loaded = KnownHosts::load(&path).unwrap();
    assert_eq!(
        loaded.check("0:0:0:0:0:0:0:1", 22, "ssh-ed25519", ED25519_A),
        HostKeyStatus::Trusted
    );
    assert!(loaded.remove("::1", 22).unwrap());
}

#[cfg(unix)]
#[test]
fn sensitive_files_are_private_and_unsafe_links_are_rejected() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let directory = private_directory();
    let path = directory.path().join("config.toml");
    AppConfig::default().save(&path).unwrap();
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let link = directory.path().join("link.toml");
    symlink(&path, &link).unwrap();
    assert!(AppConfig::load(&link).is_err());
    assert!(AppConfig::default().save(&link).is_err());
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666)).unwrap();
    assert!(AppConfig::load(&path).is_err());
}

#[test]
fn credential_reference_validation_never_contacts_backend() {
    let store = SystemCredentialStore::new();
    assert!(matches!(
        store.get(CredentialRef(Uuid::nil())),
        Err(credentials::CredentialError::InvalidReference)
    ));
    let secret = Secret::new("synthetic-only".into());
    assert!(store.set(CredentialRef(Uuid::nil()), &secret).is_err());
}

#[test]
fn instance_lock_excludes_second_writer_and_releases_on_drop() {
    let directory = private_directory();
    let first = ConfigLock::acquire(directory.path()).unwrap();
    assert!(matches!(
        ConfigLock::acquire(directory.path()),
        Err(ConfigError::AlreadyRunning)
    ));
    drop(first);
    assert!(ConfigLock::acquire(directory.path()).is_ok());
}

#[test]
fn concurrent_host_confirmations_do_not_overwrite_each_other() {
    let directory = private_directory();
    let path = directory.path().join("hosts.toml");
    std::thread::scope(|scope| {
        for index in 0..8 {
            let path = &path;
            scope.spawn(move || {
                KnownHosts::trust_and_save(
                    path,
                    &format!("host-{index}.invalid"),
                    22,
                    "ssh-ed25519",
                    ED25519_A,
                )
                .unwrap();
            });
        }
    });
    assert_eq!(KnownHosts::load(&path).unwrap().entries().len(), 8);
    assert!(
        KnownHosts::trust_and_save(&path, "host-1.invalid", 22, "ssh-ed25519", ED25519_B).is_err()
    );
    assert!(KnownHosts::remove_and_save(&path, "host-1.invalid", 22).unwrap());
    assert_eq!(KnownHosts::load(&path).unwrap().entries().len(), 7);
}

#[test]
fn fingerprint_uses_decoded_ssh_key_and_rejects_invalid_encoding() {
    let key = HostKey {
        algorithm: "ssh-ed25519".into(),
        public_key: ED25519_A.into(),
    };
    assert!(key.fingerprint().unwrap().starts_with("SHA256:"));
    let invalid = HostKey {
        public_key: "ssh-ed25519 not-base64!".into(),
        ..key.clone()
    };
    assert!(invalid.fingerprint().is_err());
    let mismatched = HostKey {
        algorithm: "ssh-rsa".into(),
        ..key
    };
    assert!(mismatched.fingerprint().is_err());
}

#[test]
fn unavailable_keyring_is_an_error_without_plaintext_fallback() {
    let directory = private_directory();
    // libtest names omit the crate prefix, while module_path! includes it.
    let (_, module) = module_path!().split_once("::").unwrap();
    let child_test = format!("{module}::unavailable_keyring_child");
    let result = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", "--format=pretty", "--color=never"])
        .arg(&child_test)
        .env(
            "DBUS_SESSION_BUS_ADDRESS",
            format!("unix:path={}/no-session-bus", directory.path().display()),
        )
        .env("RUSTTERM_TEST_NO_SECRET_SERVICE", "1")
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "credential child failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    let output = String::from_utf8_lossy(&result.stdout);
    let passed = format!("test {child_test} ... ok");
    assert!(
        output.lines().any(|line| line == passed),
        "credential child did not execute the requested test: {output}"
    );
    assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);
}

#[test]
#[ignore = "isolated subprocess with deliberately unavailable D-Bus; invoked by the parent test"]
fn unavailable_keyring_child() {
    assert_eq!(
        std::env::var("RUSTTERM_TEST_NO_SECRET_SERVICE").as_deref(),
        Ok("1")
    );
    let store = SystemCredentialStore::new();
    let reference = CredentialRef::new();
    let secret = Secret::new("synthetic-secret-service-failure-fixture".into());
    assert!(matches!(
        store.set(reference, &secret),
        Err(credentials::CredentialError::Unavailable)
    ));
    assert!(matches!(
        store.get(reference),
        Err(credentials::CredentialError::Unavailable)
    ));
}

fn private_directory() -> tempfile::TempDir {
    let directory = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    directory
}
fn write_private(path: &std::path::Path, text: &str) {
    std::fs::write(path, text).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
}

#[test]
fn redis_defaults_and_legacy_profiles_remain_compatible() {
    let redis: RedisConfig = toml::from_str("").unwrap();
    assert_eq!(redis, RedisConfig::default());
    assert_eq!(
        (
            redis.host.as_str(),
            redis.port,
            redis.database,
            redis.timeout_secs
        ),
        ("127.0.0.1", 6379, 0, 10)
    );
    assert!(!redis.tls);
    assert!(redis.username.is_none());
    assert!(redis.credential.is_none());
    redis.validate().unwrap();

    let legacy = r#"
schema_version = 1
[[profiles]]
id = "00000000-0000-0000-0000-000000000001"
name = "Existing shell"
[profiles.connection]
type = "local"
[profiles.connection.options]
shell = "/bin/sh"
args = ["-l"]
"#;
    let directory = private_directory();
    let path = directory.path().join("config.toml");
    write_private(&path, legacy);
    let loaded = AppConfig::load(&path).unwrap();
    loaded.validate().unwrap();
    assert_eq!(loaded.profiles.len(), 1);
    assert_eq!(loaded.profiles[0].name, "Existing shell");
    assert!(
        matches!(&loaded.profiles[0].connection, Connection::Local(local) if local.args == ["-l"])
    );
}

#[test]
fn redis_profile_round_trip_preserves_credential_references_without_password_fields() {
    let reference = CredentialRef(Uuid::from_u128(13));
    let redis = RedisConfig {
        host: "cache.example.invalid".into(),
        username: Some("reader".into()),
        credential: Some(reference),
        database: 2,
        tls: true,
        ..RedisConfig::default()
    };
    let profile = Profile::redis("Cache", redis.clone());
    let profile_id = profile.id;
    let config = AppConfig {
        profiles: vec![profile],
        ..AppConfig::default()
    };
    config.validate().unwrap();
    let encoded = toml::to_string(&config).unwrap();
    assert!(encoded.contains("type = \"redis\""));
    assert!(encoded.contains("credential ="));
    assert!(!encoded.contains("password"));
    assert!(!encoded.contains("secret"));
    let decoded: AppConfig = toml::from_str(&encoded).unwrap();
    decoded.validate().unwrap();
    assert_eq!(decoded.profiles[0].id, profile_id);
    assert_eq!(decoded.profiles[0].connection, Connection::Redis(redis));
    assert!(decoded.uses_credential(reference));
    assert!(!decoded.uses_credential(CredentialRef(Uuid::from_u128(14))));
}

#[test]
fn redis_plaintext_and_insecure_tls_options_are_rejected_without_echoing_the_source() {
    let directory = private_directory();
    let path = directory.path().join("config.toml");
    for unsupported in ["password = 'redis-secret-sentinel'", "tls_insecure = true"] {
        let source = format!(
            r#"schema_version = 1
[[profiles]]
id = "00000000-0000-0000-0000-000000000001"
name = "Cache"
[profiles.connection]
type = "redis"
[profiles.connection.options]
host = "127.0.0.1"
{unsupported}
"#
        );
        write_private(&path, &source);
        let error = AppConfig::load(&path).unwrap_err();
        assert!(!format!("{error} {error:?}").contains("redis-secret-sentinel"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), source);
    }
}

#[test]
fn redis_tunnels_reference_only_existing_ssh_profiles_and_preserve_ids() {
    let ssh = Profile::ssh(
        "Gateway",
        SshConfig {
            host: "gateway.example.invalid".into(),
            username: "operator".into(),
            ..SshConfig::default()
        },
    );
    let local = Profile::local("Shell", LocalConfig::default());
    let direct = Profile::redis("Direct", RedisConfig::default());
    let tunneled = Profile::redis(
        "Private cache",
        RedisConfig {
            ssh_profile: Some(ssh.id),
            ..RedisConfig::default()
        },
    );
    let mut config = AppConfig {
        profiles: vec![ssh.clone(), local.clone(), direct.clone(), tunneled.clone()],
        ..AppConfig::default()
    };
    config.validate().unwrap();
    assert!(config.uses_ssh_profile(ssh.id));
    assert!(!config.uses_ssh_profile(local.id));
    let encoded = toml::to_string(&config).unwrap();
    let decoded: AppConfig = toml::from_str(&encoded).unwrap();
    decoded.validate().unwrap();
    assert!(
        matches!(&decoded.profiles[3].connection, Connection::Redis(redis) if redis.ssh_profile == Some(ssh.id))
    );
    for invalid in [
        Uuid::nil(),
        Uuid::from_u128(999),
        local.id,
        direct.id,
        tunneled.id,
    ] {
        let Connection::Redis(redis) = &mut config.profiles[3].connection else {
            unreachable!()
        };
        redis.ssh_profile = Some(invalid);
        assert!(config.validate().is_err());
    }
    config.profiles.pop();
    assert!(!config.uses_ssh_profile(ssh.id));
}

#[test]
fn redis_without_a_tunnel_field_defaults_to_direct_connection() {
    let existing: RedisConfig =
        toml::from_str("host = '127.0.0.1'\nport = 6379\ndatabase = 2\ntls = true\n").unwrap();
    assert_eq!(existing.ssh_profile, None);
    assert_eq!(existing.database, 2);
    assert!(existing.tls);
    existing.validate().unwrap();
}

fn saved_tab(index: usize) -> SavedTab {
    SavedTab {
        title: format!("tab {index}"),
        pinned: false,
        zoomed: false,
        focused: index,
        layout: SavedLayout::Pane { index },
    }
}

fn saved_workspace(profile: Uuid, tabs: usize) -> WorkspaceSnapshot {
    WorkspaceSnapshot {
        foreground: None,
        windows: vec![SavedWindow {
            tabs: (0..tabs).map(saved_tab).collect(),
            ..Default::default()
        }],
        panes: vec![
            PanePosition {
                profile,
                ..Default::default()
            };
            tabs
        ],
    }
}

#[test]
fn pinned_tabs_and_collapsed_groups_round_trip_in_their_window() {
    let profile = Uuid::new_v4();
    let mut snapshot = saved_workspace(profile, 2);
    snapshot.windows[0].tabs[0].pinned = true;
    snapshot.windows[0].active = 1;
    snapshot.windows[0].collapsed_ssh_tab_groups.push(profile);
    snapshot.validate().unwrap();
    let restored: WorkspaceSnapshot = toml::from_str(&toml::to_string(&snapshot).unwrap()).unwrap();
    assert_eq!(restored, snapshot);
    snapshot.windows[0].collapsed_ssh_tab_groups.push(profile);
    assert!(snapshot.validate().is_err());
    snapshot.windows[0].collapsed_ssh_tab_groups = vec![Uuid::new_v4()];
    assert!(snapshot.validate().is_err());
}

#[test]
fn saved_collapsed_groups_are_scoped_to_windows_and_upgrade_the_main_window() {
    let profile = Uuid::new_v4();
    let other = Uuid::new_v4();
    let mut snapshot = saved_workspace(profile, 4);
    let tabs = snapshot.windows[0].tabs.split_off(2);
    snapshot.windows.push(SavedWindow {
        tabs,
        ..Default::default()
    });
    let legacy = format!(
        "collapsed_ssh_tab_groups = [\"{profile}\"]\n{}",
        toml::to_string(&snapshot).unwrap()
    );
    let decoded: WorkspaceSnapshot = toml::from_str(&legacy).unwrap();
    decoded.validate().unwrap();
    let mut value = serde_json::to_value(&decoded).unwrap();
    let groups = "collapsed_ssh_tab_groups";
    assert_eq!(value["windows"][0][groups], serde_json::json!([profile]));
    assert!(value.get(groups).is_none());
    assert!(value["windows"][1].get(groups).is_none());
    value["windows"][1][groups] = serde_json::json!([profile]);
    let mut shared: WorkspaceSnapshot = serde_json::from_value(value).unwrap();
    shared.validate().unwrap();
    for pane in &mut shared.panes[2..] {
        pane.profile = other;
    }
    assert!(shared.validate().is_err());
}

#[test]
fn old_or_stale_window_focus_does_not_discard_the_saved_layout() {
    let snapshot = saved_workspace(Uuid::new_v4(), 2);
    let legacy = toml::to_string(&snapshot).unwrap();
    assert!(!legacy.contains("zoomed"));
    assert!(!legacy.contains("foreground"));
    for source in [legacy.clone(), format!("foreground = 9\n{legacy}")] {
        let loaded: WorkspaceSnapshot = toml::from_str(&source).unwrap();
        loaded.validate().unwrap();
        assert_eq!(loaded, snapshot);
    }
}

#[test]
fn saved_windows_select_only_their_own_tabs_and_panes() {
    let mut snapshot = saved_workspace(Uuid::new_v4(), 2);
    let other = snapshot.windows[0].tabs.split_off(1);
    snapshot.windows.push(SavedWindow {
        tabs: other,
        ..Default::default()
    });
    snapshot.validate().unwrap();
    snapshot.windows[1].tabs[0].focused = 0;
    assert!(snapshot.validate().is_err());
    snapshot.windows[1].tabs[0].focused = 1;
    snapshot.windows[1].active = 1;
    assert!(snapshot.validate().is_err());
    snapshot.windows[1].active = 0;
    snapshot.windows.push(SavedWindow::default());
    assert!(snapshot.validate().is_err());
    snapshot.windows.rotate_right(1);
    snapshot.validate().unwrap();
    snapshot.windows[0].active = 1;
    assert!(snapshot.validate().is_err());
}

#[test]
fn workspace_preserves_and_validates_ssh_session_numbers() {
    let mut snapshot = saved_workspace(Uuid::new_v4(), 1);
    snapshot.panes[0].ssh_session = Some(SshSessionPosition { number: 3, last: 5 });
    snapshot.validate().unwrap();
    let decoded: WorkspaceSnapshot =
        toml::from_str(&toml::to_string_pretty(&snapshot).unwrap()).unwrap();
    assert_eq!(decoded, snapshot);
    for session in [
        SshSessionPosition { number: 0, last: 5 },
        SshSessionPosition { number: 3, last: 2 },
    ] {
        snapshot.panes[0].ssh_session = Some(session);
        assert!(snapshot.validate().is_err());
    }
}

#[test]
fn workspace_and_commands_round_trip_separately_and_reject_invalid_layout_references() {
    let profile = Profile::local("Local", LocalConfig::default());
    let mut state = WorkspaceState {
        snapshot: saved_workspace(profile.id, 1),
        ..Default::default()
    };
    let config = AppConfig {
        quick_commands: vec![QuickCommand {
            id: Uuid::new_v4(),
            name: "Inspect".into(),
            command: "pwd\nprintf '%s\\n' \"$PATH\"".into(),
        }],
        profiles: vec![profile],
        ..Default::default()
    };
    state.snapshot.panes[0].directory = Some("/project with spaces".into());
    config.validate().unwrap();
    let root = tempfile::tempdir().unwrap();
    let paths = AppPaths::discover(Some(root.path().join("config"))).unwrap();
    paths.save_config(&config).unwrap();
    let decoded = paths.load_config().unwrap();
    paths.save_workspace(&state).unwrap();
    assert_eq!(paths.load_workspace().0.snapshot, state.snapshot);
    assert_eq!(decoded.quick_commands, config.quick_commands);
    state.snapshot.windows[0].tabs[0].layout = SavedLayout::Split {
        vertical: false,
        ratio: 0.5,
        first: Box::new(SavedLayout::Pane { index: 0 }),
        second: Box::new(SavedLayout::Pane { index: 0 }),
    };
    assert!(paths.save_workspace(&state).is_err());
    state.snapshot.windows[0].tabs[0].layout = SavedLayout::Pane { index: 1 };
    assert!(paths.save_workspace(&state).is_err());
    paths.save_config(&config).unwrap();
}

#[test]
fn saved_commands_have_an_aggregate_storage_budget() {
    let mut config = AppConfig {
        quick_commands: (0..16)
            .map(|_| QuickCommand {
                id: Uuid::new_v4(),
                name: "Script".into(),
                command: "x".repeat(65_536 - 6),
            })
            .collect(),
        ..Default::default()
    };
    config.validate().unwrap();
    config.quick_commands[0].command.push('x');
    assert!(config.validate().is_err());
}

#[test]
fn rdp_view_preferences_round_trip_separately_from_connection_settings() {
    let mut config = AppConfig::default();
    let id = Uuid::new_v4();
    let view = RdpViewState {
        mode: RdpViewMode::Actual,
        pan: (32768, 65535),
        toolbar_pinned: true,
        toolbar_metrics: true,
    };
    config.rdp_views.insert(id, view);
    let encoded = toml::to_string(&config).unwrap();
    let decoded: AppConfig = toml::from_str(&encoded).unwrap();
    assert_eq!(decoded.rdp_views[&id], view);
    let older: AppConfig = toml::from_str("schema_version = 1").unwrap();
    assert!(older.rdp_views.is_empty());
}

#[test]
fn fullscreen_performance_readout_defaults_on_and_remembers_either_preference() {
    let old: RdpViewState = toml::from_str("toolbar_pinned = true").unwrap();
    assert!(old.toolbar_metrics && old.toolbar_pinned);
    assert!(RdpViewState::default().toolbar_metrics);
    for enabled in [false, true] {
        let saved = format!("toolbar_metrics = {enabled}");
        let view: RdpViewState = toml::from_str(&saved).unwrap();
        assert_eq!(view.toolbar_metrics, enabled);
        let encoded = toml::to_string(&view).unwrap();
        assert_eq!(toml::from_str::<RdpViewState>(&encoded).unwrap(), view);
    }
}

#[test]
fn recent_connections_move_reopened_profiles_to_the_front() {
    let first = Uuid::new_v4();
    let second = Uuid::new_v4();
    let mut recent = RecentConnections::default();
    assert!(recent.remember(first));
    assert!(!recent.remember(first));
    assert!(recent.remember(second));
    assert!(recent.remember(first));
    assert_eq!(recent.ids(), [first, second]);
    recent.forget(first);
    assert_eq!(recent.ids(), [second]);
}

#[test]
fn interaction_preferences_keep_legacy_defaults_and_round_trip() {
    let mut settings: Settings = toml::from_str("").unwrap();
    assert_eq!(settings.quick_open_order, QuickOpenOrder::RecentlyUsed);
    assert!(!settings.sftp_follow_directory);
    assert_eq!(
        settings.word_delimiters,
        crate::terminal::default_word_delimiters()
    );
    settings.quick_open_order = QuickOpenOrder::ConnectionList;
    settings.sftp_follow_directory = true;
    settings.word_delimiters = "-/；".into();
    let saved: Settings = toml::from_str(&toml::to_string(&settings).unwrap()).unwrap();
    saved.validate().unwrap();
    assert_eq!(saved.word_delimiters, "-/；");
    assert!(saved.sftp_follow_directory);
    assert_eq!(saved.quick_open_order, QuickOpenOrder::ConnectionList);
    settings.word_delimiters.clear();
    assert!(settings.validate().is_ok());
    settings.word_delimiters = "a\nb".into();
    assert!(settings.validate().is_err());
}

#[test]
fn vpn_profile_round_trips_without_credentials_in_plaintext() {
    let source = r#"
host = "server.example"
username = "target"
[vpn]
url = "https://vpn.example/engineering"
username = "vpn-user"
credential = "10000000-0000-4000-8000-000000000001"
"#;
    let ssh: SshConfig = toml::from_str(source).unwrap();
    let rdp: RdpConfig = toml::from_str(source).unwrap();
    ssh.validate().unwrap();
    rdp.validate().unwrap();
    for saved in [
        toml::to_string(&ssh).unwrap(),
        toml::to_string(&rdp).unwrap(),
    ] {
        assert!(saved.contains("https://vpn.example/engineering"));
        assert!(saved.contains("10000000-0000-4000-8000-000000000001"));
        assert!(!saved.contains("password ="));
    }
}

#[test]
fn vpn_gateway_changes_reset_target_identity_and_reject_ambiguous_routes() {
    let gateway = CstpGateway {
        url: "https://vpn.example.test/staff".into(),
        username: "staff".into(),
        credential: Some(CredentialRef::new()),
    };
    for url in [
        "http://vpn.example.test/",
        "https://user:pw@vpn.example.test/",
        "https://vpn.example.test/?ticket=a",
        "https://vpn.example.test/#secret",
        "https://vpn.example.test:0/",
        "https://vpn.example.test/\n",
    ] {
        assert!(
            CstpGateway {
                url: url.into(),
                ..gateway.clone()
            }
            .validate()
            .is_err()
        );
    }
    let ssh = SshConfig {
        vpn: Some(VpnGateway::AnyConnect(gateway.clone())),
        ..Default::default()
    };
    let rdp = RdpConfig {
        vpn: Some(VpnGateway::AnyConnect(gateway.clone())),
        username: "desktop".into(),
        ..Default::default()
    };
    for (new, keep_identity) in [
        (None, false),
        (
            Some(CstpGateway {
                url: "https://vpn.example.test/guest".into(),
                ..gateway.clone()
            }),
            false,
        ),
        (
            Some(CstpGateway {
                username: "guest".into(),
                ..gateway.clone()
            }),
            false,
        ),
        (
            Some(CstpGateway {
                credential: Some(CredentialRef::new()),
                ..gateway
            }),
            true,
        ),
    ] {
        assert_eq!(
            ssh.same_auth_identity(&SshConfig {
                vpn: new.clone().map(VpnGateway::AnyConnect),
                ..ssh.clone()
            }),
            keep_identity
        );
        assert_eq!(
            rdp.same_server(&RdpConfig {
                vpn: new.map(VpnGateway::AnyConnect),
                ..rdp.clone()
            }),
            keep_identity
        );
    }
    assert!(
        RdpConfig {
            ssh_profile: Some(Uuid::new_v4()),
            ..rdp
        }
        .validate()
        .is_err()
    );
}

#[test]
fn pve_api_connection_can_be_loaded_without_storing_an_api_secret() {
    let profile: Connection = toml::from_str(
        "type='pve'\n[options]\nendpoint='https://pve.example:8006'\ntoken_id='operator@pve!desktop'",
    )
    .unwrap();
    assert!(profile.credential_ref().is_none());
    let saved = toml::to_string(&profile).unwrap();
    assert!(saved.contains("operator@pve!desktop"));
    assert!(!saved.contains("secret"));
    for partial in [
        "token_id='operator@pve!desktop'",
        "endpoint='https://pve.example:8006'",
    ] {
        assert!(
            toml::from_str::<Connection>(&format!("type='pve'\n[options]\n{partial}")).is_err()
        );
    }
}

#[test]
fn pve_account_and_token_profiles_use_distinct_identities_and_reject_ambiguous_credentials() {
    let origin = "type='pve'\n[options]\nendpoint='https://pve.example:8006'\n";
    for identity in [
        "username='dev@example.org@pam'",
        "token_id='admin@pve!desk'",
    ] {
        let source = format!("{origin}{identity}");
        let Connection::Pve(config) = toml::from_str(&source).expect("valid PVE identity") else {
            panic!("expected PVE")
        };
        config.validate().unwrap();
        let stored = toml::to_string(&Connection::Pve(config.clone())).unwrap();
        let restored: Connection = toml::from_str(&stored).unwrap();
        assert_eq!(restored, Connection::Pve(config));
    }
    for invalid in [
        "",
        "username='admin@pam'\ntoken_id='admin@pam!desk'",
        "username='admin@pam'\npassword='plain'",
        "username='admin@pam'\nother='typo'",
    ] {
        assert!(toml::from_str::<Connection>(&format!("{origin}{invalid}")).is_err());
    }
}

#[test]
fn pve_certificate_fingerprints_survive_reopening_and_reject_malformed_values() {
    let profile = |pin: &str| {
        let source = format!(
            "endpoint='https://node:8006'\nusername='root@pam'\ncertificate_sha256='{pin}'"
        );
        toml::from_str::<PveConfig>(&source).expect("PVE certificate fingerprint")
    };
    let pin = "AB".repeat(32);
    let config = profile(&pin);
    config.validate().unwrap();
    assert!(
        toml::to_string(&config)
            .unwrap()
            .contains(&pin.to_ascii_lowercase())
    );
    assert!(profile("not-a-sha256-fingerprint").validate().is_err());
}

#[test]
fn pve_guest_links_survive_group_removal_and_are_detached_when_the_target_is_deleted() {
    let mut config = AppConfig::default();
    let group = Group::new("Guests");
    let mut guest = Profile::rdp(
        "Guest desktop",
        RdpConfig {
            username: "guest".into(),
            ..Default::default()
        },
    );
    let id = guest.id;
    guest.group = Some(group.id);
    config.groups.push(group.clone());
    let mut pve = PveConfig {
        auth: PveAuth::ApiToken("admin@pve!desktop".into()),
        ..Default::default()
    };
    pve.set_vm_connection(101, Some(id));
    pve.set_vm_connection(102, Some(id));
    config.profiles = vec![guest, Profile::pve("Cluster", pve)];
    config.remove_group(group.id);
    config.validate().unwrap();
    let guest = config.remove_profile(id).unwrap().unwrap();
    assert_eq!(guest.id, id);
    let Connection::Pve(pve) = &config.profiles[0].connection else {
        panic!("expected PVE")
    };
    assert_eq!(pve.vm_connection(101), None);
    assert_eq!(pve.vm_connection(102), None);
    config.validate().unwrap();
}

#[test]
fn pve_route_credentials_and_guest_links_round_trip_and_reject_dangling_references() {
    let gateway = Profile::ssh(
        "SSH gateway",
        SshConfig {
            host: "gateway.example".into(),
            username: "operator".into(),
            ..Default::default()
        },
    );
    let token = CredentialRef::new();
    let vpn_password = CredentialRef::new();
    let mut tunnelled = PveConfig {
        auth: PveAuth::ApiToken("operator@pve!desktop".into()),
        ssh_profile: Some(gateway.id),
        credential: Some(token),
        ..Default::default()
    };
    tunnelled.set_vm_connection(101, Some(gateway.id));
    let vpn = PveConfig {
        ssh_profile: None,
        vpn: Some(VpnGateway::AnyConnect(CstpGateway {
            url: "https://vpn.example".into(),
            username: "operator".into(),
            credential: Some(vpn_password),
        })),
        ..tunnelled.clone()
    };
    let mut config = AppConfig {
        profiles: vec![
            gateway.clone(),
            Profile::pve("Tunneled cluster", tunnelled),
            Profile::pve("VPN cluster", vpn),
        ],
        ..Default::default()
    };
    let dir = private_directory();
    let path = dir.path().join("profiles.toml");
    config.save(&path).unwrap();
    let restored = AppConfig::load(&path).unwrap();
    assert!(restored.uses_credential(token));
    assert!(restored.uses_credential(vpn_password));
    assert_eq!(
        restored.profiles[1].connection,
        config.profiles[1].connection
    );
    assert_eq!(
        restored.profiles[2].connection,
        config.profiles[2].connection
    );
    assert!(config.remove_profile(gateway.id).is_err());
    let cluster = config.profiles[2].id;
    let Connection::Pve(pve) = &mut config.profiles[1].connection else {
        panic!("expected PVE")
    };
    pve.set_vm_connection(101, Some(cluster));
    assert!(config.validate().is_err());
}

#[test]
fn managed_ssh_auth_marks_saved_profiles_as_newer_than_the_path_only_reader() {
    let dir = private_directory();
    let path = dir.path().join("config.toml");
    let mut config = AppConfig::default();
    config.profiles.push(Profile::ssh(
        "imported",
        SshConfig {
            host: "example.invalid".into(),
            username: "operator".into(),
            auth: AuthMethod::ManagedKey {
                id: Uuid::new_v4(),
                passphrase: None,
            },
            ..Default::default()
        },
    ));
    config.save(&path).unwrap();
    let source = std::fs::read_to_string(&path).unwrap();
    let saved: toml::Value = toml::from_str(&source).unwrap();
    assert!(saved["schema_version"].as_integer().unwrap() > 4);
    assert!(matches!(
        AppConfig::load(&path)
            .unwrap()
            .profiles
            .last()
            .unwrap()
            .connection,
        Connection::Ssh(SshConfig {
            auth: AuthMethod::ManagedKey { .. },
            ..
        })
    ));
}

#[test]
fn network_profiles_bind_the_session_and_vault_to_their_vpn_route() {
    let ssh = Profile::ssh(
        "Gateway",
        SshConfig {
            host: "gateway.test".into(),
            username: "operator".into(),
            ..Default::default()
        },
    );
    let reference = CredentialRef::new();
    for direct in [
        Connection::Telnet(TelnetConfig {
            host: "console.test".into(),
            ..Default::default()
        }),
        Connection::Redis(RedisConfig::default()),
        Connection::Elasticsearch(ElasticsearchConfig::default()),
        Connection::Mysql(SqlConfig::mysql()),
        Connection::Postgres(SqlConfig::postgres()),
        Connection::ClickHouse(SqlConfig::clickhouse()),
    ] {
        let options = toml::to_string(&direct).unwrap();
        assert!(!options.contains("vpn"));
        let text = format!(
            "{options}\n[options.vpn]\nendpoint = 'vpn.test:51820'\ncredential = '{}'\n",
            reference.0
        );
        let connection: Connection = toml::from_str(&text).unwrap();
        assert!(!direct.same_session_target(&connection));
        let mut app = AppConfig {
            profiles: vec![
                ssh.clone(),
                Profile {
                    vpn_profile: None,
                    id: Uuid::new_v4(),
                    name: "Internal".into(),
                    group: None,
                    connection: connection.clone(),
                },
            ],
            ..Default::default()
        };
        app.validate().unwrap();
        assert!(app.uses_credential(reference));
        let saved: AppConfig = toml::from_str(&toml::to_string(&app).unwrap()).unwrap();
        assert_eq!(saved.profiles[1].connection, connection);
        let conflicting = text.replace(
            "[options.vpn]",
            &format!("ssh_profile = '{}'\n[options.vpn]", ssh.id),
        );
        app.profiles[1].connection = toml::from_str(&conflicting).unwrap();
        assert!(app.validate().is_err());
        app.profiles[1].connection = toml::from_str(&text.replace(":51820", ":0")).unwrap();
        assert!(app.validate().is_err());
    }
}

#[test]
fn wireguard_profiles_round_trip_only_endpoint_and_gateway_vault_reference() {
    let id = CredentialRef::new();
    let text = format!(
        "type='rdp'\n[options]\nhost='desktop.test'\nusername='test'\n[options.vpn]\nendpoint='vpn.test:51820'\ncredential='{}'\n",
        id.0
    );
    let connection: Connection = toml::from_str(&text).unwrap();
    let profile = Profile::rdp(
        "Office",
        match connection {
            Connection::Rdp(rdp) => *rdp,
            _ => panic!("RDP profile expected"),
        },
    );
    assert_eq!(profile.credential_references().collect::<Vec<_>>(), [id]);
    let encoded = toml::to_string(&profile).unwrap();
    assert!(encoded.contains("vpn.test:51820"));
    assert_eq!(
        toml::from_str::<Profile>(&encoded).unwrap().connection,
        profile.connection
    );
    for extra in [
        "private_key='sensitive'",
        "url='https://vpn.test'",
        "username='operator'",
    ] {
        assert!(toml::from_str::<Connection>(&format!("{text}{extra}")).is_err());
    }
}

#[test]
fn named_vpn_is_stored_once_and_resolved_for_each_destination() {
    let dir = private_directory();
    let path = dir.path().join("settings.toml");
    let id = Uuid::new_v4();
    let vpn = VpnGateway::AnyConnect(CstpGateway {
        url: "https://vpn.example.invalid".into(),
        username: "employee".into(),
        credential: Some(CredentialRef::new()),
    });
    let profiles = ["one", "two"]
        .map(|host| {
            let mut profile = Profile::ssh(
                host,
                SshConfig {
                    host: host.into(),
                    username: "test".into(),
                    vpn: Some(vpn.clone()),
                    ..Default::default()
                },
            );
            profile.vpn_profile = Some(id);
            profile
        })
        .into();
    let config = AppConfig {
        profiles,
        vpn_gateways: vec![VpnProfile {
            id,
            name: "Office".into(),
            gateway: vpn.clone(),
        }],
        ..Default::default()
    };
    config.save(&path).unwrap();
    let loaded = AppConfig::load(&path).unwrap();
    for profile in &loaded.profiles {
        assert_eq!(profile.connection.vpn_gateway(), Some(&vpn));
    }
    loaded.save(&path).unwrap();
    let stored = std::fs::read_to_string(&path).unwrap();
    assert_eq!(stored.matches("https://vpn.example.invalid").count(), 1);
    assert_eq!(stored.matches("vpn_profile").count(), 2);
    let mut data: toml::Value = toml::from_str(&stored).unwrap();
    let mut ambiguous = data.clone();
    ambiguous["profiles"][0]["connection"]["options"]
        .as_table_mut()
        .unwrap()
        .insert("vpn".into(), toml::Value::try_from(&vpn).unwrap());
    write_private(&path, &toml::to_string(&ambiguous).unwrap());
    assert!(
        AppConfig::load(&path).is_err(),
        "a route cannot be both named and inline"
    );
    data.as_table_mut().unwrap().remove("vpn_gateways");
    write_private(&path, &toml::to_string(&data).unwrap());
    assert!(
        AppConfig::load(&path).is_err(),
        "missing route must not fall back to direct"
    );
}
