use crate::rdp::{RdpError, Result};
use std::sync::{Arc, Mutex, atomic::AtomicBool};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
#[allow(
    dead_code,
    reason = "Unavailable capture devices never emit capture events"
)]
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
    pub events: mpsc::Receiver<Captured>,
}
impl Capture {
    pub fn new(
        _: rustrdp::CaptureRequest,
        _: Arc<AtomicBool>,
        _: Arc<AtomicBool>,
        _: Arc<Mutex<CancellationToken>>,
        _: bool,
    ) -> Result<Self> {
        Err(RdpError::MicrophoneUnavailable)
    }
    pub fn refresh(&self) {}
}
