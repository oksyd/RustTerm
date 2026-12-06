//! An MTA owns all Media Foundation and D3D interfaces for a graphics surface.
//! The RDP protocol task can migrate between Tokio workers.
use super::media_foundation;

use rustrdp::{Avc420Decoder, Avc420Output, Limits};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};

type Job = (Arc<[u8]>, Vec<u8>);

struct Decoder {
    jobs: Option<mpsc::SyncSender<Job>>,
    completed: Mutex<mpsc::Receiver<(Avc420Output, Vec<u8>)>>,
    worker: Option<JoinHandle<()>>,
}

pub(in crate::rdp) fn create(limits: Limits) -> Option<Box<dyn Avc420Decoder>> {
    if !hardware_allowed() {
        return None;
    }
    let (jobs, requests) = mpsc::sync_channel::<Job>(0);
    let (results, completed) = mpsc::sync_channel(0);
    let worker = thread::Builder::new()
        .name("rdp-h264".into())
        .spawn(move || {
            // Drop transform, device manager and Media Foundation before COM leaves the MTA.
            let Ok(_com) = media_foundation::Apartment::open() else {
                return;
            };
            let Ok(api) = media_foundation::Platform::start() else {
                return;
            };
            let Ok(mut decoder) = media_foundation::Decoder::open(&api, limits) else {
                return;
            };
            while let Ok((sample, mut pixels)) = requests.recv() {
                let status = decoder
                    .decode(&api, &sample, &mut pixels)
                    .unwrap_or(Avc420Output::Unavailable);
                if results.send((status, pixels)).is_err() {
                    break;
                }
            }
        })
        .ok()?;
    Some(Box::new(Decoder {
        jobs: Some(jobs),
        completed: Mutex::new(completed),
        worker: Some(worker),
    }))
}

impl Avc420Decoder for Decoder {
    fn decode(&mut self, sample: Arc<[u8]>, pixels: &mut Vec<u8>) -> Avc420Output {
        let Some(jobs) = &self.jobs else {
            return Avc420Output::Unavailable;
        };
        if jobs.send((sample, std::mem::take(pixels))).is_err() {
            return Avc420Output::Unavailable;
        }
        match self
            .completed
            .get_mut()
            .unwrap_or_else(|poison| poison.into_inner())
            .recv()
        {
            Ok((result, buffer)) => {
                *pixels = buffer;
                result
            }
            Err(_) => Avc420Output::Unavailable,
        }
    }
}
impl Drop for Decoder {
    fn drop(&mut self) {
        self.jobs.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

// Follow the device policy used by Remote Desktop Connection. An absent policy
// leaves hardware decoding available. A malformed or inaccessible policy does not.
fn hardware_allowed() -> bool {
    use windows_sys::Win32::{
        Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS},
        System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RegGetValueW},
    };
    let mut enabled = 0u32;
    let mut size = size_of_val(&enabled) as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            windows_sys::w!("SOFTWARE\\Policies\\Microsoft\\Windows NT\\Terminal Services\\Client"),
            windows_sys::w!("EnableHardwareMode"),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            (&raw mut enabled).cast(),
            &mut size,
        )
    };
    match status {
        ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => true,
        ERROR_SUCCESS => enabled != 0,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires a Windows H.264 DXVA adapter with Media Feature Pack and hardware decoding enabled"]
    fn decodes_a_dxgi_backed_idr_and_its_dependent_picture() {
        // OpenH264 Baseline Annex B, 128x128. The second picture changes
        // only the upper left square and references the first one.
        let idr: &[u8] = &[
            0, 0, 1, 0x67, 0x42, 0xd0, 0x0b, 0x8c, 0x68, 0x20, 0x44, 0x80, 0x78, 0x44, 0x23, 0x50,
            0, 0, 0, 1, 0x68, 0xce, 0x3c, 0x80, 0, 0, 0, 1, 0x65, 0xb8, 0x00, 0x04, 0x09, 0xff,
            0xff, 0xf8, 0x22, 0x8a, 0x00, 0x04, 0xfc, 0x70, 0x00, 0x10, 0x2b, 0x8e, 0x00, 0x02,
            0x07, 0xd2, 0x72, 0x72, 0x72, 0x72, 0x72, 0x72, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d,
            0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7,
            0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75,
            0xd7, 0x5d, 0x75, 0x25, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x80,
        ];
        let predicted: &[u8] = &[
            0, 0, 1, 0x61, 0xe0, 0x00, 0x7e, 0x40, 0x9f, 0x37, 0xff, 0xfc, 0x11, 0x45, 0x00, 0x01,
            0x02, 0x6f, 0x1c, 0x00, 0x04, 0x0a, 0xe3, 0x80, 0x00, 0x81, 0xf6, 0x27, 0x9c, 0xf7,
            0x9f, 0x83, 0x78,
        ];
        let mut decoder = create(Limits::default()).unwrap();
        let mut pixels = Vec::new();
        for (bits, corner) in [(idr, 108u8), (predicted, 200u8)] {
            assert!(matches!(
                decoder.decode(bits.into(), &mut pixels),
                Avc420Output::Picture(128, 128)
            ));
            assert_eq!(pixels.len(), 128 * 128 * 3 / 2);
            assert!(pixels[0].abs_diff(corner) <= 3);
            assert!(pixels[64 * 128 + 64].abs_diff(108) <= 3);
            assert!(pixels[128 * 128].abs_diff(90) <= 3);
            assert!(pixels[128 * 128 + 64 * 64].abs_diff(176) <= 3);
        }
    }
}
