use super::*;
#[tokio::test]
async fn no_local_device_is_advertised_until_enabled() {
    let mut client = rustrdp::ClientConfig::default();
    let config = RdpConfig::default();
    let host = Host::prepare(&config, &mut client).await.unwrap();
    assert!(host.tx.is_none());
    assert!(client.dynamic_channels.is_empty());
    #[cfg(feature = "rdp-enterprise")]
    assert!(client.peripherals.is_empty());
}

#[cfg(feature = "rdp-enterprise")]
#[tokio::test]
async fn revoked_printers_reject_new_work() {
    let mut client = rustrdp::ClientConfig::default();
    let config = RdpConfig {
        printer: true,
        ..Default::default()
    };
    let mut host = Host::prepare(&config, &mut client).await.unwrap();
    #[cfg(target_os = "linux")]
    assert!(
        matches!(client.peripherals.as_slice(), [rustrdp::Peripheral::Printer(data)] if data.len()>24)
            || host
                .unavailable
                .contains(&crate::i18n::messages::RDP_PRINTER)
    );
    host.revoke();
    let request = DriveRequest {
        generation: 3,
        device_id: rustrdp::Peripheral::Printer(Vec::new()).id(),
        completion_id: 17,
        file_id: 0,
        major: 0,
        minor: 0,
        data: Vec::new(),
    };
    let error = host.submit(request).unwrap();
    assert_eq!(error.generation, 3);
    assert_eq!(error.completion_id, 17);
    assert_ne!(error.status, 0);
    assert_eq!(error.data, [0; 4]);
}

#[cfg(feature = "rdp-enterprise")]
#[test]
fn unavailable_port_preserves_create_and_write_padding_but_not_drive_close_padding() {
    for (major, size) in [(0, 5), (2, 4), (4, 5), (14, 4)] {
        let request = DriveRequest {
            generation: 3,
            device_id: rustrdp::Peripheral::Serial("COM2".into()).id(),
            completion_id: 17,
            file_id: 0,
            major,
            minor: 0,
            data: Vec::new(),
        };
        assert_eq!(failure(&request).data, vec![0; size]);
    }
}

#[tokio::test]
#[cfg(feature = "rdp-enterprise")]
async fn unavailable_requested_devices_warn_without_advertising_an_unrelated_device() {
    let config = RdpConfig {
        serial_ports: vec![if cfg!(windows) { "/dev/ttyS0" } else { "COM7" }.to_owned()],
        ..Default::default()
    };
    let mut client = rustrdp::ClientConfig::default();
    let host = Host::prepare(&config, &mut client).await.unwrap();
    assert!(client.peripherals.is_empty());
    assert_eq!(
        host.unavailable.as_slice(),
        &[crate::i18n::messages::RDP_SERIAL_PORT]
    );
    assert!(host.tx.is_none());
}

#[tokio::test]
#[cfg(feature = "rdp-enterprise")]
async fn location_requires_an_explicit_grant_and_a_server_ready_message() {
    let mut client = rustrdp::ClientConfig::default();
    let mut config = RdpConfig::default();
    let host = Host::prepare(&config, &mut client).await.unwrap();
    assert!(host.tx.is_none());
    config.location = true;
    let mut host = Host::prepare(&config, &mut client).await.unwrap();
    assert_eq!(client.dynamic_channels, [rustrdp::location::CHANNEL]);
    let tx = host.tx.as_ref().unwrap().clone();
    tx.try_send(Work::Channel(
        1,
        DynamicChannelEvent::Opened {
            id: 20,
            name: rustrdp::location::CHANNEL.into(),
        },
    ))
    .unwrap();
    tx.try_send(Work::Channel(
        1,
        DynamicChannelEvent::Data {
            id: 20,
            data: vec![1, 0, 10],
        },
    ))
    .unwrap();
    tx.try_send(Work::Device(DriveRequest {
        generation: 1,
        major: 0,
        minor: 0,
        completion_id: 2,
        device_id: 999,
        file_id: 0,
        data: vec![],
    }))
    .unwrap();
    assert!(matches!(host.receive().await, Some(Reply::Device(_))));
    host.revoke();
}

#[tokio::test]
#[cfg(feature = "rdp-enterprise")]
async fn passkeys_never_list_a_sites_credentials_before_local_consent() {
    let mut client = rustrdp::ClientConfig::default();
    let config = RdpConfig {
        webauthn: true,
        ..RdpConfig::default()
    };
    let mut host = Host::prepare(&config, &mut client).await.unwrap();
    if !host.unavailable.is_empty() {
        return;
    }
    assert_eq!(client.dynamic_channels, vec![rustrdp::webauthn::CHANNEL; 2]);
    let tx = host.tx.as_ref().unwrap();
    tx.try_send(Work::Channel(
        3,
        DynamicChannelEvent::Opened {
            id: 19,
            name: rustrdp::webauthn::CHANNEL.into(),
        },
    ))
    .unwrap();
    tx.try_send(Work::Channel(
        3,
        DynamicChannelEvent::Data {
            id: 19,
            data: b"\xa2\x67command\x09\x64rpId\x6bexample.org".to_vec(),
        },
    ))
    .unwrap();
    let Some(Reply::UserEvent(19, 3, event)) =
        tokio::time::timeout(Duration::from_secs(2), host.receive())
            .await
            .unwrap()
    else {
        panic!("missing approval")
    };
    let crate::rdp::RdpEvent::SecurityKey { rp, action, answer } = *event else {
        panic!()
    };
    assert_eq!(rp, "example.org");
    assert_eq!(action, crate::rdp::SecurityKeyUse::List);
    assert!(answer.send(None).is_ok());
    assert!(
        matches!(host.receive().await,Some(Reply::Channel(19,3,Some(status))) if status==rustrdp::webauthn::status(0x80004004u32 as i32))
    );
}
