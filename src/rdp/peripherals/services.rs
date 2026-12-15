//! Enterprise channel handlers and their shared RDPDR devices.
use super::{Epoch, Offer, RdpConfig, Reply, Work, devices::Devices, mpsc, usb};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc::{Receiver, RecvTimeoutError},
};
use std::time::{Duration, Instant};

pub(super) enum Service {
    Location(super::location::Subscription),
    Xps(rustrdp::xps::Channel),
    Usb,
    #[cfg(windows)]
    Portable,
    WebAuthn,
}

pub(super) struct Services {
    pub(super) devices: Devices,
    replies: mpsc::Sender<Reply>,
    location: bool,
    last_scan: Instant,
    usb: Option<usb::Usb>,
    #[cfg(windows)]
    portable: Option<super::portable::Hub>,
    webauthn: Option<super::webauthn::Authenticator>,
}

impl Services {
    pub(super) fn new(config: &RdpConfig, replies: mpsc::Sender<Reply>) -> Self {
        Self {
            devices: Devices::new(config),
            replies,
            location: config.location,
            last_scan: Instant::now(),
            usb: usb::Usb::new(config),
            #[cfg(windows)]
            portable: super::portable::Hub::new(config.portable, &config.portable_devices),
            webauthn: config
                .webauthn
                .then(super::webauthn::Authenticator::new)
                .flatten(),
        }
    }

    pub(super) fn advertise(&self, config: &RdpConfig, offer: &mut Offer) {
        use crate::i18n::messages as label;
        use rustrdp::Peripheral;

        offer.peripherals = self.devices.announcements();
        let peripherals = &offer.peripherals;
        let names = &mut offer.names;
        if self.location {
            names.push(rustrdp::location::CHANNEL.into());
        }
        // Allow simultaneous driver and ticket requests from multiple queues.
        for _ in 0..self.devices.xps_count().min(4) {
            names.extend([
                rustrdp::xps::TICKET.to_owned(),
                rustrdp::xps::DRIVER.to_owned(),
            ]);
        }
        if let Some(usb) = &self.usb {
            names.extend((0..usb.channel_count()).map(|_| rustrdp::usb::CHANNEL_NAME.to_owned()));
        }
        #[cfg(windows)]
        if self.portable.is_some() {
            names.extend([rustrdp::pnp::INFO.into(), rustrdp::pnp::IO.into()]);
        }
        if self.webauthn.is_some() {
            names.extend([
                rustrdp::webauthn::CHANNEL.to_owned(),
                rustrdp::webauthn::CHANNEL.to_owned(),
            ]);
        }
        for (requested, present, name) in [
            (
                !config.usb_devices.is_empty(),
                self.usb_count(false) == config.usb_devices.len(),
                label::RDP_USB_DEVICE,
            ),
            (
                config.portable,
                self.usb_count(true) == config.portable_devices.len(),
                label::RDP_PORTABLE,
            ),
            (
                config.printer,
                peripherals
                    .iter()
                    .filter(|device| device.is_printer())
                    .count()
                    == config.printer_queues.len().max(1),
                label::RDP_PRINTER,
            ),
            (
                !config.serial_ports.is_empty(),
                peripherals
                    .iter()
                    .filter(|p| matches!(p, Peripheral::Serial(_)))
                    .count()
                    == config.serial_ports.len(),
                label::RDP_SERIAL_PORT,
            ),
            (
                !config.parallel_ports.is_empty(),
                peripherals
                    .iter()
                    .filter(|p| matches!(p, Peripheral::Parallel(_)))
                    .count()
                    == config.parallel_ports.len(),
                label::RDP_PARALLEL_PORT,
            ),
            (
                config.smart_card,
                peripherals.contains(&Peripheral::SmartCard),
                label::RDP_SMART_CARD,
            ),
            (
                config.webauthn,
                names.iter().any(|s| s == rustrdp::webauthn::CHANNEL),
                label::RDP_WEBAUTHN,
            ),
        ] {
            if requested && !present {
                offer.unavailable.push(name);
            }
        }
    }

    fn usb_count(&self, portable: bool) -> usize {
        #[cfg(windows)]
        if portable {
            return self.portable.as_ref().map_or(0, |hub| hub.available());
        }
        self.usb.as_ref().map_or(0, |usb| usb.available(portable))
    }
    pub(super) fn handle(&mut self, request: rustrdp::DriveRequest) {
        self.devices.handle(request, &self.replies);
    }

    pub(super) fn receive(&mut self, work: &Receiver<Work>, stopped: &AtomicBool) -> Option<Work> {
        while !stopped.load(Ordering::Acquire) {
            let wait = if self.devices.deferred() {
                Duration::from_millis(10)
            } else if let Some(wait) = self.poll_interval() {
                wait
            } else {
                return work.recv().ok();
            };
            match work.recv_timeout(wait) {
                Ok(task) => return Some(task),
                Err(RecvTimeoutError::Disconnected) => return None,
                Err(RecvTimeoutError::Timeout) if stopped.load(Ordering::Acquire) => return None,
                Err(RecvTimeoutError::Timeout) => self.poll(),
            }
        }
        None
    }

    fn poll_interval(&self) -> Option<Duration> {
        #[cfg(windows)]
        if let Some(wait) = self.portable.as_ref().and_then(|hub| hub.interval()) {
            return Some(wait);
        }
        self.usb
            .as_ref()
            .is_some_and(usb::Usb::active)
            .then_some(Duration::from_secs(2))
    }
    pub(super) fn poll(&mut self) {
        if self.devices.deferred() {
            self.devices.poll(&self.replies);
        }
        let rescan = self.last_scan.elapsed() >= Duration::from_secs(2);
        #[cfg(windows)]
        if let Some(hub) = &mut self.portable {
            hub.poll(rescan, &self.replies);
        }
        if rescan && self.poll_interval().is_some() {
            self.last_scan = Instant::now();
            if let Some(usb) = &mut self.usb {
                usb.refresh(Some(&self.replies));
            }
        }
    }

    pub(super) fn open(
        &mut self,
        id: u32,
        epoch: Epoch,
        name: &str,
    ) -> Option<(Service, Vec<Vec<u8>>)> {
        Some(match name {
            rustrdp::location::CHANNEL if self.location => {
                (Service::Location(Default::default()), vec![])
            }
            rustrdp::xps::TICKET | rustrdp::xps::DRIVER => {
                (Service::Xps(rustrdp::xps::Channel::new(name)?), vec![])
            }
            #[cfg(windows)]
            rustrdp::pnp::INFO | rustrdp::pnp::IO => {
                self.portable.as_mut()?.open(id, epoch, name)?;
                (Service::Portable, vec![])
            }
            rustrdp::usb::CHANNEL_NAME => (Service::Usb, self.usb.as_mut()?.open(id, epoch)?),
            rustrdp::webauthn::CHANNEL if self.webauthn.is_some() => (Service::WebAuthn, vec![]),
            _ => return None,
        })
    }
    pub(super) fn data(
        &mut self,
        service: &mut Service,
        id: u32,
        epoch: Epoch,
        bytes: &[u8],
    ) -> Option<Vec<Vec<u8>>> {
        match service {
            Service::Location(service) => {
                service.receive(id, epoch, bytes, &self.replies);
                Some(vec![])
            }
            Service::Xps(channel) => Some(
                channel
                    .receive(bytes, |id| self.devices.xps_driver(id))
                    .ok()?
                    .into_iter()
                    .collect(),
            ),
            #[cfg(windows)]
            Service::Portable => self.portable.as_mut()?.data(id, bytes),
            Service::Usb => self.usb.as_mut()?.data(id, bytes),
            Service::WebAuthn => {
                self.webauthn
                    .as_mut()?
                    .message(id, epoch, bytes, self.replies.clone())
            }
        }
    }

    pub(super) fn close(&mut self, id: u32, service: Service) {
        match service {
            #[cfg(windows)]
            Service::Portable => {
                if let Some(hub) = self.portable.as_mut() {
                    hub.close(id, &self.replies);
                }
            }
            Service::Usb => {
                if let Some(usb) = &mut self.usb {
                    usb.close(id);
                }
            }
            Service::WebAuthn => {
                if let Some(auth) = &mut self.webauthn {
                    auth.close(id);
                }
            }
            Service::Location(_) | Service::Xps(_) => {}
        }
    }
}
