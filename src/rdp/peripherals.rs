//! Session-scoped local device broker. Blocking device calls never run on the
//! desktop, transport or graphics threads. There is no worker for a default profile.
use super::{RdpConfig, RdpError, Result};
use rustrdp::{DriveCompletion, DriveRequest, DynamicChannelEvent, Event, Session};
use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc as sync,
    },
    time::Duration,
};
use tokio::sync::{mpsc, oneshot};

mod camera;
pub use camera::cameras;
mod channels;
mod devices;
mod printer;
#[cfg(target_os = "linux")]
mod serial;
#[cfg(windows)]
#[path = "peripherals/serial_windows.rs"]
mod serial;
#[cfg(any(windows, target_os = "linux"))]
mod smartcard;
#[cfg(test)]
mod tests;
mod usb;
#[cfg(any(windows, test))]
mod webauthn;

type Epoch = u64;
enum Work {
    Channel(Epoch, DynamicChannelEvent),
    Device(DriveRequest),
}
pub(crate) enum Reply {
    Channel(u32, Epoch, Option<Vec<u8>>),
    Device(DriveCompletion),
}

#[derive(Default)]
pub(super) struct Host {
    pub(super) unavailable: Vec<&'static str>,
    tx: Option<sync::SyncSender<Work>>,
    rx: Option<mpsc::Receiver<Reply>>,
    stopped: Arc<AtomicBool>,
    channels: BTreeMap<u32, Epoch>,
    next: Epoch,
    pending: BTreeMap<u32, DriveCompletion>,
    generation: Option<u64>,
}

impl Host {
    pub(super) async fn prepare(
        config: &RdpConfig,
        client: &mut rustrdp::ClientConfig,
    ) -> Result<Self> {
        if !(config.camera
            || config.webauthn
            || config.smart_card
            || config.printer
            || config.serial_port.is_some()
            || config.usb_device.is_some())
        {
            return Ok(Self::default());
        }
        let (commands, work) = sync::sync_channel(16);
        let (replies, rx) = mpsc::channel(16);
        let (ready, hello) = oneshot::channel();
        let mut host = Self::default();
        host.tx = Some(commands);
        host.rx = Some(rx);
        let stopped = host.stopped.clone();
        let timeout = Duration::from_secs(config.timeout_secs);
        let settings = config.clone();
        std::thread::Builder::new()
            .name("rdp-devices".into())
            .spawn(move || {
                let mut devices = devices::Devices::new(&settings);
                let mut channels =
                    channels::Channels::new(&settings, replies.clone(), stopped.clone());
                if ready
                    .send((devices.announcements(), channels.names()))
                    .is_err()
                {
                    return;
                }
                while !stopped.load(Ordering::Acquire) {
                    let task = if devices.deferred() {
                        match work.recv_timeout(Duration::from_millis(10)) {
                            Ok(task) => Some(task),
                            Err(sync::RecvTimeoutError::Timeout) => None,
                            Err(sync::RecvTimeoutError::Disconnected) => break,
                        }
                    } else {
                        let Ok(task) = work.recv() else { break };
                        Some(task)
                    };
                    if stopped.load(Ordering::Acquire) {
                        break;
                    }
                    match task {
                        Some(Work::Channel(epoch, event)) => channels.handle(epoch, event),
                        Some(Work::Device(request)) => devices.handle(request, &replies),
                        None => {}
                    }
                    if devices.deferred() {
                        devices.poll(&replies);
                    }
                }
            })
            .map_err(|_| RdpError::Runtime)?;
        let (peripherals, names) = tokio::time::timeout(timeout, hello)
            .await
            .map_err(|_| RdpError::Timeout)?
            .map_err(|_| RdpError::Runtime)?;
        use crate::i18n::messages as label;
        use rustrdp::Peripheral;
        for (requested, present, name) in [
            (
                config.camera,
                names.iter().any(|name| name == rustrdp::camera::ENUMERATOR),
                label::RDP_CAMERA,
            ),
            (
                config.usb_device.is_some(),
                names.iter().any(|name| name == rustrdp::usb::CHANNEL_NAME),
                label::RDP_USB_DEVICE,
            ),
            (
                config.printer,
                peripherals
                    .iter()
                    .any(|p| matches!(p, Peripheral::Printer(_))),
                label::RDP_PRINTER,
            ),
            (
                config.serial_port.is_some(),
                peripherals
                    .iter()
                    .any(|p| matches!(p, Peripheral::Serial(_))),
                label::RDP_SERIAL_PORT,
            ),
            (
                config.smart_card,
                peripherals.contains(&Peripheral::SmartCard),
                label::RDP_SMART_CARD,
            ),
            (config.webauthn, cfg!(windows), label::RDP_WEBAUTHN),
        ] {
            if requested && !present {
                host.unavailable.push(name);
            }
        }
        if peripherals.is_empty() && names.is_empty() {
            host.revoke();
        }
        client.peripherals = peripherals;
        client.dynamic_channels = names;
        Ok(host)
    }

    pub(super) fn revoke(&mut self) {
        self.stopped.store(true, Ordering::Release);
        self.tx = None;
        self.rx = None;
    }

    pub(super) fn cancel(&mut self, session: &mut Session) -> Result<Vec<Event>> {
        self.revoke();
        let mut events = Vec::new();
        for (id, _) in std::mem::take(&mut self.channels) {
            events.extend(session.close_dynamic_channel(id)?);
        }
        for (_, reply) in std::mem::take(&mut self.pending) {
            events.extend(session.complete_drive(reply)?);
        }
        Ok(events)
    }

    pub(super) fn reset(&mut self, generation: u64) {
        if self
            .generation
            .replace(generation)
            .is_some_and(|old| old != generation)
        {
            self.pending.clear();
            self.revoke();
        }
    }

    pub(super) fn submit(&mut self, request: DriveRequest) -> Option<DriveCompletion> {
        let denied = failure(&request);
        let id = request.completion_id;
        if self
            .tx
            .as_ref()
            .is_some_and(|tx| tx.try_send(Work::Device(request)).is_ok())
        {
            self.pending.insert(id, denied);
            None
        } else {
            Some(denied)
        }
    }

    pub(super) fn channel(
        &mut self,
        event: DynamicChannelEvent,
        session: &mut Session,
    ) -> Result<Vec<Event>> {
        let epoch = match &event {
            DynamicChannelEvent::Opened { id, .. } => {
                self.next = self.next.wrapping_add(1);
                self.channels.insert(*id, self.next);
                self.next
            }
            DynamicChannelEvent::Data { id, .. } => {
                let Some(&epoch) = self.channels.get(id) else {
                    return Ok(Vec::new());
                };
                epoch
            }
            DynamicChannelEvent::Closed { id } => {
                let Some(epoch) = self.channels.remove(id) else {
                    return Ok(Vec::new());
                };
                epoch
            }
        };
        if self
            .tx
            .as_ref()
            .is_some_and(|tx| tx.try_send(Work::Channel(epoch, event)).is_ok())
        {
            return Ok(Vec::new());
        }
        self.cancel(session)
    }

    pub(super) async fn receive(&mut self) -> Option<Reply> {
        match &mut self.rx {
            Some(rx) => rx.recv().await,
            None => std::future::pending().await,
        }
    }

    pub(super) fn apply(
        &mut self,
        reply: Option<Reply>,
        session: &mut Session,
    ) -> Result<Vec<Event>> {
        match reply {
            Some(Reply::Channel(id, epoch, data)) if self.channels.get(&id) == Some(&epoch) => {
                if let Some(data) = data {
                    Ok(session.send_dynamic_channel(id, data)?)
                } else {
                    Ok(session.close_dynamic_channel(id)?)
                }
            }
            Some(Reply::Device(completion))
                if self
                    .pending
                    .get(&completion.completion_id)
                    .is_some_and(|req| {
                        req.generation == completion.generation
                            && req.device_id == completion.device_id
                    }) =>
            {
                self.pending.remove(&completion.completion_id);
                Ok(session.complete_drive(completion)?)
            }
            Some(_) => Ok(Vec::new()),
            None => self.cancel(session),
        }
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        self.revoke();
    }
}

fn failure(request: &DriveRequest) -> DriveCompletion {
    DriveCompletion {
        generation: request.generation,
        device_id: request.device_id,
        completion_id: request.completion_id,
        status: 0xc000009d, // STATUS_DEVICE_NOT_CONNECTED
        data: vec![
            0;
            if matches!(request.major, 0 | 2 | 4) {
                5
            } else {
                4
            }
        ],
    }
}
