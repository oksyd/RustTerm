use super::connection_labels::target;
use crate::app::connection_kind::ConnectionKind;
use rustterm::config::{
    AuthMethod, Connection, ElasticsearchAuth, PveAuth, RedisConfig, RedisTopology,
};
use rustterm::i18n::{messages as key, tr};

#[derive(Debug, PartialEq, Eq)]
pub(super) struct CredentialField {
    pub label: &'static str,
    pub hint: Option<&'static str>,
    pub remember_label: &'static str,
    pub change_label: &'static str,
}

pub(super) fn credential(connection: &Connection) -> Option<CredentialField> {
    let password = |label| CredentialField {
        label,
        hint: None,
        remember_label: key::WORKSPACE_AUTH_REMEMBER_PASSWORD,
        change_label: key::WORKSPACE_AUTH_USE_OTHER_PASSWORD,
    };
    Some(match connection {
        Connection::Ssh(ssh) => match ssh.auth {
            AuthMethod::Password { .. } => password(key::WORKSPACE_PASSWORD),
            AuthMethod::PrivateKey { .. } | AuthMethod::ManagedKey { .. } => CredentialField {
                label: key::CONNECTIONS_PRIVATE_KEY_PASSPHRASE,
                hint: Some(key::CONNECTIONS_AUTH_UNENCRYPTED_KEY_HINT),
                remember_label: key::WORKSPACE_AUTH_REMEMBER_PASSPHRASE,
                change_label: key::WORKSPACE_AUTH_USE_OTHER_PASSPHRASE,
            },
            AuthMethod::Agent { .. }
            | AuthMethod::KeyboardInteractive
            | AuthMethod::UnboundPrivateKey => return None,
        },
        Connection::Elasticsearch(es) => match es.auth {
            ElasticsearchAuth::Basic => password(key::WORKSPACE_PASSWORD),
            ElasticsearchAuth::ApiKey => CredentialField {
                label: key::ES_ENCODED_API_KEY,
                hint: None,
                remember_label: key::WORKSPACE_AUTH_REMEMBER_API_KEY,
                change_label: key::WORKSPACE_AUTH_USE_OTHER_API_KEY,
            },
            ElasticsearchAuth::None => return None,
        },
        Connection::Pve(pve) => match &pve.auth {
            PveAuth::Password(_) => password(key::WORKSPACE_PASSWORD),
            PveAuth::ApiToken(_) => CredentialField {
                label: key::PVE_TOKEN_SECRET,
                hint: None,
                remember_label: key::WORKSPACE_AUTH_REMEMBER_API_KEY,
                change_label: key::WORKSPACE_AUTH_USE_OTHER_API_KEY,
            },
        },
        Connection::Redis(_) => password(key::REDIS_REDIS_PASSWORD),
        Connection::Rdp(c) if c.security.card_logon() => CredentialField {
            hint: Some(key::RDP_CARD_PIN_HELP),
            ..password(key::RDP_CARD_PIN)
        },
        Connection::Rdp(c) if !c.requires_password() => return None,
        Connection::Rdp(c) if !c.security.uses_nla() => password(key::RDP_GATEWAY_PASSWORD),
        Connection::Rdp(_) => password(key::RDP_RDP_PASSWORD),
        Connection::ClickHouse(_) | Connection::Mysql(_) | Connection::Postgres(_) => {
            password(key::DATABASE_DATABASE_PASSWORD)
        }
        Connection::Local(_) | Connection::Telnet(_) | Connection::Sqlite(_) => return None,
    })
}

pub(super) fn identity(connection: &Connection) -> String {
    let protocol = ConnectionKind::of(connection).label();
    let address = match connection {
        Connection::Pve(pve) => match pve.url() {
            Ok(endpoint) => endpoint.to_string(),
            Err(_) => return protocol.to_owned(),
        },
        Connection::Elasticsearch(es) => match es.url() {
            Ok(endpoint) => endpoint.to_string(),
            Err(_) => return protocol.to_owned(),
        },
        _ => target(connection),
    };
    let details = match connection {
        Connection::Ssh(ssh) => format!("{}@{address}", ssh.username),
        Connection::Rdp(rdp) => crate::app::route_labels::rdp_login(rdp, address),
        Connection::ClickHouse(sql) | Connection::Mysql(sql) | Connection::Postgres(sql) => {
            let account = format!("{}@{address}", sql.username);
            if sql.database.is_empty() {
                account
            } else {
                format!("{account} / {}", sql.database)
            }
        }
        Connection::Elasticsearch(es) if es.auth == ElasticsearchAuth::Basic => {
            format!("{} · {address}", es.username)
        }
        Connection::Pve(pve) => format!("{} · {address}", pve.auth.identity()),
        Connection::Redis(redis) => redis_identity(redis, &address),
        Connection::Elasticsearch(_)
        | Connection::Telnet(_)
        | Connection::Local(_)
        | Connection::Sqlite(_) => address,
    };
    format!("{protocol} · {details}")
}

fn redis_identity(redis: &RedisConfig, address: &str) -> String {
    fn account(user: Option<&str>, target: &str) -> String {
        match user {
            Some(user) => format!("{user}@{target}"),
            None => target.to_owned(),
        }
    }
    let db = tr(key::REDIS_DB);
    if redis.topology == RedisTopology::Sentinel
        && let Some(service) = &redis.sentinel_service
    {
        let data = account(redis.username.as_deref(), service);
        let sentinel = account(redis.sentinel_username.as_deref(), address);
        format!("{data} / {db} {} · Sentinel {sentinel}", redis.database)
    } else {
        let data = account(redis.username.as_deref(), address);
        format!("{data} / {db} {}", redis.database)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustterm::config::{
        AuthMethod, ElasticsearchAuth, ElasticsearchConfig, RdpConfig, RedisConfig, RedisTopology,
        SqlConfig, SshConfig, TelnetConfig,
    };

    #[test]
    fn field_labels_and_guidance_follow_the_authentication_method() {
        let ssh = |auth| {
            Connection::Ssh(SshConfig {
                auth,
                ..Default::default()
            })
        };
        let es = |auth| {
            Connection::Elasticsearch(ElasticsearchConfig {
                auth,
                ..Default::default()
            })
        };
        let password = CredentialField {
            label: key::WORKSPACE_PASSWORD,
            hint: None,
            remember_label: key::WORKSPACE_AUTH_REMEMBER_PASSWORD,
            change_label: key::WORKSPACE_AUTH_USE_OTHER_PASSWORD,
        };
        assert_eq!(
            credential(&ssh(AuthMethod::default())).as_ref(),
            Some(&password)
        );
        assert_eq!(
            credential(&es(ElasticsearchAuth::Basic)).as_ref(),
            Some(&password)
        );
        let private_key = credential(&ssh(AuthMethod::PrivateKey {
            path: "key".into(),
            passphrase: None,
        }))
        .unwrap();
        assert_eq!(private_key.label, key::CONNECTIONS_PRIVATE_KEY_PASSPHRASE);
        assert!(private_key.hint.is_some());
        assert_eq!(
            private_key.remember_label,
            key::WORKSPACE_AUTH_REMEMBER_PASSPHRASE
        );
        assert_eq!(
            private_key.change_label,
            key::WORKSPACE_AUTH_USE_OTHER_PASSPHRASE
        );
        let api_key = credential(&es(ElasticsearchAuth::ApiKey)).unwrap();
        assert_eq!(api_key.label, key::ES_ENCODED_API_KEY);
        assert_eq!(api_key.remember_label, key::WORKSPACE_AUTH_REMEMBER_API_KEY);
        assert_eq!(api_key.change_label, key::WORKSPACE_AUTH_USE_OTHER_API_KEY);
        for connection in [
            es(ElasticsearchAuth::None),
            ssh(AuthMethod::Agent { socket: None }),
            ssh(AuthMethod::KeyboardInteractive),
            Connection::Telnet(TelnetConfig::default()),
        ] {
            assert!(credential(&connection).is_none());
        }
    }

    #[test]
    fn proxmox_prompts_for_the_selected_identity_and_secret_kind() {
        let profile = |field: &str| {
            toml::from_str::<Connection>(&format!(
                "type='pve'\n[options]\nendpoint='https://cluster.example:8006'\n{field}"
            ))
            .unwrap()
        };
        let account = profile("username='operator@pam'");
        let field = credential(&account).unwrap();
        assert_eq!(field.label, key::WORKSPACE_PASSWORD);
        assert_eq!(field.remember_label, key::WORKSPACE_AUTH_REMEMBER_PASSWORD);
        assert_eq!(field.change_label, key::WORKSPACE_AUTH_USE_OTHER_PASSWORD);
        assert_eq!(
            identity(&account),
            "Proxmox VE · operator@pam · https://cluster.example:8006/"
        );
        let token = profile("token_id='operator@pam!desktop'");
        let field = credential(&token).unwrap();
        assert_eq!(field.label, key::PVE_TOKEN_SECRET);
        assert_eq!(field.remember_label, key::WORKSPACE_AUTH_REMEMBER_API_KEY);
        assert_eq!(
            identity(&token),
            "Proxmox VE · operator@pam!desktop · https://cluster.example:8006/"
        );
    }

    #[test]
    fn identities_keep_the_account_port_and_database_that_receive_credentials() {
        let desktop = Connection::Rdp(Box::new(RdpConfig {
            username: "reader".into(),
            domain: Some("EXAMPLE".into()),
            host: "2001:db8::1".into(),
            ..Default::default()
        }));
        assert_eq!(
            identity(&desktop),
            r"RDP · EXAMPLE\reader@[2001:db8::1]:3389"
        );
        let prompt = Connection::Rdp(Box::new(RdpConfig {
            host: "desktop.example".into(),
            domain: Some("EXAMPLE".into()),
            username: String::new(),
            ..Default::default()
        }));
        assert_eq!(identity(&prompt), "RDP · desktop.example:3389");
        let database = Connection::Postgres(SqlConfig {
            host: "db.example".into(),
            username: "reader".into(),
            database: "orders".into(),
            ..SqlConfig::postgres()
        });
        assert_eq!(
            identity(&database),
            "PostgreSQL · reader@db.example:5432 / orders"
        );
        let database = Connection::Mysql(SqlConfig::mysql());
        assert_eq!(identity(&database), "MySQL · root@127.0.0.1:3306");
        let basic = Connection::Elasticsearch(ElasticsearchConfig {
            endpoint: "https://search.example/cluster-a/".into(),
            username: "reader".into(),
            auth: ElasticsearchAuth::Basic,
            ..Default::default()
        });
        assert_eq!(
            identity(&basic),
            "Elasticsearch · reader · https://search.example/cluster-a/"
        );
    }

    #[test]
    fn rejected_endpoints_only_display_the_protocol_and_valid_api_keys_omit_unused_usernames() {
        for endpoint in [
            "https://url-user:secret@search.example/cluster?token=secret",
            "https://url-user:secret/part@search.example",
            "token-instead-of-a-url",
        ] {
            let connection = Connection::Elasticsearch(ElasticsearchConfig {
                endpoint: endpoint.into(),
                username: "reader".into(),
                auth: ElasticsearchAuth::Basic,
                ..Default::default()
            });
            assert_eq!(identity(&connection), "Elasticsearch");
        }
        let connection = Connection::Elasticsearch(ElasticsearchConfig {
            endpoint: "https://search.example/cluster".into(),
            username: "unused-basic-user".into(),
            auth: ElasticsearchAuth::ApiKey,
            ..Default::default()
        });
        assert_eq!(
            identity(&connection),
            "Elasticsearch · https://search.example/cluster/"
        );
    }

    #[test]
    fn redis_sentinel_distinguishes_the_service_account_from_the_sentinel_endpoint() {
        let sentinel = Connection::Redis(RedisConfig {
            host: "sentinel.example".into(),
            port: 26379,
            topology: RedisTopology::Sentinel,
            username: Some("data-reader".into()),
            database: 4,
            sentinel_username: Some("monitor".into()),
            sentinel_service: Some("orders".into()),
            ..Default::default()
        });
        let address = identity(&sentinel);
        assert!(address.contains("data-reader@orders"), "{address}");
        assert!(
            address.contains("monitor@sentinel.example:26379"),
            "{address}"
        );
        assert!(
            !address.contains("data-reader@sentinel.example"),
            "{address}"
        );
    }
}
