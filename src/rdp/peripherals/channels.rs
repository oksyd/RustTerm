//! Route complete, unframed DVC messages by the name negotiated by rustrdp.
#[cfg(feature = "rdp-enterprise")]
use super::services;
use super::{Epoch, Offer, RdpConfig, Reply, camera, mpsc};
use rustrdp::{DynamicChannelEvent, camera::Camera};
use std::collections::BTreeMap;
use std::sync::{Arc, atomic::AtomicBool};

enum Service {
    Enumerator,
    Camera(usize),
    #[cfg(feature = "rdp-enterprise")]
    Enterprise(services::Service),
}

pub(super) struct Channels {
    replies: mpsc::Sender<Reply>,
    opened: BTreeMap<u32, Service>,
    cameras: Vec<camera::Capture>,
    #[cfg(feature = "rdp-enterprise")]
    pub(super) services: services::Services,
}

impl Channels {
    pub(super) fn new(
        config: &RdpConfig,
        replies: mpsc::Sender<Reply>,
        stopped: Arc<AtomicBool>,
    ) -> Self {
        Self {
            #[cfg(feature = "rdp-enterprise")]
            services: services::Services::new(config, replies.clone()),
            replies,
            opened: BTreeMap::new(),
            cameras: camera::Capture::selected(config, stopped),
        }
    }

    pub(super) fn offer(&self, config: &RdpConfig) -> Offer {
        let mut offer = Offer::default();
        if !self.cameras.is_empty() {
            offer.names.push(rustrdp::camera::ENUMERATOR.into());
            offer
                .names
                .extend((0..self.cameras.len()).map(Camera::channel));
        }
        if config.camera && self.cameras.len() != config.camera_devices.len().max(1) {
            offer.unavailable.push(crate::i18n::messages::RDP_CAMERA);
        }
        #[cfg(feature = "rdp-enterprise")]
        self.services.advertise(config, &mut offer);
        offer
    }

    fn open(&mut self, id: u32, _epoch: Epoch, name: &str) -> Option<Vec<Vec<u8>>> {
        let (service, replies) = match name {
            rustrdp::camera::ENUMERATOR => {
                let mut version = None;
                for camera in &mut self.cameras {
                    camera.release();
                    version = Some(camera.protocol.begin());
                }
                (Service::Enumerator, vec![version?.to_vec()])
            }
            _ => {
                if let Some((index, _)) = self
                    .cameras
                    .iter()
                    .enumerate()
                    .find(|(i, c)| c.protocol.announced() && name == Camera::channel(*i))
                {
                    (Service::Camera(index), vec![])
                } else {
                    #[cfg(feature = "rdp-enterprise")]
                    {
                        let (service, replies) = self.services.open(id, _epoch, name)?;
                        (Service::Enterprise(service), replies)
                    }
                    #[cfg(not(feature = "rdp-enterprise"))]
                    return None;
                }
            }
        };
        self.opened.insert(id, service);
        Some(replies)
    }
    fn data(&mut self, id: u32, _epoch: Epoch, bytes: &[u8]) -> Option<Vec<Vec<u8>>> {
        match self.opened.get_mut(&id)? {
            Service::Enumerator => self
                .cameras
                .iter_mut()
                .enumerate()
                .map(|(i, c)| c.protocol.enumerate_at(bytes, i).ok())
                .collect(),
            Service::Camera(index) => Some(vec![self.cameras.get_mut(*index)?.message(bytes)?]),
            #[cfg(feature = "rdp-enterprise")]
            Service::Enterprise(service) => self.services.data(service, id, _epoch, bytes),
        }
    }

    pub(super) fn handle(&mut self, epoch: Epoch, event: DynamicChannelEvent) {
        let (id, result) = match event {
            DynamicChannelEvent::Opened { id, name } => (id, self.open(id, epoch, &name)),
            DynamicChannelEvent::Data { id, data } => (id, self.data(id, epoch, &data)),
            DynamicChannelEvent::Closed { id } => {
                match self.opened.remove(&id) {
                    Some(Service::Camera(index)) => {
                        if let Some(camera) = self.cameras.get_mut(index) {
                            camera.release();
                        }
                    }
                    Some(Service::Enumerator) => {
                        for camera in &mut self.cameras {
                            camera.reset();
                        }
                        self.opened
                            .retain(|_, service| !matches!(service, Service::Camera(_)));
                    }
                    #[cfg(feature = "rdp-enterprise")]
                    Some(Service::Enterprise(service)) => self.services.close(id, service),
                    None => {}
                }
                return;
            }
        };
        if let Some(messages) = result {
            for data in messages {
                if self
                    .replies
                    .blocking_send(Reply::Channel(id, epoch, Some(data)))
                    .is_err()
                {
                    break;
                }
            }
        } else {
            let _ = self.replies.blocking_send(Reply::Channel(id, epoch, None));
        }
    }
}
