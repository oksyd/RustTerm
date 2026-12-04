use super::{RdpError, Result};
use std::{
    fs::{File, Metadata, OpenOptions},
    io,
    os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt},
    path::Path,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Stamp {
    pub(super) size: u64,
    device: u64,
    inode: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

impl Stamp {
    pub(super) fn from_metadata(metadata: &Metadata) -> Self {
        Self {
            size: metadata.len(),
            device: metadata.dev(),
            inode: metadata.ino(),
            modified: (metadata.mtime(), metadata.mtime_nsec()),
            changed: (metadata.ctime(), metadata.ctime_nsec()),
        }
    }
}

pub(super) fn open(path: &Path) -> Result<File> {
    // O_NONBLOCK prevents a selected FIFO from blocking before fstat.
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| RdpError::FileSelection)
}

pub(super) fn visit_names(file: &File, mut visit: impl FnMut(&str) -> Result<()>) -> Result<()> {
    let directory = rustix::fs::Dir::read_from(file).map_err(|_| RdpError::FileUnavailable)?;
    for entry in directory {
        let entry = entry.map_err(|_| RdpError::FileUnavailable)?;
        visit(
            entry
                .file_name()
                .to_str()
                .map_err(|_| RdpError::FileSelection)?,
        )?;
    }
    Ok(())
}

pub(super) fn open_child(parent: &File, name: &str) -> Result<File> {
    rustix::fs::openat(
        parent,
        name,
        rustix::fs::OFlags::RDONLY
            | rustix::fs::OFlags::CLOEXEC
            | rustix::fs::OFlags::NOFOLLOW
            | rustix::fs::OFlags::NONBLOCK,
        rustix::fs::Mode::empty(),
    )
    .map(File::from)
    .map_err(|_| RdpError::FileSelection)
}

pub(super) fn read_at(file: &File, bytes: &mut [u8], offset: u64) -> io::Result<usize> {
    file.read_at(bytes, offset)
}
