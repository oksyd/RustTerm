use super::*;
use rustix::fs::{self, AtFlags, Mode, OFlags};
use std::os::unix::{
    ffi::OsStrExt,
    fs::{FileExt, MetadataExt},
};

pub(super) struct Directory(File);

impl Directory {
    const FLAGS: OFlags = OFlags::RDONLY
        .union(OFlags::CLOEXEC)
        .union(OFlags::DIRECTORY)
        .union(OFlags::NOFOLLOW);

    pub(super) fn open(path: &Path) -> Result<Self> {
        ensure!(
            path.is_absolute(),
            "{}",
            tr(key::CONNECTIONS_FILE_SELECTIONS_MUST_USE_ABSOLUTE_PATHS)
        );
        let mut dir = fs::open("/", Self::FLAGS, Mode::empty())?;
        for component in path.components() {
            match component {
                std::path::Component::RootDir | std::path::Component::CurDir => (),
                std::path::Component::Normal(name) => {
                    dir = fs::openat(&dir, name, Self::FLAGS, Mode::empty())
                        .context(tr(key::CONNECTIONS_CANNOT_SAFELY_OPEN_THE_DIRECTORY_WITHOUT_FOLLOWING_SYMBOLIC_LINKS))?;
                }
                _ => bail!(tr(
                    key::CONNECTIONS_FILE_PATHS_CANNOT_CONTAIN_PARENT_DIRECTORY_COMPONENTS
                )),
            }
        }
        Ok(Self(dir.into()))
    }

    pub(super) fn create_private_dir(&self, name: &OsStr) -> Result<Self> {
        fs::mkdirat(&self.0, name, Mode::RWXU)?;
        self.open_private_dir(name).inspect_err(|_| {
            // Only remove an empty directory, even if its entry changed meanwhile.
            let _ = self.remove_dir(name);
        })
    }

    fn open_private_dir(&self, name: &OsStr) -> Result<Self> {
        let dir = File::from(fs::openat(&self.0, name, Self::FLAGS, Mode::empty())?);
        let meta = dir.metadata()?;
        ensure!(
            meta.mode() & 0o077 == 0 && meta.uid() == rustix::process::geteuid().as_raw(),
            "{}",
            tr(key::CONNECTIONS_ZMODEM_PRIVATE_DIRECTORY_REQUIRED)
        );
        Ok(Self(dir))
    }

    pub(super) fn create_file(&self, name: &OsStr) -> Result<File> {
        Ok(fs::openat(
            &self.0,
            name,
            OFlags::WRONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::EXCL | OFlags::CREATE,
            Mode::RUSR | Mode::WUSR,
        )?
        .into())
    }

    pub(super) fn exists(&self, name: &OsStr) -> Result<bool> {
        match fs::statat(&self.0, name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(_) => Ok(true),
            Err(rustix::io::Errno::NOENT) => Ok(false),
            Err(error) => Err(error.into()),
        }
    }

    pub(super) fn open_source(&self, name: &OsStr) -> Result<File> {
        let fd: File = fs::openat(
            &self.0,
            name,
            OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
            Mode::empty(),
        )?
        .into();
        let meta = fd.metadata()?;
        ensure!(
            meta.is_file() && meta.nlink() == 1,
            "{}",
            tr(key::CONNECTIONS_ZMODEM_ACCEPTS_ONLY_REGULAR_FILES_NOT_SYMBOLIC_LINKS_OR_HARD)
        );
        Ok(fd)
    }

    pub(super) fn publish(&self, name: &OsStr, dest: &Self) -> Result<()> {
        #[cfg(target_os = "linux")]
        match fs::renameat_with(&self.0, name, &dest.0, name, fs::RenameFlags::NOREPLACE) {
            Ok(()) => return Ok(()),
            Err(
                rustix::io::Errno::INVAL | rustix::io::Errno::NOSYS | rustix::io::Errno::OPNOTSUPP,
            ) => (),
            Err(error) => return Err(error.into()),
        }
        // linkat refuses an existing name. Drop removes the private staging link.
        Ok(fs::linkat(&self.0, name, &dest.0, name, AtFlags::empty())?)
    }

    pub(super) fn remove_file(&self, name: &OsStr) -> Result<()> {
        Ok(fs::unlinkat(&self.0, name, AtFlags::empty())?)
    }

    pub(super) fn remove_dir(&self, name: &OsStr) -> Result<()> {
        Ok(fs::unlinkat(&self.0, name, AtFlags::REMOVEDIR)?)
    }

    pub(super) fn sync(&self) -> Result<()> {
        Ok(self.0.sync_all()?)
    }
}

pub(super) fn name_bytes(name: &OsStr) -> Result<Vec<u8>> {
    Ok(name.as_bytes().to_vec())
}
pub(super) fn local_name(name: &[u8]) -> Result<OsString> {
    Ok(OsStr::from_bytes(name).to_owned())
}
pub(super) fn same_name(a: &[u8], b: &[u8]) -> bool {
    a == b
}
pub(super) fn read_at(file: &File, buffer: &mut [u8], offset: u64) -> std::io::Result<usize> {
    file.read_at(buffer, offset)
}
