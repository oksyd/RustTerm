//! Route complete, unframed DVC messages by the name negotiated by rustrdp.
use super::{Epoch, RdpConfig, Reply, camera, mpsc, usb};
use rustrdp::DynamicChannelEvent;
use std::collections::BTreeMap;
use std::sync::{Arc, atomic::AtomicBool};

#[derive(Clone, Copy)]
enum Service {
    Enumerator,
    Camera,
    Usb,
    #[cfg(windows)]
    WebAuthn,
}

pub(super) struct Channels {
    replies: mpsc::Sender<Reply>,
    opened: BTreeMap<u32, Service>,
    camera: Option<camera::Capture>,
    usb: Option<usb::Usb>,
    #[cfg(windows)]
    webauthn: Option<super::webauthn::Authenticator>,
}

impl Channels {
    pub(super) fn new(
        config: &RdpConfig,
        replies: mpsc::Sender<Reply>,
        stopped: Arc<AtomicBool>,
    ) -> Self {
        Self {
            replies,
            opened: BTreeMap::new(),
            camera: config
                .camera
                .then(|| camera::Capture::available(config.camera_device.as_deref(), stopped))
                .flatten(),
            usb: config
                .usb_device
                .as_deref()
                .and_then(crate::config::rdp::usb_ids)
                .and_then(usb::Usb::new),
            #[cfg(windows)]
            webauthn: config
                .webauthn
                .then(super::webauthn::Authenticator::default),
        }
    }

    pub(super) fn names(&self) -> Vec<String> {
        let mut names = Vec::new();
        if self.camera.is_some() {
            names.extend([
                rustrdp::camera::ENUMERATOR.into(),
                rustrdp::camera::DEVICE.into(),
            ]);
        }
        if self.usb.is_some() {
            names.extend([
                rustrdp::usb::CHANNEL_NAME.to_owned(),
                rustrdp::usb::CHANNEL_NAME.to_owned(),
            ]);
        }
        #[cfg(windows)]
        if self.webauthn.is_some() {
            names.extend([
                rustrdp::webauthn::CHANNEL.to_owned(),
                rustrdp::webauthn::CHANNEL.to_owned(),
            ]);
        }
        names
    }

    fn open(&mut self, id: u32, name: &str) -> Option<Vec<Vec<u8>>> {
        let (service, replies) = match name {
            rustrdp::camera::ENUMERATOR => (
                Service::Enumerator,
                vec![self.camera.as_mut()?.protocol.begin().to_vec()],
            ),
            rustrdp::camera::DEVICE if self.camera.as_ref()?.protocol.announced() => {
                (Service::Camera, vec![])
            }
            rustrdp::usb::CHANNEL_NAME => (Service::Usb, self.usb.as_mut()?.open(id)?),
            #[cfg(windows)]
            rustrdp::webauthn::CHANNEL if self.webauthn.is_some() => (Service::WebAuthn, vec![]),
            _ => return None,
        };
        self.opened.insert(id, service);
        Some(replies)
    }
    fn data(&mut self, id: u32, _epoch: Epoch, bytes: &[u8]) -> Option<Vec<Vec<u8>>> {
        match self.opened.get(&id)? {
            Service::Enumerator => {
                Some(vec![self.camera.as_mut()?.protocol.enumerate(bytes).ok()?])
            }
            Service::Camera => Some(vec![self.camera.as_mut()?.message(bytes)?]),
            Service::Usb => self.usb.as_mut()?.data(id, bytes),
            #[cfg(windows)]
            Service::WebAuthn => {
                self.webauthn
                    .as_mut()?
                    .message(id, _epoch, bytes, self.replies.clone())
            }
        }
    }

    pub(super) fn handle(&mut self, epoch: Epoch, event: DynamicChannelEvent) {
        let (id, result) = match event {
            DynamicChannelEvent::Opened { id, name } => (id, self.open(id, &name)),
            DynamicChannelEvent::Data { id, data } => (id, self.data(id, epoch, &data)),
            DynamicChannelEvent::Closed { id } => {
                match self.opened.remove(&id) {
                    Some(Service::Camera) => {
                        if let Some(camera) = &mut self.camera {
                            camera.release();
                        }
                    }
                    Some(Service::Enumerator) => {
                        if let Some(camera) = &mut self.camera {
                            camera.reset();
                        }
                    }
                    Some(Service::Usb) => {
                        if let Some(usb) = &mut self.usb {
                            usb.close(id);
                        }
                    }
                    #[cfg(windows)]
                    Some(Service::WebAuthn) => {
                        if let Some(auth) = &mut self.webauthn {
                            auth.close(id);
                        }
                    }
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
