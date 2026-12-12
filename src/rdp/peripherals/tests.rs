use super::*;
#[tokio::test]
async fn no_local_device_is_advertised_until_enabled() {
    let mut client = rustrdp::ClientConfig::default();
    let mut config = RdpConfig::default();
    let host = Host::prepare(&config, &mut client).await.unwrap();
    assert!(host.tx.is_none());
    assert!(client.dynamic_channels.is_empty() && client.peripherals.is_empty());
    config.printer = true;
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
}

#[tokio::test]
async fn unavailable_requested_devices_warn_without_advertising_an_unrelated_device() {
    let config = RdpConfig {
        serial_port: Some(if cfg!(windows) { "/dev/ttyS0" } else { "COM7" }.to_owned()),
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
