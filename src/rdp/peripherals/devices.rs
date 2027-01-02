use super::{DriveRequest, RdpConfig, Reply, failure, mpsc};
use rustrdp::Peripheral;

// MS-RDPEFS 2.2.1.5.1 and MS-RDPEPC 2.2.2.10 reuse FileId after
// CLOSE. Each port and print queue allows only one live open. Its
// negotiated DeviceId is unique and outside the shared-drive handle range.
pub(super) fn exclusive_file_id(request: &DriveRequest) -> u32 {
    request.device_id
}

#[derive(Default)]
pub(super) struct Devices {
    printers: Vec<super::printer::Printer>,
    #[cfg(any(windows, target_os = "linux"))]
    smartcard: Option<super::smartcard::SmartCard>,
    #[cfg(any(windows, target_os = "linux"))]
    ports: Vec<(Peripheral, super::serial::Serial)>,
    pending: usize,
}

impl Devices {
    pub(super) fn new(config: &RdpConfig) -> Self {
        Self {
            printers: super::printer::Printer::selected(config),
            #[cfg(any(windows, target_os = "linux"))]
            smartcard: config
                .smart_card
                .then(super::smartcard::SmartCard::new)
                .flatten(),
            #[cfg(any(windows, target_os = "linux"))]
            ports: config
                .serial_ports
                .iter()
                .enumerate()
                .filter_map(|(i, path)| {
                    let port = super::serial::Serial::new(path)?;
                    let name = if cfg!(windows) {
                        path.clone()
                    } else {
                        format!("COM{}", i + 1)
                    };
                    Some((Peripheral::Serial(name), port))
                })
                .chain(
                    config
                        .parallel_ports
                        .iter()
                        .enumerate()
                        .filter_map(|(i, path)| {
                            let port = super::serial::Serial::parallel(path)?;
                            let name = if cfg!(windows) {
                                path.clone()
                            } else {
                                format!("LPT{}", i + 1)
                            };
                            Some((Peripheral::Parallel(name), port))
                        }),
                )
                .collect(),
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
        list.extend(self.ports.iter().map(|(device, _)| device.clone()));
        list.extend(self.printers.iter().map(|p| p.device.clone()));
        list
    }
    pub(super) fn xps_count(&self) -> usize {
        self.printers.iter().filter(|p| p.supports_xps()).count()
    }
    pub(super) fn xps_driver(&self, id: u32) -> Option<&dyn rustrdp::xps::Driver> {
        self.printers.iter().find(|p| p.device.id() == id)?.driver()
    }
    pub(super) fn enable_xps(&mut self, id: u32, generation: u64) {
        if let Some(printer) = self.printers.iter_mut().find(|p| p.device.id() == id) {
            printer.enable_xps(generation);
        }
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
        if let Some(printer) = self.printers.iter_mut().find(|p| p.device.id() == id) {
            reply = printer.handle(&request);
        }
        #[cfg(any(windows, target_os = "linux"))]
        if let Some((_, port)) = self.ports.iter_mut().find(|(device, _)| device.id() == id) {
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
    fn only_the_selected_queue_receives_the_job_and_reuses_its_id_after_close() {
        let directory = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let mut printer = super::super::printer::Printer::to_directory(directory.path());
        printer.device = Peripheral::printer_queue(2, "Test", "Second", false, false).unwrap();
        let first = super::super::printer::Printer::to_directory(other.path());
        let first_id = first.device.id();
        let id = printer.device.id();
        let mut devices = Devices {
            printers: vec![first, printer],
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
        let other_job = request(first_id, 0, 0, vec![0; 32]);
        assert_eq!(other_job.status, 0);
        let other_file = u32::from_le_bytes(other_job.data.try_into().unwrap());
        assert_ne!(file, other_file);
        assert_ne!(request(first_id, 2, file, vec![0; 32]).status, 0);
        assert_eq!(request(first_id, 2, other_file, vec![0; 32]).status, 0);
        assert!(std::fs::read_dir(other.path()).unwrap().next().is_none());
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
        let next = request(id, 0, 0, vec![0; 32]);
        assert_eq!(next.status, 0);
        assert_eq!(next.data, created.data);
        assert_ne!(request(id, 2, file + 1, vec![0; 32]).status, 0);
        assert_eq!(request(id, 2, file, vec![0; 32]).status, 0);
    }
}
