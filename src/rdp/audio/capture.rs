use super::{CaptureDevice, RdpError, Wake, wake, wake_pair};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
pub(in crate::rdp) enum Captured {
    Opened {
        generation: u64,
        available: bool,
    },
    Samples {
        generation: u64,
        data: Vec<u8>,
        transmission: CancellationToken,
        discontinuity: bool,
    },
    Failed,
}
pub(in crate::rdp) struct Capture {
    stopped: Arc<AtomicBool>,
    wake: Wake,
    pub events: mpsc::Receiver<Captured>,
}
impl Capture {
    pub fn new(
        request: rustrdp::CaptureRequest,
        allowed: Arc<AtomicBool>,
        locked: Arc<AtomicBool>,
        transmission: Arc<Mutex<CancellationToken>>,
        changing_format: bool,
    ) -> Result<Self, RdpError> {
        let (wake_socket, reader) = wake_pair().map_err(|_| RdpError::MicrophoneUnavailable)?;
        let stopped = Arc::new(AtomicBool::new(false));
        let stop = stopped.clone();
        let (tx, events) = mpsc::channel(8);
        std::thread::Builder::new()
            .name("rustterm-rdp-microphone".into())
            .spawn(move || {
                let mut device = CaptureDevice::new(reader, stop.clone());
                let mut opened = false;
                let mut discontinuity = true;
                let mut bytes = Vec::new();
                let mut buffered_epoch = transmission
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .clone();
                let packet_bytes =
                    request.frames as usize * usize::from(request.format.channels) * 2;
                if packet_bytes == 0 || packet_bytes > 256 * 1024 {
                    let _ = tx.blocking_send(Captured::Opened {
                        generation: request.generation,
                        available: false,
                    });
                    return;
                }
                let result = (|| -> Result<(), ()> {
                    if changing_format {
                        // MS-RDPEAI 3.2.5.3.2 confirms a negotiated wire format
                        // even while an existing stream is paused for privacy.
                        tx.blocking_send(Captured::Opened {
                            generation: request.generation,
                            available: true,
                        })
                        .map_err(|_| ())?;
                        opened = true;
                    }
                    while !stop.load(Ordering::Acquire) {
                        if locked.load(Ordering::Acquire) || !allowed.load(Ordering::Acquire) {
                            if !opened {
                                // A fresh AUDIN OPEN must receive a reply, even while
                                // capture is forbidden. A subsequent OPEN may retry.
                                return Err(());
                            }
                            device.reset();
                            bytes.clear();
                            discontinuity = true;
                            device.wait_for_capture_control()?;
                            continue;
                        }
                        if buffered_epoch.is_cancelled() {
                            // A mute followed immediately by unmute may have left old
                            // audio inside the OS endpoint as well as in our buffer.
                            device.reset();
                            bytes.clear();
                            discontinuity = true;
                            buffered_epoch = transmission
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .clone();
                            if buffered_epoch.is_cancelled() {
                                device.wait_for_capture_control()?;
                                continue;
                            }
                        }
                        let epoch = &buffered_epoch;
                        device.open_microphone(request.format)?;
                        if !opened {
                            // Device activation can outlive the permission under
                            // which it began, including a quick mute and unmute.
                            if epoch.is_cancelled()
                                || locked.load(Ordering::Acquire)
                                || !allowed.load(Ordering::Acquire)
                            {
                                return Err(());
                            }
                            tx.blocking_send(Captured::Opened {
                                generation: request.generation,
                                available: true,
                            })
                            .map_err(|_| ())?;
                            opened = true;
                        }
                        discontinuity |= device.read_microphone(&mut bytes)?;
                        if epoch.is_cancelled()
                            || locked.load(Ordering::Acquire)
                            || !allowed.load(Ordering::Acquire)
                        {
                            bytes.clear();
                            discontinuity = true;
                            continue;
                        }
                        send_packets(
                            &mut bytes,
                            packet_bytes,
                            request.generation,
                            epoch,
                            &mut discontinuity,
                            &tx,
                        )?;
                    }
                    Ok(())
                })();
                if result.is_err() && !stop.load(Ordering::Acquire) {
                    let event = if opened {
                        Captured::Failed
                    } else {
                        Captured::Opened {
                            generation: request.generation,
                            available: false,
                        }
                    };
                    let _ = tx.blocking_send(event);
                }
            })
            .map_err(|_| RdpError::Runtime)?;
        Ok(Self {
            stopped,
            wake: wake_socket,
            events,
        })
    }
    pub fn refresh(&self) {
        wake(&self.wake);
    }
}
impl Drop for Capture {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);
        wake(&self.wake);
    }
}

// Bound capture latency when the writer falls behind. Preserve the incomplete
// trailing PCM packet and reset the encoder after every dropped interval.
fn send_packets(
    bytes: &mut Vec<u8>,
    packet_bytes: usize,
    generation: u64,
    epoch: &CancellationToken,
    discontinuity: &mut bool,
    tx: &mpsc::Sender<Captured>,
) -> Result<(), ()> {
    let complete = bytes.len() / packet_bytes * packet_bytes;
    for packet in bytes[..complete].chunks_exact(packet_bytes) {
        match tx.try_reserve() {
            Ok(slot) => {
                slot.send(Captured::Samples {
                    generation,
                    data: packet.to_vec(),
                    transmission: epoch.clone(),
                    discontinuity: *discontinuity,
                });
                *discontinuity = false;
            }
            Err(mpsc::error::TrySendError::Full(_)) => {
                *discontinuity = true;
                break;
            }
            Err(mpsc::error::TrySendError::Closed(_)) => return Err(()),
        }
    }
    bytes.drain(..complete);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_paused_recording_acknowledges_a_format_change_without_opening_the_device() {
        let mut capture = Capture::new(
            rustrdp::CaptureRequest {
                generation: 8,
                frames: 320,
                format: rustrdp::AudioFormat {
                    channels: 1,
                    sample_rate: 16000,
                },
            },
            Arc::new(AtomicBool::new(true)),
            Arc::new(AtomicBool::new(true)),
            Arc::new(Mutex::new(CancellationToken::new())),
            true,
        )
        .unwrap();
        assert!(matches!(
            tokio::time::timeout(std::time::Duration::from_secs(2), capture.events.recv())
                .await
                .unwrap(),
            Some(Captured::Opened {
                generation: 8,
                available: true
            })
        ));
        capture.refresh();
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(50), capture.events.recv())
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn a_new_recording_request_while_muted_or_locked_gets_a_negative_open_reply() {
        for (mic_allowed, app_locked) in [(false, false), (true, true)] {
            let allowed = Arc::new(AtomicBool::new(mic_allowed));
            let locked = Arc::new(AtomicBool::new(app_locked));
            let mut capture = Capture::new(
                rustrdp::CaptureRequest {
                    generation: 3,
                    frames: 480,
                    format: rustrdp::AudioFormat {
                        channels: 1,
                        sample_rate: 48000,
                    },
                },
                allowed.clone(),
                locked.clone(),
                Arc::new(Mutex::new(CancellationToken::new())),
                false,
            )
            .unwrap();
            assert!(matches!(
                tokio::time::timeout(std::time::Duration::from_secs(2), capture.events.recv())
                    .await
                    .expect("OPEN must get an immediate answer even without a microphone"),
                Some(Captured::Opened {
                    generation: 3,
                    available: false
                })
            ));
            allowed.store(true, Ordering::Release);
            locked.store(false, Ordering::Release);
            capture.refresh();
            assert!(
                tokio::time::timeout(std::time::Duration::from_secs(2), capture.events.recv())
                    .await
                    .expect("a denied request cannot start recording later")
                    .is_none()
            );
        }
    }

    #[test]
    fn packets_keep_partial_samples_and_mark_a_gap_after_backpressure() {
        let (tx, mut rx) = mpsc::channel(1);
        let epoch = CancellationToken::new();
        let mut pcm = vec![0, 1, 2, 3, 4];
        let mut gap = true;
        send_packets(&mut pcm, 2, 7, &epoch, &mut gap, &tx).unwrap();
        assert_eq!(pcm, [4]);
        let Some(Captured::Samples {
            data,
            discontinuity,
            ..
        }) = rx.try_recv().ok()
        else {
            panic!("sample expected");
        };
        assert_eq!((data, discontinuity), (vec![0, 1], true));
        assert!(gap);
        pcm.push(5);
        send_packets(&mut pcm, 2, 7, &epoch, &mut gap, &tx).unwrap();
        let Some(Captured::Samples {
            data,
            discontinuity,
            transmission,
            ..
        }) = rx.try_recv().ok()
        else {
            panic!("sample expected");
        };
        epoch.cancel();
        assert!(transmission.is_cancelled());
        assert_eq!((data, discontinuity), (vec![4, 5], true));
        assert!(!gap);
    }
}
