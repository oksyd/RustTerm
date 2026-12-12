use super::{RdpError, Result};
use crate::config::RdpSharedFolder;
use std::sync::{Arc, atomic::AtomicBool};
use tokio::sync::mpsc;
pub(super) struct Root;
impl Root {
    pub fn open(_: std::path::PathBuf) -> Result<Self> {
        Err(RdpError::Unsupported("folder redirection on this platform"))
    }
}
pub(super) struct SharedDrives {
    pub completions: mpsc::Receiver<rustrdp::DriveCompletion>,
}
impl SharedDrives {
    pub fn new(_: &[RdpSharedFolder], _: Arc<AtomicBool>) -> Result<Self> {
        Err(RdpError::Unsupported("folder redirection on this platform"))
    }
    pub fn attach(
        &mut self,
        _: &mut rustrdp::Session,
        _: Root,
    ) -> rustrdp::Result<Vec<rustrdp::Event>> {
        Err(rustrdp::Error::Unsupported(
            "folder redirection on this platform",
        ))
    }
    pub fn synchronize(&mut self, _: &rustrdp::DriveList) -> Vec<(u32, RdpSharedFolder)> {
        Vec::new()
    }
    pub fn request(&self, _: rustrdp::DriveRequest) -> Result<()> {
        Err(RdpError::Unsupported("folder redirection on this platform"))
    }
}
