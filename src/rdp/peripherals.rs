//! Session-scoped local device broker. Blocking device calls never run on the
//! desktop, transport or graphics threads. There is no worker for a default profile.
use super::{RdpConfig, RdpError, Result};
#[cfg(feature = "rdp-enterprise")]
use rustrdp::{DriveCompletion, DriveRequest};
use rustrdp::{DynamicChannelEvent, Event, Session};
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
#[cfg(feature = "rdp-enterprise")]
mod devices;
#[cfg(feature = "rdp-enterprise")]
mod location;
#[cfg(feature = "rdp-enterprise")]
mod printer;
#[cfg(feature = "rdp-enterprise")]
mod services;
#[cfg(feature = "rdp-enterprise")]
pub use printer::printers;
#[cfg(all(feature = "rdp-enterprise", any(windows, test)))]
mod portable;
#[cfg(all(feature = "rdp-enterprise", target_os = "linux"))]
mod serial;
#[cfg(all(feature = "rdp-enterprise", windows))]
#[path = "peripherals/serial_windows.rs"]
mod serial;
#[cfg(all(feature = "rdp-enterprise", any(windows, target_os = "linux")))]
mod smartcard;
#[cfg(test)]
mod tests;
#[cfg(all(feature = "rdp-enterprise", windows))]
pub use portable::portable_devices;
#[cfg(feature = "rdp-enterprise")]
mod usb;
#[cfg(all(feature = "rdp-enterprise", target_os = "linux"))]
pub use usb::portable_devices;
#[cfg(feature = "rdp-enterprise")]
mod webauthn;

#[derive(Default)]
struct Offer {
    names: Vec<String>,
    #[cfg(feature = "rdp-enterprise")]
    peripherals: Vec<rustrdp::Peripheral>,
    unavailable: Vec<&'static str>,
}

type Epoch = u64;
enum Work {
    Channel(Epoch, DynamicChannelEvent),
    #[cfg(feature = "rdp-enterprise")]
    Device(DriveRequest),
    #[cfg(feature = "rdp-enterprise")]
    PrinterXps(u32, u64),
}
pub(crate) enum Reply {
    Channel(u32, Epoch, Option<Vec<u8>>),
    #[cfg(feature = "rdp-enterprise")]
    UserEvent(u32, Epoch, Box<super::RdpEvent>),
    #[cfg(feature = "rdp-enterprise")]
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
    #[cfg(feature = "rdp-enterprise")]
    pending: BTreeMap<u32, DriveCompletion>,
    #[cfg(feature = "rdp-enterprise")]
    generation: Option<u64>,
}

impl Host {
    pub(super) async fn prepare(
        config: &RdpConfig,
        client: &mut rustrdp::ClientConfig,
    ) -> Result<Self> {
        if !config.camera && !config.enterprise_devices() {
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
        let runtime = tokio::runtime::Handle::current();
        std::thread::Builder::new()
            .name("rdp-devices".into())
            .spawn(move || {
                let _runtime = runtime.enter();
                let mut channels = channels::Channels::new(&settings, replies, stopped.clone());
                if ready.send(channels.offer(&settings)).is_err() {
                    return;
                }
                while !stopped.load(Ordering::Acquire) {
                    #[cfg(feature = "rdp-enterprise")]
                    let Some(task) = channels.services.receive(&work, &stopped) else {
                        break;
                    };
                    #[cfg(not(feature = "rdp-enterprise"))]
                    let Ok(task) = work.recv() else { break };
                    if stopped.load(Ordering::Acquire) {
                        break;
                    }
                    match task {
                        Work::Channel(epoch, event) => channels.handle(epoch, event),
                        #[cfg(feature = "rdp-enterprise")]
                        Work::PrinterXps(id, generation) => {
                            channels.services.devices.enable_xps(id, generation)
                        }
                        #[cfg(feature = "rdp-enterprise")]
                        Work::Device(request) => channels.services.handle(request),
                    }
                    #[cfg(feature = "rdp-enterprise")]
                    channels.services.poll();
                }
            })
            .map_err(|_| RdpError::Runtime)?;
        let offer = tokio::time::timeout(timeout, hello)
            .await
            .map_err(|_| RdpError::Timeout)?
            .map_err(|_| RdpError::Runtime)?;
        host.unavailable = offer.unavailable;
        client.dynamic_channels = offer.names;
        let active = !client.dynamic_channels.is_empty();
        #[cfg(feature = "rdp-enterprise")]
        let active = {
            client.peripherals = offer.peripherals;
            active || !client.peripherals.is_empty()
        };
        if !active {
            host.revoke();
        }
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
        #[cfg(feature = "rdp-enterprise")]
        for (_, reply) in std::mem::take(&mut self.pending) {
            events.extend(session.complete_drive(reply)?);
        }
        Ok(events)
    }

    #[cfg(feature = "rdp-enterprise")]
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

    #[cfg(feature = "rdp-enterprise")]
    pub(super) fn enable_xps(
        &mut self,
        id: u32,
        generation: u64,
        session: &mut Session,
    ) -> Result<Vec<Event>> {
        if self
            .tx
            .as_ref()
            .is_some_and(|tx| tx.try_send(Work::PrinterXps(id, generation)).is_err())
        {
            return self.cancel(session);
        }
        Ok(Vec::new())
    }

    #[cfg(feature = "rdp-enterprise")]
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

    #[cfg(feature = "rdp-enterprise")]
    pub(super) fn current(&self, id: u32, epoch: Epoch) -> bool {
        self.channels.get(&id) == Some(&epoch) && !self.stopped.load(Ordering::Acquire)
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
            #[cfg(feature = "rdp-enterprise")]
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

#[cfg(feature = "rdp-enterprise")]
fn failure(request: &DriveRequest) -> DriveCompletion {
    DriveCompletion {
        generation: request.generation,
        device_id: request.device_id,
        completion_id: request.completion_id,
        status: 0xc000009d, // STATUS_DEVICE_NOT_CONNECTED
        data: vec![
            0;
            if matches!(request.major, 0 | 2 | 4 | 17) {
                5
            } else {
                4
            }
        ],
    }
}
