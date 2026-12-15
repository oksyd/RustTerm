use super::*;
#[test]
fn rdp_file_round_trips_unicode_ipv6_gateway_and_effects_without_secrets() {
    let file = "Full Address:s:[2001:db8::7]:3390\r\nusername:s:LAB\\用户\r\naudiomode:i:1\r\nvideoplaybackmode:i:1\r\nkeyboardhook:i:2\r\nadministrative session:i:1\r\nalternate shell:s:C:\\工具\\run.exe\r\nshell working directory:s:C:\\工具\r\ngatewayhostname:s:rdg.example.org:8443\r\ngatewayusagemethod:i:1\r\ndisable full window drag:i:1\r\nsession bpp:i:24\r\nscreen mode id:i:2\r\n";
    let mut c = RdpConfig::import_rdp(file.as_bytes()).unwrap();
    assert_eq!(
        (&*c.host, c.port, &*c.username, c.domain.as_deref()),
        ("2001:db8::7", 3390, "用户", Some("LAB"))
    );
    assert!(c.session.admin && !c.session.show_window_contents);
    assert_eq!(c.session.shortcuts, RdpShortcuts::Fullscreen);
    assert_eq!(c.audio_output, rustrdp::AudioOutput::Server);
    assert_eq!(c.gateway.as_deref(), Some("rdg.example.org:8443"));
    assert_eq!(c.session.alternate_shell, r"C:\工具\run.exe");
    c.credential = Some(CredentialRef::new());
    c.certificate_sha256 = Some("12".repeat(32));
    let bytes = c.export_rdp().unwrap();
    assert!(bytes.starts_with(&[0xff, 0xfe]));
    let text = String::from_utf16(
        &bytes[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .copied()
            .map(u16::from_le_bytes)
            .collect::<Vec<_>>(),
    )
    .unwrap();
    for forbidden in [
        "password 51",
        "certificate_sha256",
        &c.credential.unwrap().0.to_string(),
        &"12".repeat(32),
    ] {
        assert!(!text.contains(forbidden));
    }
    c.credential = None;
    c.certificate_sha256 = None;
    assert_eq!(RdpConfig::import_rdp(&bytes).unwrap(), c);
}

#[test]
fn rdp_file_never_imports_password_trust_or_host_devices_and_refuses_ambiguous_targets() {
    let c=RdpConfig::import_rdp(b"full address:s:server.example\npassword 51:b:1234\nredirectsmartcards:i:1\ndrivestoredirect:s:*\nredirectprinters:i:1\naudiocapturemode:i:1\ncamerastoredirect:s:*\nauthentication level:i:0\nenablecredsspsupport:i:0\n").unwrap();
    assert!(
        c.credential.is_none()
            && c.security.uses_nla()
            && c.certificate_sha256.is_none()
            && !c.smart_card
            && !c.camera
            && !c.printer
            && !c.audio_input
            && c.shared_folders.is_empty()
    );
    for bad in [
        "",
        "username:s:someone",
        "full address:s:x\nFULL ADDRESS:s:y",
        "full address:s:host:0",
        "full address:s:x\nserver port:i:99999",
        "full address:s:host:123\nserver port:i:345",
        "full address:s:user@example.org",
        "full address:s:x\nredirectclipboard:i:2",
        "full address:s:device\0name",
        "full address:s:x\ngatewayusagemethod:i:1",
    ] {
        assert!(RdpConfig::import_rdp(bad.as_bytes()).is_err(), "{bad}");
    }
    assert!(RdpConfig::import_rdp(&[0xff, 0xfe, 0]).is_err());
    assert!(RdpConfig::import_rdp(&vec![b'a'; 1024 * 1024 + 1]).is_err());
}

#[test]
fn rdp_file_preserves_published_application_and_colons_in_arguments() {
    let text = "full address:s:app.example\r\nusername:s:user\r\nremoteapplicationmode:i:1\r\nremoteapplicationprogram:s:||editor\r\nremoteapplicationcmdline:s:a:b:c\r\nalternate shell:s:||editor\r\n";
    let c = RdpConfig::import_rdp(text.as_bytes()).unwrap();
    assert_eq!(c.remote_app.as_ref().unwrap().arguments, "a:b:c");
    assert!(c.session.alternate_shell.is_empty());
    let roundtrip = RdpConfig::import_rdp(&c.export_rdp().unwrap()).unwrap();
    assert_eq!(roundtrip.remote_app, c.remote_app);
}

#[test]
fn rdp_file_collection_is_validated_and_bound_to_the_server_identity() {
    let route = "tsv://MS Terminal Services Plugin.1.Payroll";
    let file = |value: &str| {
        format!("full address:s:broker.example\r\nusername:s:user\r\nloadbalanceinfo:s:{value}\r\n")
    };
    let config = RdpConfig::import_rdp(file(route).as_bytes()).unwrap();
    assert_eq!(config.load_balance_info.as_deref(), Some(route));
    let mut changed = RdpConfig::import_rdp(&config.export_rdp().unwrap()).unwrap();
    assert!(config.same_server(&changed));
    changed.load_balance_info = None;
    assert!(!config.same_server(&changed));
    for invalid in ["a\tb", "Cookie: mstshash=other", &"x".repeat(240)] {
        assert!(RdpConfig::import_rdp(file(invalid).as_bytes()).is_err());
    }
}

#[test]
fn session_selection_roundtrip_is_part_of_the_desktop_identity() {
    let mut config =
        RdpConfig::import_rdp(b"full address:s:host.test:2179\r\npcb:s:TestVM\r\n").unwrap();
    assert_eq!(config.session.preconnection_blob.as_deref(), Some("TestVM"));
    let saved = RdpConfig::import_rdp(&config.export_rdp().unwrap()).unwrap();
    assert!(config.same_server(&saved));
    config.session.preconnection_blob = Some("AnotherVM".into());
    assert!(!config.same_auth_identity(&saved));
    config.session.preconnection_id = Some(2);
    assert!(config.export_rdp().is_err());
}

#[test]
fn rdp_files_do_not_expand_selected_or_virtual_screens_to_all_local_monitors() {
    let file = "full address:s:desktop.example.org\nuse multimon:i:1\n";
    let mut config = RdpConfig::import_rdp(file.as_bytes()).unwrap();
    assert_eq!(config.local_monitors, Some(vec![]));
    let round_trip = |c: &RdpConfig| RdpConfig::import_rdp(&c.export_rdp().unwrap()).unwrap();
    assert_eq!(round_trip(&config).local_monitors, Some(vec![]));

    let selected = format!("{file}selectedmonitors:s:2,0\n");
    let draft = RdpConfig::import_rdp(selected.as_bytes()).unwrap();
    assert!(draft.local_monitors.is_none());
    config.local_monitors = Some(vec!["machine-specific-monitor".into()]);
    let file = config.export_rdp().unwrap();
    assert!(!decode(&file).unwrap().contains("machine-specific-monitor"));
    assert!(round_trip(&config).local_monitors.is_none());
    config.local_monitors = None;
    config.monitor_count = 3;
    let draft = round_trip(&config);
    assert!(draft.local_monitors.is_none());
    assert_eq!((draft.width, draft.height), (config.width, config.height));
}
