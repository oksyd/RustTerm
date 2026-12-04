use super::*;
use std::{
    collections::HashSet,
    fs,
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, Mutex},
};

const MANIFEST: &str = "share/doc/rustterm/build-info.json";
const PACKAGE_FILES: &[&str] = &[
    "bin/rustterm",
    "build-info.json",
    "share/applications/io.rustterm.RustTerm.desktop",
    "share/icons/hicolor/scalable/apps/io.rustterm.RustTerm.svg",
    "share/doc/rustterm/LICENSE",
    "share/doc/rustterm/README.md",
    "share/doc/rustterm/alacritty_terminal-LICENSE-APACHE",
];
const INSTALLER: &str = include_str!("installer/install.py");

#[derive(Clone, Debug)]
pub struct Installation {
    prefix: PathBuf,
    kind: InstallKind,
    pending: Arc<Mutex<Option<super::portable::Prepared>>>,
}

#[derive(Clone, Copy, Debug)]
enum InstallKind {
    Linux {
        manifest_sha256: [u8; 32],
        debian: bool,
    },
    Portable(super::portable::Installed),
}

impl Installation {
    pub fn current() -> Result<Self> {
        Self::at_executable(&std::env::current_exe()?)
    }

    pub fn at_executable(executable: &Path) -> Result<Self> {
        if cfg!(all(windows, target_arch = "x86_64")) {
            let packaged_exe =
                matches!(option_env!("RUSTTERM_WINDOWS_PORTABLE_RELEASE"), Some("1"))
                    .then(std::env::current_exe)
                    .transpose()?;
            return Self::at_portable_executable(executable, packaged_exe.as_deref());
        }
        ensure!(
            cfg!(all(target_os = "linux", target_arch = "x86_64")),
            "Unsupported update platform"
        );
        ensure!(
            executable.is_absolute()
                && executable
                    .file_name()
                    .is_some_and(|name| name == "rustterm"),
            "Not an installed RustTerm executable"
        );
        let bin = executable.parent().context("No executable directory")?;
        ensure!(
            bin.file_name().is_some_and(|name| name == "bin"),
            "Install with install.sh to enable in-app updates"
        );
        let prefix = bin
            .parent()
            .context("No installation prefix")?
            .to_path_buf();
        let marker = read_bounded(File::open(prefix.join(MANIFEST))?, 16384)?;
        let manifest: serde_json::Value = serde_json::from_slice(&marker)?;
        if let Some(version) = manifest["version"].as_str() {
            ensure!(
                version == CURRENT_VERSION,
                "The installed version changed. Restart RustTerm before updating again."
            );
        }
        let installation = Self {
            prefix,
            kind: InstallKind::Linux {
                manifest_sha256: Sha256::digest(&marker).into(),
                debian: manifest["installation"] == "deb",
            },
            pending: Arc::default(),
        };
        installation.validate()?;
        Ok(installation)
    }

    pub fn executable(&self) -> PathBuf {
        self.prefix.join(if self.is_portable() {
            super::portable::BINARY
        } else {
            "bin/rustterm"
        })
    }

    pub fn is_debian(&self) -> bool {
        matches!(self.kind, InstallKind::Linux { debian: true, .. })
    }

    pub fn is_portable(&self) -> bool {
        matches!(self.kind, InstallKind::Portable(_))
    }

    pub(super) fn at_portable_executable(
        executable: &Path,
        packaged_exe: Option<&Path>,
    ) -> Result<Self> {
        ensure!(
            executable.is_absolute()
                && executable
                    .file_name()
                    .is_some_and(|name| name.eq_ignore_ascii_case(super::portable::BINARY)),
            "Not a portable RustTerm executable"
        );
        let prefix = executable
            .parent()
            .context("No executable directory")?
            .canonicalize()?;
        let installed = match packaged_exe {
            Some(running)
                if prefix.join(super::portable::BINARY).canonicalize()?
                    == running.canonicalize()? =>
            {
                super::portable::installed(&prefix, CURRENT_VERSION)?
            }
            _ => super::portable::Installed::Bundled(super::portable::validate_installation(
                &prefix,
                CURRENT_VERSION,
            )?),
        };
        Ok(Self {
            prefix,
            kind: InstallKind::Portable(installed),
            pending: Arc::default(),
        })
    }

    pub(super) fn prepare_portable(&self, package: &Path, version: &str) -> Result<()> {
        let InstallKind::Portable(installed) = self.kind else {
            bail!("A portable update requires a Windows installation");
        };
        let prepared = super::portable::prepare(&self.prefix, package, version, installed)?;
        *self.pending.lock().unwrap_or_else(|e| e.into_inner()) = Some(prepared);
        Ok(())
    }

    #[cfg(windows)]
    pub fn restart_portable(&self, config_dir: Option<&Path>) -> Result<()> {
        let args = config_dir.map_or_else(Vec::new, |path| {
            vec![
                std::ffi::OsString::from("--config-dir"),
                path.as_os_str().to_owned(),
            ]
        });
        self.handoff_portable(Some(&args))
    }

    /// Apply a prepared update after normal shutdown. The next launch opens the new version.
    #[cfg(windows)]
    pub fn apply_portable_on_exit(&self) -> Result<()> {
        self.handoff_portable(None)
    }

    #[cfg(windows)]
    fn handoff_portable(&self, restart_args: Option<&[std::ffi::OsString]>) -> Result<()> {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        let Some(prepared) = pending.take() else {
            ensure!(
                restart_args.is_none(),
                "No verified update is ready to install"
            );
            return Ok(());
        };
        if let Err(error) = super::windows::launch(&prepared, restart_args) {
            *pending = Some(prepared);
            return Err(error);
        }
        // The helper has opened a handle to this process and now owns cleanup.
        prepared.handoff();
        Ok(())
    }

    pub(super) fn validate(&self) -> Result<()> {
        let (manifest_sha256, debian) = match self.kind {
            InstallKind::Portable(installed) => {
                ensure!(
                    super::portable::installed(&self.prefix, CURRENT_VERSION)? == installed,
                    "The installed version changed. Restart RustTerm before updating again."
                );
                return Ok(());
            }
            InstallKind::Linux {
                manifest_sha256,
                debian,
            } => (manifest_sha256, debian),
        };
        ensure!(self.prefix != Path::new("/"), "Invalid installation prefix");
        let marker = self.prefix.join(MANIFEST);
        ensure!(
            fs::symlink_metadata(&marker)?.file_type().is_file(),
            "Invalid installation manifest"
        );
        let marker = read_bounded(File::open(marker)?, 16384)?;
        ensure!(
            <[u8; 32]>::from(Sha256::digest(&marker)) == manifest_sha256,
            "The installed version changed. Restart RustTerm before updating again."
        );
        let manifest: serde_json::Value = serde_json::from_slice(&marker)?;
        ensure!(
            (manifest["installation"] == "deb") == debian,
            "The installation method changed. Restart RustTerm before updating."
        );
        ensure!(
            manifest["platform"] == "linux-x86_64" && manifest["variant"] == "release",
            "Install a release package with install.sh to enable in-app updates"
        );
        ensure!(
            fs::symlink_metadata(self.executable())?
                .file_type()
                .is_file(),
            "Installed executable is not a regular file"
        );
        // The installer also validates every destination, owner, and directory
        // before its transaction. Check the prerequisites before downloading.
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if debian {
                ensure!(
                    self.prefix == Path::new("/usr"),
                    "Debian packages must be installed by APT under /usr"
                );
                for path in [
                    &self.prefix,
                    &self.executable(),
                    &self.prefix.join(MANIFEST),
                ] {
                    let metadata = fs::symlink_metadata(path)?;
                    ensure!(
                        metadata.uid() == 0 && metadata.mode() & 0o022 == 0,
                        "Debian installation files must be owned by root and not writable by other users"
                    );
                }
                return super::debian::validate_installed(CURRENT_VERSION);
            }
            let metadata = fs::metadata(&self.prefix)?;
            ensure!(
                metadata.uid() == rustix::process::geteuid().as_raw()
                    && metadata.mode() & 0o002 == 0,
                "Installation directory must be owned by this user and not writable by everyone"
            );
        }
        Ok(())
    }

    pub(super) fn install(&self, package: &Path) -> Result<()> {
        let InstallKind::Linux {
            manifest_sha256,
            debian: false,
        } = self.kind
        else {
            bail!("Only a Linux archive installation can be updated with install.py");
        };
        self.validate()?;
        // Execute our bundled installer, never scripts from a downloaded archive.
        fs::write(package.join("install.py"), INSTALLER)?;
        let status = Command::new("python3")
            .arg("-I")
            .arg(package.join("install.py"))
            .arg("--prefix")
            .arg(&self.prefix)
            .arg("--expected-manifest-sha256")
            .arg(
                manifest_sha256
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect::<String>(),
            )
            .stdin(Stdio::null())
            .output()
            .context("Could not run the installer; Python 3.11 or newer is required")?;
        ensure!(
            status.status.success(),
            "Installation failed: {}",
            String::from_utf8_lossy(&status.stderr).trim()
        );
        Ok(())
    }
}

pub(super) fn unpack(archive: &Path, staging: &Path, release: &Release) -> Result<PathBuf> {
    let root = release
        .archive
        .name
        .strip_suffix(".tar.gz")
        .context("Invalid archive name")?;
    let package = staging.join("package");
    fs::create_dir(&package)?;
    let decoder = flate2::read::GzDecoder::new(File::open(archive)?);
    // Bound the *decompressed* stream as well as individual files (tar padding
    // and extension headers must not provide a decompression-bomb loophole).
    let mut archive = tar::Archive::new(decoder.take(1024 * 1024 * 1024 + 1));
    let mut seen = HashSet::new();
    let mut total = 0u64;
    for (index, entry) in archive.entries()?.raw(true).enumerate() {
        ensure!(index < 64, "Too many archive entries");
        let mut entry = entry?;
        let path = entry.path()?.into_owned();
        ensure!(
            path.components()
                .all(|part| matches!(part, Component::Normal(_))),
            "Unsafe archive path"
        );
        let relative = path.strip_prefix(root).context("Unexpected archive root")?;
        let kind = entry.header().entry_type();
        ensure!(
            kind.is_file() || kind.is_dir(),
            "Archive links and special files are not allowed"
        );
        if kind.is_dir() {
            ensure!(entry.size() == 0, "Invalid archive directory");
            continue;
        }
        let relative = relative.to_str().context("Invalid archive filename")?;
        ensure!(
            PACKAGE_FILES.contains(&relative) || matches!(relative, "install.py" | "install.sh"),
            "Unexpected archive file: {relative}"
        );
        ensure!(seen.insert(relative.to_owned()), "Duplicate archive file");
        total = total
            .checked_add(entry.size())
            .context("Archive size overflow")?;
        ensure!(
            total <= 1024 * 1024 * 1024 && entry.size() <= MAX_ARCHIVE,
            "Unpacked archive exceeds size limit"
        );
        if !PACKAGE_FILES.contains(&relative) {
            continue;
        }
        let target = package.join(relative);
        fs::create_dir_all(target.parent().context("Invalid archive path")?)?;
        let mut output = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)?;
        let copied = std::io::copy(&mut entry, &mut output)?;
        ensure!(copied == entry.size(), "Truncated archive entry");
    }
    // Consume padding and the gzip trailer too, validating the decompressor's
    // checksum and enforcing the bound even after tar's end-of-archive marker.
    let mut decoder = archive.into_inner();
    std::io::copy(&mut decoder, &mut std::io::sink())?;
    ensure!(decoder.limit() > 0, "Unpacked archive exceeds size limit");
    ensure!(
        PACKAGE_FILES.iter().all(|name| seen.contains(*name)),
        "Release archive is missing required files"
    );
    let manifest: serde_json::Value = serde_json::from_slice(&read_bounded(
        File::open(package.join("build-info.json"))?,
        16384,
    )?)?;
    ensure!(
        manifest["platform"] == "linux-x86_64"
            && manifest["variant"] == "release"
            && manifest["version"] == release.version,
        "Release manifest does not match the selected version/platform"
    );
    let expected = parse_hash(
        manifest["binary_sha256"]
            .as_str()
            .context("Missing binary checksum")?,
    )?;
    let mut hash = Sha256::new();
    std::io::copy(&mut File::open(package.join("bin/rustterm"))?, &mut hash)?;
    ensure!(
        <[u8; 32]>::from(hash.finalize()) == expected,
        "Release executable checksum failed"
    );
    Ok(package)
}
