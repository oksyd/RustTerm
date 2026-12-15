//! Select local cameras by machine-local tokens. No hardware path, friendly
//! name or serial number is included in the remote device announcement.
use rustrdp::camera::{Camera, MediaType, Request, Response, VideoFormat};
use sha2::{Digest, Sha256};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as platform;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use linux as platform;

#[cfg(test)]
mod tests;

// Keep the frame budget independent of the much larger clipboard limit.
const MAX_SAMPLE: usize = 4 * 1024 * 1024;

fn device_id(identity: &[u8]) -> String {
    hex::encode(Sha256::digest(identity))
}

/// Return opaque stable device IDs and local display names. Call off the UI thread.
pub fn cameras() -> Vec<(String, String)> {
    #[cfg(any(target_os = "linux", windows))]
    {
        choices(
            platform::devices()
                .into_iter()
                .map(|(device, name)| (device.id, name))
                .collect(),
        )
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    Vec::new()
}

pub(super) fn choices(mut list: Vec<(String, String)>) -> Vec<(String, String)> {
    use std::collections::BTreeMap;
    let mut counts = BTreeMap::new();
    for (id, _) in &list {
        *counts.entry(id.clone()).or_insert(0usize) += 1;
    }
    list.retain(|(id, _)| counts.get(id) == Some(&1));
    // Differentiate identical friendly names without persisting their enumeration order.
    let mut names = BTreeMap::new();
    for (_, name) in &mut list {
        let number = names.entry(name.clone()).or_insert(0usize);
        *number += 1;
        if *number > 1 {
            name.push_str(&format!(" ({number})"));
        }
    }
    list
}

// The ID is persisted. The OS instance marker lives only until disconnect.
// Two physical cameras can successively occupy the same node or symbolic link.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Device {
    id: String,
    generation: Option<u64>,
}

impl Device {
    fn reopen<T>(&self, candidates: impl IntoIterator<Item = (Device, T)>) -> Option<T> {
        let (actual, handle) = select(candidates, Some(&self.id))?;
        (actual == *self).then_some(handle)
    }
}

fn select<T>(
    choices: impl IntoIterator<Item = (Device, T)>,
    id: Option<&str>,
) -> Option<(Device, T)> {
    let mut options = choices.into_iter();
    let selected = options.find(|(device, _)| id.is_none_or(|expected| expected == device.id))?;
    if options.any(|(device, _)| device.id == selected.0.id) {
        return None;
    }
    Some(selected)
}

fn modes(mut list: Vec<MediaType>) -> Vec<MediaType> {
    list.retain(|mode| {
        let (w, h) = mode.size();
        let (n, d) = mode.rate();
        let pixels = u64::from(w) * u64::from(h);
        w <= 4096
            && h <= 4096
            && pixels <= 3840 * 2160
            && u64::from(n) <= u64::from(d) * 60
            && (mode.format() == VideoFormat::Mjpeg || pixels <= (MAX_SAMPLE / 2) as u64)
    });
    // Prefer compressed HD at nominal 30 fps as the default. The server can
    // select any advertised native rate or size, including fractional rates.
    list.sort_by_key(|mode| {
        let (w, h) = mode.size();
        let (n, d) = mode.rate();
        (
            mode.format() != VideoFormat::Mjpeg,
            w.abs_diff(1280) + h.abs_diff(720),
            (u64::from(n) * 1000 / u64::from(d)).abs_diff(30_000),
            mode.size(),
            mode.rate(),
        )
    });
    list.dedup();
    list.truncate(512);
    list
}

fn valid_sample(mode: MediaType, bytes: &[u8]) -> bool {
    if bytes.len() > MAX_SAMPLE {
        return false;
    }
    let (w, h) = mode.size();
    match mode.format() {
        VideoFormat::Mjpeg => bytes.starts_with(&[0xff, 0xd8]),
        VideoFormat::Yuy2 => bytes.len() as u64 == u64::from(w) * u64::from(h) * 2,
    }
}

// A timing tick or an incomplete frame can be followed by a usable sample.
// A stopped source or a timeout must never trigger another blocking read.
fn sample(mode: MediaType, mut read: impl FnMut() -> Option<Vec<u8>>) -> Vec<u8> {
    for _ in 0..2 {
        let Some(bytes) = read() else {
            break;
        };
        if valid_sample(mode, &bytes) {
            return Camera::sample(&bytes);
        }
    }
    Response::SampleUnavailable.encode()
}

pub(super) struct Capture {
    pub(super) protocol: Camera,
    stopped: Arc<AtomicBool>,
    #[cfg(any(target_os = "linux", windows))]
    device: Device,
    #[cfg(any(target_os = "linux", windows))]
    source: Option<platform::Source>,
}

impl Capture {
    pub(super) fn selected(config: &super::RdpConfig, stopped: Arc<AtomicBool>) -> Vec<Self> {
        if !config.camera {
            return vec![];
        }
        #[cfg(any(target_os = "linux", windows))]
        {
            let available = platform::devices();
            let selected = &config.camera_devices;
            (0..selected.len().max(1))
                .filter_map(|i| {
                    let (device, _) = select(
                        available.iter().map(|(device, _)| (device.clone(), ())),
                        selected.get(i).map(String::as_str),
                    )?;
                    Some(Self {
                        protocol: Camera::default(),
                        stopped: stopped.clone(),
                        device,
                        source: None,
                    })
                })
                .collect()
        }
        #[cfg(not(any(target_os = "linux", windows)))]
        Vec::new()
    }
    pub(super) fn reset(&mut self) {
        self.release();
        self.protocol = Camera::default();
    }
    pub(super) fn release(&mut self) {
        self.protocol.release();
        #[cfg(any(target_os = "linux", windows))]
        {
            self.source = None;
        }
    }
    #[cfg(any(target_os = "linux", windows))]
    pub(super) fn message(&mut self, data: &[u8]) -> Option<Vec<u8>> {
        match self.protocol.device(data).ok()? {
            Request::Reply(reply) => return Some(reply),
            Request::Activate => {
                let Some((source, available)) = platform::Source::open(&self.device) else {
                    return Some(Response::NotInitialized.encode());
                };
                if self.protocol.activated(available).is_err() {
                    return Some(Response::InvalidMediaType.encode());
                }
                self.source = Some(source);
            }
            Request::Start(mode) => {
                let success = self.source.as_mut()?.start(mode);
                return Some(self.protocol.complete_start(mode, success).ok()?.encode());
            }
            Request::Stop => self.source.as_mut()?.stop(),
            Request::Deactivate => self.source = None,
            Request::Frame(mode) => {
                let source = self.source.as_mut()?;
                let reply = sample(mode, || {
                    if self.stopped.load(Ordering::Acquire) {
                        return None;
                    }
                    #[cfg(target_os = "linux")]
                    {
                        source.frame(&self.stopped)
                    }
                    #[cfg(windows)]
                    {
                        source.frame()
                    }
                });
                return (!self.stopped.load(Ordering::Acquire)).then_some(reply);
            }
        }
        Some(Response::Success.encode())
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    pub(super) fn message(&mut self, _: &[u8]) -> Option<Vec<u8>> {
        None
    }
}
