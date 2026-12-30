use super::super::{FocusRow, column, hint, parse_value};
use super::{ConnectionKind, ProfileForm};
use crate::app::ui;
use gpui::{AnyElement, App, Context, prelude::*};
use rustterm::i18n::messages as i18n_key;
use rustterm::{
    config::{Connection, Profile, SqlConfig, SqlEngine, Uuid},
    i18n::tr,
};

impl ProfileForm {
    pub(super) fn sql_config(
        &self,
        engine: SqlEngine,
        current_profiles: &[Profile],
        cx: &App,
    ) -> anyhow::Result<SqlConfig> {
        let get = |label| self.fields.get(label, cx);
        let (host, port) = self.host_and_port(cx)?;
        let mut config = SqlConfig {
            host,
            port,
            username: get(i18n_key::DATABASE_DATABASE_USERNAME),
            database: get(i18n_key::DATABASE_DATABASE_NAME),
            tls: self.database_tls,
            timeout_secs: parse_value(
                i18n_key::WORKSPACE_CONNECTION_TIMEOUT_SECONDS,
                &get(i18n_key::WORKSPACE_CONNECTION_TIMEOUT_SECONDS),
            )?,
            query_timeout_secs: parse_value(
                i18n_key::DATABASE_QUERY_TIMEOUT_SECONDS,
                &get(i18n_key::DATABASE_QUERY_TIMEOUT_SECONDS),
            )?,
            credential: None,
            ssh_profile: self.ssh_profile,
            vpn: self.vpn_config(current_profiles, cx)?,
        };
        preserve_sql_credential_reference(
            &mut config,
            engine,
            self.credential_source_id(),
            current_profiles,
        );
        config.validate()?;
        Ok(config)
    }

    pub(super) fn sql_body(&self, cx: &mut Context<Self>) -> AnyElement {
        column()
            .child(self.host_port(cx))
            .child(
                self.fields
                    .selected_rows(&[i18n_key::DATABASE_DATABASE_USERNAME]),
            )
            .child(self.credential_editor(cx))
            .child(
                self.fields
                    .selected_rows(&[i18n_key::DATABASE_DATABASE_NAME]),
            )
            .child(hint(if self.kind == ConnectionKind::Mysql {
                i18n_key::DATABASE_LEAVE_THE_DATABASE_NAME_BLANK_TO_CHOOSE_A_DATABASE_AFTER
            } else if self.kind == ConnectionKind::ClickHouse {
                i18n_key::DATABASE_CLICKHOUSE_CONNECTION_HINT
            } else {
                i18n_key::DATABASE_POSTGRESQL_OPENS_ONE_DATABASE_PER_CONNECTION_LEAVE_BLANK_TO_USE
            }))
            .child(self.tls_picker(cx))
            .when(self.database_tls, |body| {
                body.child(hint(
                    i18n_key::REDIS_TLS_VERIFIES_THE_SERVER_CERTIFICATE_AND_HOSTNAME,
                ))
            })
            .into_any_element()
    }

    pub(super) fn tls_picker(&self, cx: &mut Context<Self>) -> FocusRow {
        let id = "database-tls";
        let toggle = ui::toggle_row(
            id,
            tr(i18n_key::REDIS_USE_TLS),
            Option::<&str>::None,
            self.database_tls,
        )
        .border_b_0()
        .on_click(cx.listener(|this, _, _, cx| {
            this.database_tls = !this.database_tls;
            if this.kind == ConnectionKind::ClickHouse {
                let (old, port) = if this.database_tls {
                    ("8123", "8443")
                } else {
                    ("8443", "8123")
                };
                this.fields
                    .field(i18n_key::WORKSPACE_PORT)
                    .update(cx, |field, cx| {
                        if field.value() == old && field.submission_blocker().is_none() {
                            field.replace_value(port, cx);
                        }
                    });
            }
            cx.notify();
        }));
        FocusRow::new(id, toggle, self.scroll_handle())
    }
}

fn preserve_sql_credential_reference(
    current: &mut SqlConfig,
    engine: SqlEngine,
    profile_id: Option<Uuid>,
    profiles: &[Profile],
) {
    let previous = profile_id
        .and_then(|id| profiles.iter().find(|profile| profile.id == id))
        .and_then(|profile| match (&profile.connection, engine) {
            (Connection::Mysql(config), SqlEngine::Mysql)
            | (Connection::ClickHouse(config), SqlEngine::ClickHouse)
            | (Connection::Postgres(config), SqlEngine::Postgres) => Some(config),
            _ => None,
        });
    if let Some(previous) = previous
        && previous.same_auth_identity(current)
    {
        current.credential = previous.credential;
    }
}

#[cfg(test)]
mod tests {
    use super::preserve_sql_credential_reference;
    use rustterm::config::{CredentialRef, Profile, SqlConfig, SqlEngine, Uuid};

    #[test]
    fn sql_credentials_follow_latest_matching_engine_and_identity() {
        let reference = CredentialRef::new();
        let mut saved = SqlConfig::mysql();
        saved.credential = Some(reference);
        let profile = Profile::mysql("Database", saved.clone());
        let profiles = [profile.clone()];
        let mut draft = saved.clone();
        draft.credential = None;
        draft.timeout_secs = 25;
        draft.query_timeout_secs = 90;
        preserve_sql_credential_reference(
            &mut draft,
            SqlEngine::Mysql,
            Some(profile.id),
            &profiles,
        );
        assert_eq!(draft.credential, Some(reference));
        for field in 0..7 {
            let mut draft = saved.clone();
            draft.credential = None;
            let engine = if field == 6 {
                SqlEngine::Postgres
            } else {
                SqlEngine::Mysql
            };
            match field {
                0 => draft.host = "another.example.invalid".into(),
                1 => draft.port = 3307,
                2 => draft.username = "other".into(),
                3 => draft.database = "production".into(),
                4 => draft.tls = true,
                5 => draft.ssh_profile = Some(Uuid::new_v4()),
                _ => {}
            }
            preserve_sql_credential_reference(&mut draft, engine, Some(profile.id), &profiles);
            assert!(draft.credential.is_none());
        }
    }
}
