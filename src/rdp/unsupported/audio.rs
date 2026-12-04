//! Explicit capability rejection until a native audio backend is available.
#![allow(dead_code)]
use super::{RdpError, Result};
use std::sync::{Arc, atomic::AtomicBool};
use tokio::sync::mpsc;

pub(super) enum Completion {
    Consumed {
        token: rustrdp::AudioToken,
        elapsed_ms: u32,
    },
    Unavailable,
}
pub(super) struct Playback {
    pub completions: mpsc::Receiver<Completion>,
}
impl Playback {
    pub fn new(_: Arc<AtomicBool>) -> Result<Self> {
        Err(RdpError::AudioUnavailable)
    }
    pub fn refresh_mute(&self) {}
    pub fn push(&mut self, _: rustrdp::AudioEvent) -> Result<()> {
        Err(RdpError::AudioUnavailable)
    }
}

#[path = "capture.rs"]
mod capture;
pub(super) use capture::{Capture, Captured};
