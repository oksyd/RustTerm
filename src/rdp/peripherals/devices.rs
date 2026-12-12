use super::{DriveRequest, RdpConfig, Reply, failure, mpsc};
use rustrdp::Peripheral;

#[derive(Default)]
pub(super) struct Devices {
    printer: Option<super::printer::Printer>,
    #[cfg(any(windows, target_os = "linux"))]
    smartcard: Option<super::smartcard::SmartCard>,
    #[cfg(any(windows, target_os = "linux"))]
    serial: Option<(Peripheral, super::serial::Serial)>,
    pending: usize,
}

impl Devices {
    pub(super) fn new(config: &RdpConfig) -> Self {
        Self {
            printer: config
                .printer
                .then(super::printer::Printer::local)
                .flatten(),
            #[cfg(any(windows, target_os = "linux"))]
            smartcard: config
                .smart_card
                .then(super::smartcard::SmartCard::new)
                .flatten(),
            #[cfg(any(windows, target_os = "linux"))]
            serial: config.serial_port.as_deref().and_then(|path| {
                let serial = super::serial::Serial::new(path)?;
                let name = if cfg!(windows) { path } else { "COM1" };
                Some((Peripheral::Serial(name.to_owned()), serial))
            }),
            pending: 0,
        }
    }
    pub(super) fn announcements(&self) -> Vec<Peripheral> {
        let mut list = Vec::new();
        #[cfg(any(windows, target_os = "linux"))]
        if self.smartcard.is_some() {
            list.push(Peripheral::SmartCard);
        }
        #[cfg(any(windows, target_os = "linux"))]
        if let Some((device, _)) = &self.serial {
            list.push(device.clone());
        }
        if let Some(printer) = &self.printer {
            list.push(printer.device.clone());
        }
        list
    }
    pub(super) fn deferred(&self) -> bool {
        self.pending != 0
    }
    pub(super) fn poll(&mut self, tx: &mpsc::Sender<Reply>) {
        #[cfg(any(windows, target_os = "linux"))]
        if let Some(card) = &mut self.smartcard {
            for completed in card.poll() {
                self.pending = self.pending.saturating_sub(1);
                let _ = tx.blocking_send(Reply::Device(completed));
            }
        }
    }
    pub(super) fn handle(&mut self, request: DriveRequest, tx: &mpsc::Sender<Reply>) {
        let id = request.device_id;
        let mut reply = failure(&request);
        if let Some(printer) = &mut self.printer
            && id == printer.device.id()
        {
            reply = printer.handle(&request);
        }
        #[cfg(any(windows, target_os = "linux"))]
        if let Some((device, port)) = &mut self.serial
            && id == device.id()
        {
            reply = port.handle(&request);
        }
        #[cfg(any(windows, target_os = "linux"))]
        if let Some(card) = &mut self.smartcard
            && id == Peripheral::SmartCard.id()
        {
            let Some(completed) = card.handle(&request) else {
                self.pending += 1;
                return;
            };
            reply = completed;
        }
        let _ = tx.blocking_send(Reply::Device(reply));
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_selected_queue_receives_one_complete_job() {
        let directory = tempfile::tempdir().unwrap();
        let printer = super::super::printer::Printer::to_directory(directory.path());
        let id = printer.device.id();
        let mut devices = Devices {
            printer: Some(printer),
            ..Default::default()
        };
        let (tx, mut rx) = mpsc::channel(1);
        let mut request = |device_id, major, file_id, data| {
            devices.handle(
                DriveRequest {
                    generation: 2,
                    device_id,
                    file_id,
                    completion_id: 37,
                    major,
                    minor: 0,
                    data,
                },
                &tx,
            );
            let Reply::Device(reply) = rx.try_recv().unwrap() else {
                panic!()
            };
            assert_eq!(
                (reply.generation, reply.device_id, reply.completion_id),
                (2, device_id, 37)
            );
            reply
        };
        assert_ne!(request(1, 0, 0, vec![0; 32]).status, 0);
        let created = request(id, 0, 0, vec![0; 32]);
        assert_eq!(created.status, 0);
        let file = u32::from_le_bytes(created.data[..4].try_into().unwrap());
        let payload = b"%!PS-Adobe-3.0\nshowpage\n";
        let mut write = vec![0; 32];
        write[..4].copy_from_slice(&(payload.len() as u32).to_le_bytes());
        write.extend(payload);
        assert_eq!(request(id, 4, file, write).status, 0);
        assert!(
            std::fs::read_dir(directory.path())
                .unwrap()
                .next()
                .is_none()
        );
        assert_eq!(request(id, 2, file, vec![0; 32]).status, 0);
        assert_eq!(
            std::fs::read(directory.path().join("print.ps")).unwrap(),
            payload
        );
        assert_ne!(request(id, 2, file, vec![0; 32]).status, 0);
    }
}
