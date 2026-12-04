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
