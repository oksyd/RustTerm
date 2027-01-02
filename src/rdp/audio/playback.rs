//! Bounded audio queue and protocol confirmations shared by the native renderers.
use super::{Device, RdpError, Wake, wake, wake_pair};
use rustrdp::{AudioEvent, AudioSamples, AudioToken};
use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::mpsc;

pub(super) const MAX_BYTES: usize = 1024 * 1024;
// Leave room below the session's 64 unacknowledged blocks for the in-flight
// block and confirmations awaiting the protocol loop. A slow audio device must
// shed excess samples before it exhausts protocol capacity.
const MAX_EVENTS: usize = 32;
const COMPLETION_CAPACITY: usize = 65;

pub(in crate::rdp) enum Completion {
    Consumed { token: AudioToken, elapsed_ms: u32 },
    Unavailable,
}

pub(in crate::rdp) struct Playback {
    shared: Arc<Shared>,
    wake: Wake,
    completed: mpsc::Sender<Completion>,
    pub(in crate::rdp) completions: mpsc::Receiver<Completion>,
    volume: [u16; 2],
}

struct Shared {
    queue: Mutex<Queue>,
    stopped: Arc<AtomicBool>,
    muted: Arc<AtomicBool>,
}

#[derive(Default)]
struct Queue {
    items: VecDeque<Item>,
    bytes: usize,
}

enum Item {
    Samples(Chunk),
    Close,
}

struct Chunk {
    samples: AudioSamples,
    received: Instant,
    volume: [u16; 2],
}

impl Playback {
    pub(in crate::rdp) fn new(muted: Arc<AtomicBool>) -> Result<Self, RdpError> {
        let (wake, reader) = wake_pair().map_err(|_| RdpError::AudioUnavailable)?;
        let shared = Arc::new(Shared {
            queue: Mutex::new(Queue::default()),
            stopped: Arc::new(AtomicBool::new(false)),
            muted,
        });
        // The session retains at most 64 unacknowledged blocks. One additional
        // slot carries a device failure without blocking the audio thread.
        let (completed, completions) = mpsc::channel(COMPLETION_CAPACITY);
        let worker_shared = shared.clone();
        let worker_completed = completed.clone();
        std::thread::Builder::new()
            .name("rustterm-rdp-audio".into())
            .spawn(move || run(worker_shared, reader, worker_completed))
            .map_err(|_| RdpError::AudioUnavailable)?;
        Ok(Self {
            shared,
            wake,
            completed,
            completions,
            volume: [u16::MAX; 2],
        })
    }

    pub(in crate::rdp) fn push(&mut self, event: AudioEvent) -> Result<(), RdpError> {
        let item = match event {
            AudioEvent::Volume { left, right } => {
                self.volume = [left, right];
                return Ok(());
            }
            AudioEvent::Samples(samples) => Item::Samples(Chunk {
                samples,
                received: Instant::now(),
                volume: self.volume,
            }),
            AudioEvent::Close => Item::Close,
        };
        let mut queue = self.shared.queue.lock().unwrap_or_else(|e| e.into_inner());
        let closing = matches!(&item, Item::Close);
        if closing && matches!(queue.items.back(), Some(Item::Close)) {
            return Ok(());
        }
        let length = match &item {
            Item::Samples(chunk) => chunk.samples.data.len(),
            Item::Close => 0,
        };
        if (matches!(item, Item::Samples(_)) && self.shared.muted.load(Ordering::Acquire))
            || self.shared.stopped.load(Ordering::Acquire)
            || queue.items.len() >= MAX_EVENTS + usize::from(closing)
            || length > MAX_BYTES.saturating_sub(queue.bytes)
        {
            drop(queue);
            if let Item::Samples(chunk) = item {
                self.completed
                    .try_send(completion(chunk))
                    .map_err(|_| RdpError::AudioUnavailable)?;
            }
            return Ok(());
        }
        queue.bytes += length;
        queue.items.push_back(item);
        drop(queue);
        wake(&self.wake);
        Ok(())
    }

    pub(in crate::rdp) fn refresh_mute(&self) {
        wake(&self.wake);
    }
}

impl Drop for Playback {
    fn drop(&mut self) {
        self.shared.stopped.store(true, Ordering::Release);
        wake(&self.wake);
    }
}

fn completion(chunk: Chunk) -> Completion {
    let elapsed_ms = chunk
        .received
        .elapsed()
        .as_millis()
        .min(u128::from(u32::MAX)) as u32;
    Completion::Consumed {
        token: chunk.samples.token,
        elapsed_ms,
    }
}

fn run(shared: Arc<Shared>, reader: Wake, completed: mpsc::Sender<Completion>) {
    let mut device = Device::new(reader, shared.stopped.clone());
    let mut retry_at = None;
    while !shared.stopped.load(Ordering::Acquire) {
        let item = shared
            .queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .items
            .pop_front();
        let result = match item {
            Some(Item::Samples(mut chunk)) => {
                let length = chunk.samples.data.len();
                let result = if shared.muted.load(Ordering::Acquire) {
                    device.reset();
                    Ok(())
                } else if retry_at.is_some_and(|deadline| Instant::now() < deadline) {
                    Ok(())
                } else {
                    let format = chunk.samples.format;
                    apply_volume(&mut chunk.samples.data, format.channels, chunk.volume);
                    let result = device.play(format, &mut chunk.samples.data, &shared.muted);
                    if result.is_ok() {
                        retry_at = None;
                    }
                    result
                };
                let mut queue = shared.queue.lock().unwrap_or_else(|e| e.into_inner());
                queue.bytes -= length;
                drop(queue);
                // Only this worker may wait for completion capacity. Dropping
                // Playback drops the receiver and immediately releases the wait.
                if completed.blocking_send(completion(chunk)).is_err() {
                    break;
                }
                result
            }
            Some(Item::Close) => device.close(&shared.muted),
            None => device.wait(&shared.muted),
        };
        if result.is_err() && !shared.stopped.load(Ordering::Acquire) {
            device.reset();
            // Keep acknowledging audio during an outage. Retry only when new
            // samples arrive, and report the failure just once per outage.
            if retry_at.is_none() && completed.blocking_send(Completion::Unavailable).is_err() {
                break;
            }
            retry_at = Some(Instant::now() + Duration::from_secs(1));
        }
    }
}

fn apply_volume(data: &mut [u8], channels: u16, volume: [u16; 2]) {
    if volume == [u16::MAX; 2] {
        return;
    }
    // MS-RDPEA 2.2.2.2 specifies equal logarithmic steps and exact mute.
    // The software mixer uses a 60 dB range for nonzero volume settings.
    let gain = volume.map(|level| match level {
        0 => 0.0,
        _ => {
            let attenuation = 60.0 * f32::from(u16::MAX - level) / f32::from(u16::MAX - 1);
            10.0f32.powf(-attenuation / 20.0)
        }
    });
    for (index, bytes) in data.as_chunks_mut::<2>().0.iter_mut().enumerate() {
        let channel = if channels == 1 { 0 } else { index % 2 };
        let sample = f32::from(i16::from_le_bytes(*bytes));
        let scaled = (sample * gain[channel]).round();
        bytes.copy_from_slice(&(scaled as i16).to_le_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equal_server_volume_steps_have_equal_decibel_steps() {
        let amplitude = |level| {
            let mut bytes = i16::MAX.to_le_bytes();
            apply_volume(&mut bytes, 1, [level, 0]);
            f64::from(i16::from_le_bytes(bytes))
        };
        let [low, mid, high] = [0x8000, 0xa000, 0xc000].map(amplitude);
        assert!(0.0 < low && low < mid && mid < high && high < f64::from(i16::MAX));
        let step = |ratio: f64| 20.0 * ratio.log10();
        assert!((step(high / mid) - step(mid / low)).abs() < 0.02);
    }

    #[test]
    fn stereo_volume_preserves_channel_order_and_signed_extremes() {
        let mut bytes: Vec<_> = [i16::MIN, i16::MAX, 1000, -1000]
            .into_iter()
            .flat_map(i16::to_le_bytes)
            .collect();
        apply_volume(&mut bytes, 2, [u16::MAX, 0]);
        let values: Vec<_> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|b| i16::from_le_bytes([b[0], b[1]]))
            .collect();
        assert_eq!(values, [i16::MIN, 0, 1000, 0]);
    }

    #[test]
    fn mono_volume_does_not_alternate_between_left_and_right_settings() {
        let mut bytes: Vec<_> = [1000i16, -1000]
            .into_iter()
            .flat_map(i16::to_le_bytes)
            .collect();
        apply_volume(&mut bytes, 1, [0, u16::MAX]);
        assert_eq!(bytes, [0; 4]);
    }
}
