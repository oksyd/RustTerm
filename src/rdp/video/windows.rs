//! An MTA owns all Media Foundation and D3D interfaces for a graphics surface.
//! The RDP protocol task can migrate between Tokio workers.
use super::{Damage, media_foundation};

use rustrdp::{Avc420Decoder, Avc420Output, Limits};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};

type Job = (Arc<[u8]>, Vec<u8>, Option<Vec<Damage>>);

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
            while let Ok((sample, mut pixels, regions)) = requests.recv() {
                let status = decoder
                    .decode(&api, &sample, &mut pixels, regions.as_deref())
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
        self.submit(sample, pixels, None)
    }

    fn decode_regions(
        &mut self,
        sample: Arc<[u8]>,
        pixels: &mut Vec<u8>,
        regions: Vec<Damage>,
    ) -> Avc420Output {
        self.submit(sample, pixels, Some(regions))
    }
}

impl Decoder {
    fn submit(
        &mut self,
        sample: Arc<[u8]>,
        pixels: &mut Vec<u8>,
        regions: Option<Vec<Damage>>,
    ) -> Avc420Output {
        let Some(jobs) = &self.jobs else {
            return Avc420Output::Unavailable;
        };
        if jobs
            .send((sample, std::mem::take(pixels), regions))
            .is_err()
        {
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
