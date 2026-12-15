use super::super::{Epoch, Reply, mpsc};
use super::{Catalog, pnp};
use std::{collections::BTreeMap, os::windows::io::OwnedHandle, rc::Rc, time::Duration};

mod enumerate;
mod io;

/// Present MTP/PTP devices registered with Windows Portable Devices.
pub fn portable_devices() -> Vec<(String, String)> {
    super::super::camera::choices(
        enumerate::scan()
            .into_iter()
            .map(|d| (d.token, d.wire.description))
            .collect(),
    )
}

struct File {
    epoch: Epoch,
    protocol: pnp::Channel,
    handle: Option<(u32, Rc<OwnedHandle>)>,
    pending: BTreeMap<u32, io::Pending>,
}

struct Control {
    id: u32,
    epoch: Epoch,
    protocol: pnp::Directory,
}

pub(in crate::rdp::peripherals) struct Hub {
    devices: Catalog,
    control: Option<Control>,
    files: BTreeMap<u32, File>,
}

impl Hub {
    pub(in crate::rdp::peripherals) fn new(enabled: bool, selection: &[String]) -> Option<Self> {
        if !enabled || selection.is_empty() {
            return None;
        }
        let mut devices = Catalog::new(selection.to_vec());
        devices.update(enumerate::scan());
        Some(Self {
            devices,
            control: None,
            files: BTreeMap::new(),
        })
    }

    pub(in crate::rdp::peripherals) fn available(&self) -> usize {
        self.devices.live.len()
    }

    pub(in crate::rdp::peripherals) fn open(
        &mut self,
        id: u32,
        epoch: Epoch,
        name: &str,
    ) -> Option<()> {
        match name {
            pnp::INFO if self.control.is_none() => {
                self.control = Some(Control {
                    id,
                    epoch,
                    protocol: Default::default(),
                });
            }
            pnp::IO if self.files.len() < 32 => {
                self.files.insert(
                    id,
                    File {
                        epoch,
                        protocol: Default::default(),
                        handle: None,
                        pending: Default::default(),
                    },
                );
            }
            _ => return None,
        }
        Some(())
    }

    pub(in crate::rdp::peripherals) fn data(
        &mut self,
        id: u32,
        bytes: &[u8],
    ) -> Option<Vec<Vec<u8>>> {
        if let Some(info) = self.control.as_mut().filter(|c| c.id == id) {
            if let Some(reply) = info.protocol.receive(bytes).ok()? {
                return Some(vec![reply]);
            }
            self.devices.update(enumerate::scan());
            return info.protocol.synchronize(&self.devices.descriptions()).ok();
        }
        let budget = self
            .files
            .values()
            .flat_map(|f| f.pending.values())
            .map(io::Pending::bytes)
            .sum::<usize>();
        let file = self.files.get_mut(&id)?;
        let (request, op) = match file.protocol.receive(bytes).ok()? {
            pnp::Action::Reply(data) => return Some(vec![data]),
            pnp::Action::Cancel(request) => {
                if let Some(job) = file.pending.get(&request) {
                    job.cancel();
                }
                return Some(vec![]);
            }
            pnp::Action::Request(request, op) => (request, op),
        };
        let outcome = match op {
            pnp::Operation::Open(open) => {
                let id = open.device_id;
                self.control
                    .as_ref()
                    .filter(|c| c.protocol.contains(id))
                    .and_then(|_| self.devices.path(id))
                    .ok_or(io::DENIED)
                    .and_then(|path| io::open(path, &open))
                    .map(|handle| {
                        file.handle = Some((id, handle));
                        pnp::Output::Opened
                    })
            }
            _ if budget >= 16 * 1024 * 1024 => Err(0x8007000e),
            _ => {
                let (_, handle) = file.handle.as_ref()?;
                match io::Pending::begin(handle.clone(), op) {
                    Ok(job) => {
                        file.pending.insert(request, job);
                        return Some(vec![]);
                    }
                    Err(code) => Err(code),
                }
            }
        };
        Some(vec![file.protocol.complete(request, outcome).ok()?])
    }

    pub(in crate::rdp::peripherals) fn close(&mut self, id: u32, replies: &mpsc::Sender<Reply>) {
        if self
            .control
            .as_ref()
            .is_some_and(|control| control.id == id)
        {
            self.control = None;
            self.withdraw(replies);
        } else {
            self.files.remove(&id);
        }
    }

    fn withdraw(&mut self, replies: &mpsc::Sender<Reply>) {
        self.files.retain(|&id, file| {
            if self.control.is_some()
                && file
                    .handle
                    .as_ref()
                    .is_none_or(|(device, _)| self.devices.path(*device).is_some())
            {
                return true;
            }
            let _ = replies.blocking_send(Reply::Channel(id, file.epoch, None));
            false
        });
    }

    pub(in crate::rdp::peripherals) fn interval(&self) -> Option<Duration> {
        if self.files.values().any(|f| !f.pending.is_empty()) {
            return Some(Duration::from_millis(10));
        }
        self.control
            .as_ref()
            .is_some_and(|c| c.protocol.ready())
            .then_some(Duration::from_secs(2))
    }
    pub(in crate::rdp::peripherals) fn poll(
        &mut self,
        rescan: bool,
        replies: &mpsc::Sender<Reply>,
    ) {
        if rescan
            && let Some(ctrl) = &mut self.control
            && ctrl.protocol.ready()
        {
            self.devices.update(enumerate::scan());
            if let Ok(messages) = ctrl.protocol.synchronize(&self.devices.descriptions()) {
                for msg in messages {
                    let _ = replies.blocking_send(Reply::Channel(ctrl.id, ctrl.epoch, Some(msg)));
                }
            }
            self.withdraw(replies);
        }
        for (&id, file) in &mut self.files {
            file.pending.retain(|&request, job| {
                let Some(outcome) = job.poll() else {
                    return true;
                };
                let reply = file.protocol.complete(request, outcome).ok();
                let _ = replies.blocking_send(Reply::Channel(id, file.epoch, reply));
                false
            });
        }
    }
}
