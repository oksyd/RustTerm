use super::{
    ProfileDraft, ProfileForm, ProfileKind, SshAuthentication, display_text, preserve_text,
    preserved_path,
};
use crate::app::forms::{field_error, parse_value};
use gpui::{Entity, px, size};
use rustterm::config::{ElasticsearchConfig, Profile, RedisConfig, RedisTopology};
use rustterm::i18n::messages as i18n_key;
use rustterm::{config::Uuid, i18n::tr};
use std::path::PathBuf;

fn database_form(
    app: &mut gpui::TestAppContext,
    kind: ProfileKind,
    profile: Option<Profile>,
) -> (Entity<ProfileForm>, &mut gpui::VisualTestContext) {
    app.add_window_view(|_, cx| {
        ProfileForm::new(profile, kind, vec![], vec![], None, Default::default(), cx)
    })
}

#[gpui::test]
fn redis_cluster_uses_zero_without_erasing_the_single_node_database(
    app: &mut gpui::TestAppContext,
) {
    let profile = Profile::redis(
        "cache",
        RedisConfig {
            database: 7,
            ..Default::default()
        },
    );
    let (form, cx) = database_form(app, ProfileKind::Redis, Some(profile));
    cx.simulate_resize(size(px(960.), px(700.)));
    form.update_in(cx, |form, _, cx| {
        form.fields
            .field(i18n_key::REDIS_SENTINEL_SERVICE_NAME)
            .update(cx, |input, cx| input.set_value("primary", cx));
    });
    cx.run_until_parked();
    for (choice, topology, database) in [
        (i18n_key::REDIS_CLUSTER, RedisTopology::Cluster, 0),
        (i18n_key::REDIS_SENTINEL, RedisTopology::Sentinel, 7),
        (i18n_key::REDIS_CLUSTER, RedisTopology::Cluster, 0),
        (i18n_key::REDIS_STANDALONE, RedisTopology::Standalone, 7),
    ] {
        let bounds = cx.debug_bounds(choice).expect("topology choice");
        cx.simulate_click(bounds.center(), Default::default());
        form.read_with(cx, |form, cx| {
            let config = form.redis_config(&[], cx).unwrap();
            assert_eq!(config.topology, topology);
            assert_eq!(config.database, database);
        });
    }
}

#[gpui::test]
fn elasticsearch_http_omits_the_ca_and_https_restores_the_draft(app: &mut gpui::TestAppContext) {
    let original = Profile::elasticsearch(
        "search",
        ElasticsearchConfig {
            endpoint: "https://example.invalid:9200".into(),
            ca_file: Some("node-ca.pem".into()),
            ..Default::default()
        },
    );
    let (form, cx) = database_form(app, ProfileKind::Elasticsearch, Some(original));
    for (url, tls) in [
        ("http://example.invalid:9200", false),
        ("HTTPS://example.invalid:9200", true),
    ] {
        form.update_in(cx, |form, window, cx| {
            form.select_page(false, window, cx);
            form.fields
                .field(i18n_key::ES_ENDPOINT)
                .update(cx, |input, cx| input.set_value(url, cx));
            form.select_page(true, window, cx);
            let config = form.elasticsearch_config(&[], cx).unwrap();
            assert_eq!(config.ca_file, tls.then(|| PathBuf::from("node-ca.pem")));
            assert_eq!(
                form.inputs(cx)
                    .contains(form.fields.field(i18n_key::ES_CA_FILE)),
                tls
            );
            form.focus(window, cx);
            let ca_error = field_error(i18n_key::ES_CA_FILE, i18n_key::ES_INVALID_CA);
            assert_eq!(form.reveal_validation_error(&ca_error, window, cx), tls);
            assert!(form.advanced);
            let first = if tls {
                i18n_key::ES_CA_FILE
            } else {
                i18n_key::WORKSPACE_CONNECTION_TIMEOUT_SECONDS
            };
            assert!(
                form.fields
                    .field(first)
                    .read(cx)
                    .focus_handle()
                    .is_focused(window)
            );
        });
    }
}

#[gpui::test]
fn sqlite_feedback_applies_only_to_the_selected_file(app: &mut gpui::TestAppContext) {
    let (form, cx) = database_form(app, ProfileKind::Sqlite, None);
    for error in [false, true] {
        form.update_in(cx, |form, _, cx| {
            if error {
                form.sqlite_error =
                    Some(i18n_key::DATABASE_CHOOSE_AN_ABSOLUTE_LOCAL_SQLITE_FILE_PATH.into());
            } else {
                form.sqlite_notice = Some(rustterm::msg!(
                    i18n_key::DATABASE_DATABASE_CREATED_CANCELLING_THIS_CONNECTION_DOES_NOT_DELETE_THE_FILE,
                    name = "first.db"
                ));
            }
            form.fields
                .field(i18n_key::COMMON_NAME)
                .update(cx, |input, cx| input.insert_text("name", cx));
        });
        cx.run_until_parked();
        form.update_in(cx, |form, _, cx| {
            assert!(form.sqlite_error.is_some() || form.sqlite_notice.is_some());
            form.fields
                .field(i18n_key::DATABASE_DATABASE_FILE)
                .update(cx, |input, cx| input.insert_text("other.db", cx));
        });
        cx.run_until_parked();
        form.read_with(cx, |form, _| {
            assert!(form.sqlite_error.is_none() && form.sqlite_notice.is_none());
        });
    }
}

#[test]
fn raw_drafts_detect_invalid_text_hidden_fields_and_empty_rows() {
    let initial = ProfileDraft {
        fields: vec!["22".into(), "/keys/old".into()],
        ..ProfileDraft::default()
    };
    let mut draft = initial.clone();
    draft.fields[0] = "invalid port".into();
    assert_ne!(draft, initial);
    draft = initial.clone();
    draft.fields[1] = "/keys/new".into();
    assert_ne!(draft, initial); // The key remains part of the draft in password mode.
    draft = initial.clone();
    draft.arguments.push(String::new());
    assert_ne!(draft, initial); // An empty argument is not an absent argument.
    draft.arguments.clear();
    assert_eq!(draft, initial);
    draft.environment.push((String::new(), String::new()));
    assert_ne!(draft, initial); // An incomplete row must still trigger draft protection.
    draft = initial.clone();
    draft.ssh_auth = SshAuthentication::PrivateKey;
    assert_ne!(draft, initial);
    draft = initial.clone();
    draft.shell_integration = !initial.shell_integration;
    assert_ne!(draft, initial);
    draft = initial.clone();
    draft.production_protection = true;
    assert_ne!(draft, initial);
    draft = initial.clone();
    draft.database_tls = true;
    assert_ne!(draft, initial);
    draft = initial.clone();
    draft.sqlite_read_only = true;
    assert_ne!(draft, initial);
    draft = initial.clone();
    draft.ssh_profile = Some(Uuid::from_u128(23));
    assert_ne!(draft, initial);
}

#[test]
fn imported_control_characters_are_not_rewritten_by_an_unrelated_edit() {
    let original = "line one\nline two\tvalue\u{1b}";
    let shown = display_text(original);
    assert_eq!(preserve_text(&shown, original), original);
    assert_eq!(preserve_text("replacement", original), "replacement");
    let path = PathBuf::from("/tmp/directory\nname");
    assert_eq!(
        preserved_path(&display_text(&path.display().to_string()), Some(&path)),
        path
    );
}

#[test]
fn malformed_numbers_name_the_field() {
    let error = parse_value::<u16>(i18n_key::WORKSPACE_PORT, "not-a-port").unwrap_err();
    assert_eq!(
        error.to_string(),
        rustterm::trf!(
            i18n_key::CONNECTIONS_INVALID_VALUE_FOR_FIELD,
            field = tr(i18n_key::WORKSPACE_PORT)
        )
    );
    assert!(parse_value::<u16>(i18n_key::WORKSPACE_PORT, "65536").is_err());
    assert_eq!(
        parse_value::<u16>(i18n_key::WORKSPACE_PORT, " 2222 ").unwrap(),
        2222
    );
}
