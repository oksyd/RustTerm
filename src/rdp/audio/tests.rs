use super::*;

#[test]
fn muted_session_opens_and_closes_without_an_audio_endpoint() {
    let muted = Arc::new(AtomicBool::new(true));
    let mut playback = Playback::new(muted).expect("start muted audio worker");
    playback
        .push(rustrdp::AudioEvent::Volume { left: 0, right: 42 })
        .unwrap();
    playback.refresh_mute();
    playback.push(rustrdp::AudioEvent::Close).unwrap();
    assert!(matches!(
        playback.completions.try_recv(),
        Err(tokio::sync::mpsc::error::TryRecvError::Empty)
    ));
}

#[test]
#[ignore = "requires a Windows default audio output"]
fn default_endpoint_plays_pcm_drains_on_close_and_discards_when_muted() {
    let (event, worker_event) = wake_pair().unwrap();
    let mut device = Device::new(worker_event, Arc::new(AtomicBool::new(false)));
    let muted = AtomicBool::new(false);
    let stereo = AudioFormat {
        sample_rate: 44100,
        channels: 2,
    };
    // 441 Hz, left channel only. A loopback capture can identify this stream.
    let samples: Vec<_> = (0..4410)
        .flat_map(|i| [if i % 100 < 50 { 1200i16 } else { -1200 }, 0])
        .flat_map(i16::to_le_bytes)
        .collect();
    for _ in 0..6 {
        device.play(stereo, &mut samples.clone(), &muted).unwrap();
    }
    device.close(&muted).unwrap();

    let mono = AudioFormat {
        sample_rate: 8000,
        channels: 1,
    };
    let mut tail = vec![0; 8000 * 2];
    device.play(mono, &mut tail, &muted).unwrap();
    muted.store(true, Ordering::Release);
    wake(&event);
    device.close(&muted).unwrap();
    assert!(device.wave.is_none());
}

#[tokio::test]
#[ignore = "requires a Windows default microphone and recording permission"]
async fn default_microphone_emits_pcm_and_restarts_cleanly_after_unlock() {
    use std::{sync::Mutex, time::Duration};
    use tokio::time::timeout;
    use tokio_util::sync::CancellationToken;

    let locked = Arc::new(AtomicBool::new(false));
    let epoch = Arc::new(Mutex::new(CancellationToken::new()));
    let mut capture = Capture::new(
        rustrdp::CaptureRequest {
            generation: 12,
            frames: 320,
            format: AudioFormat {
                sample_rate: 16000,
                channels: 1,
            },
        },
        Arc::new(AtomicBool::new(true)),
        locked.clone(),
        epoch.clone(),
        false,
    )
    .unwrap();
    let deadline = Duration::from_secs(5);
    assert!(matches!(
        timeout(deadline, capture.events.recv()).await.unwrap(),
        Some(Captured::Opened {
            generation: 12,
            available: true
        })
    ));
    let (before_lock, gap) = next_microphone_packet(&mut capture).await;
    assert!(gap && !before_lock.is_cancelled());

    locked.store(true, Ordering::Release);
    epoch.lock().unwrap().cancel();
    capture.refresh();
    assert!(before_lock.is_cancelled());
    // Queued samples captured before locking carry the revoked transmission
    // token. No fresh audio should arrive while the workspace stays locked.
    timeout(deadline, async {
        while let Ok(event) = timeout(Duration::from_millis(150), capture.events.recv()).await {
            assert!(matches!(event, Some(Captured::Samples { transmission, .. }) if transmission.is_cancelled()));
        }
    })
    .await
    .unwrap();

    let resumed = CancellationToken::new();
    *epoch.lock().unwrap() = resumed.clone();
    locked.store(false, Ordering::Release);
    capture.refresh();
    let (after_unlock, gap) = next_microphone_packet(&mut capture).await;
    assert!(gap && !after_unlock.is_cancelled());
    resumed.cancel();
    assert!(after_unlock.is_cancelled());
}

async fn next_microphone_packet(
    capture: &mut Capture,
) -> (tokio_util::sync::CancellationToken, bool) {
    let sample = tokio::time::timeout(std::time::Duration::from_secs(5), capture.events.recv())
        .await
        .expect("timed out waiting for microphone data");
    let Some(Captured::Samples {
        generation,
        data,
        transmission,
        discontinuity,
    }) = sample
    else {
        panic!("expected PCM");
    };
    assert_eq!((generation, data.len()), (12, 640));
    (transmission, discontinuity)
}
