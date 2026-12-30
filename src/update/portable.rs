//! Verified Windows ZIP payloads and replacement transactions. No downloaded code
//! runs during preparation; the existing executable supplies the update helper.
use super::*;
use crate::config::storage::FileLock;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    io::{Seek, SeekFrom},
    path::{Path, PathBuf},
};

// The packager and updater consume the same Cargo metadata contract.
include!(concat!(env!("OUT_DIR"), "/windows_release.rs"));
pub(super) const PREFIX: &str = ".rustterm-update-";

#[cfg(windows)]
mod cloud;
mod installation;
pub(super) mod recovery;
pub use installation::Installation;
mod store;
pub(super) use store::Store;

#[derive(Debug)]
pub(super) struct Prepared {
    pub(super) store: Store,
    pub(super) directory: tempfile::TempDir,
    pub(super) plan_sha256: [u8; 32],
    _lock: FileLock,
}
impl Prepared {
    pub(super) fn handoff(self) {
        let _ = self.directory.keep();
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Plan {
    pub(super) version: String,
    pub(super) before: BTreeMap<String, [u8; 32]>,
    pub(super) after: BTreeMap<String, [u8; 32]>,
}

pub(super) fn regular(path: &Path, directory: bool) -> Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    ensure!(
        if directory {
            metadata.is_dir()
        } else {
            metadata.is_file()
        },
        "Update paths must be regular files and directories"
    );
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            cloud::require_placeholder(path)?;
        }
    }
    Ok(())
}

pub(super) fn hash(path: &Path) -> Result<[u8; 32]> {
    regular(path, false)?;
    ensure!(
        fs::metadata(path)?.len() <= MAX_ARCHIVE,
        "Update file is too large"
    );
    Ok(sha256_reader(File::open(path)?.take(MAX_ARCHIVE + 1))?)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Installed {
    Bundled([u8; 32]),
    Standalone([u8; 32]),
}

pub(super) fn installed(prefix: &Path, version: &str) -> Result<Installed> {
    regular(prefix, true)?;
    match fs::symlink_metadata(prefix.join(MANIFEST)) {
        Ok(_) => {
            let (manifest, digest) = read_manifest(prefix)?;
            // build-info.json is a common filename on a shared desktop. Only a
            // release-shaped manifest or full ZIP layout claims the sidecars.
            if manifest.get("binary_sha256").is_some()
                || (manifest.get("platform").is_some() && manifest.get("variant").is_some())
                || FILES.iter().all(|name| prefix.join(name).exists())
            {
                validate_bundle(prefix, version, &manifest)?;
                return Ok(Installed::Bundled(digest));
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let executable = prefix.join(BINARY);
    let fingerprint = hash(&executable)?;
    validate_executable(&executable)?;
    Ok(Installed::Standalone(fingerprint))
}

pub(super) fn validate_installation(prefix: &Path, version: &str) -> Result<[u8; 32]> {
    regular(prefix, true)?;
    let (manifest, digest) = read_manifest(prefix)?;
    validate_bundle(prefix, version, &manifest)?;
    Ok(digest)
}

fn read_manifest(prefix: &Path) -> Result<(serde_json::Value, [u8; 32])> {
    let marker = prefix.join(MANIFEST);
    regular(&marker, false)?;
    let bytes = read_bounded(File::open(&marker)?, 16384)?;
    Ok((
        serde_json::from_slice(&bytes)?,
        Sha256::digest(bytes).into(),
    ))
}

fn validate_bundle(prefix: &Path, version: &str, manifest: &serde_json::Value) -> Result<()> {
    ensure!(
        manifest["platform"] == "windows-x86_64"
            && manifest["variant"] == "release"
            && manifest["version"] == version,
        "Extract an official Windows release ZIP to enable in-app updates"
    );
    let expected = parse_hash(
        manifest["binary_sha256"]
            .as_str()
            .context("Missing binary checksum")?,
    )?;
    ensure!(
        hash(&prefix.join(BINARY))? == expected,
        "Portable executable checksum failed"
    );
    validate_executable(&prefix.join(BINARY))?;
    for name in FILES {
        regular(&prefix.join(name), false)?;
    }
    Ok(())
}

fn validate_executable(path: &Path) -> Result<()> {
    let mut executable = File::open(path)?;
    let mut header = [0u8; 64];
    executable.read_exact(&mut header)?;
    ensure!(&header[..2] == b"MZ", "Expected a Windows executable");
    let offset = u32::from_le_bytes(header[60..64].try_into().unwrap());
    ensure!(
        (64..=1024 * 1024).contains(&offset),
        "Invalid Windows executable header"
    );
    executable.seek(SeekFrom::Start(u64::from(offset)))?;
    let mut signature = [0u8; 6];
    executable.read_exact(&mut signature)?;
    ensure!(
        &signature == b"PE\0\0\x64\x86",
        "Expected an x86_64 Windows executable"
    );
    Ok(())
}

pub(super) fn unpack(archive: &Path, staging: &Path, release: &Release) -> Result<PathBuf> {
    let root = release
        .archive
        .name
        .strip_suffix(".zip")
        .context("Invalid ZIP name")?;
    let package = staging.join("package");
    fs::create_dir(&package)?;
    let mut archive = zip::ZipArchive::new(File::open(archive)?)?;
    ensure!(archive.len() <= 16, "Too many ZIP entries");
    let mut seen = HashSet::new();
    let mut total = 0u64;
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index)?;
        ensure!(
            !entry.encrypted(),
            "Encrypted update ZIPs are not supported"
        );
        let name = std::str::from_utf8(entry.name_raw())
            .context("Invalid ZIP filename")?
            .to_owned();
        if entry.is_dir() {
            ensure!(
                name == format!("{root}/") && entry.size() == 0,
                "Unexpected ZIP directory"
            );
            continue;
        }
        let relative = name
            .strip_prefix(&format!("{root}/"))
            .context("Unexpected ZIP root")?;
        // Exact ASCII names also reject traversal, drive names, ADS, backslashes,
        // trailing dots/spaces, and case aliases on Windows.
        ensure!(FILES.contains(&relative), "Unexpected ZIP file");
        ensure!(seen.insert(relative.to_owned()), "Duplicate ZIP file");
        ensure!(
            entry
                .unix_mode()
                .is_none_or(|mode| matches!(mode & 0o170000, 0 | 0o100000)),
            "ZIP links and special files are not allowed"
        );
        let size = entry.size();
        total = total.checked_add(size).context("ZIP size overflow")?;
        ensure!(
            size <= MAX_ARCHIVE && total <= 1024 * 1024 * 1024,
            "Unpacked ZIP exceeds size limit"
        );
        let mut output = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(package.join(relative))?;
        let copied = std::io::copy(&mut (&mut entry).take(size + 1), &mut output)?;
        ensure!(copied == size, "Invalid ZIP entry size");
        output.sync_all()?;
    }
    ensure!(
        FILES.iter().all(|name| seen.contains(*name)),
        "ZIP is missing required files"
    );
    validate_installation(&package, &release.version)?;
    Ok(package)
}

fn copy_to(source: &Path, output: &mut File) -> Result<()> {
    regular(source, false)?;
    std::io::copy(&mut File::open(source)?, output)?;
    output.sync_all()?;
    Ok(())
}

fn copy_synced(source: &Path, destination: &Path) -> Result<()> {
    let mut output = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(destination)?;
    copy_to(source, &mut output)
}

fn replace_synced(directory: &Path, source: &Path, destination: &Path) -> Result<()> {
    // Preserve both verified copies for retries after an interrupted replacement.
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    copy_to(source, file.as_file_mut())?;
    match file.persist(destination) {
        Ok(_) => Ok(()),
        Err(error) if error.error.kind() == std::io::ErrorKind::CrossesDevices => {
            replace_on_destination_volume(error.file.path(), destination)
        }
        Err(error) => Err(error.error.into()),
    }
}

fn replace_on_destination_volume(source: &Path, destination: &Path) -> Result<()> {
    // Only a cross-volume install needs a sibling. Persist resets its hidden
    // attribute before the same-volume rename and drops the file on error.
    let parent = destination.parent().context("No installation directory")?;
    let mut file = tempfile::Builder::new()
        .prefix(".rustterm-")
        .suffix(".tmp")
        .make_in(parent, |path| {
            let mut options = fs::OpenOptions::new();
            #[cfg(windows)]
            {
                use std::os::windows::fs::OpenOptionsExt;
                use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_HIDDEN;
                options.attributes(FILE_ATTRIBUTE_HIDDEN);
            }
            options.create_new(true).write(true).open(path)
        })?;
    copy_to(source, file.as_file_mut())?;
    // Drop the temporary file immediately even if the caller keeps the error.
    file.persist(destination).map_err(|error| error.error)?;
    Ok(())
}

pub(super) fn prepare(
    store: &Store,
    package: &Path,
    version: &str,
    expected: Installed,
) -> Result<Prepared> {
    let prefix = &store.prefix;
    #[cfg(windows)]
    store.check_destination()?;
    let lock = store.lock()?;
    ensure!(
        installed(prefix, CURRENT_VERSION)? == expected,
        "The installed version changed before updating"
    );
    validate_installation(package, version)?;
    ensure!(
        Version::parse(version)?
            .cmp_precedence(&Version::parse(CURRENT_VERSION)?)
            .is_gt(),
        "Updates must be newer than the installed version"
    );
    let directory = tempfile::Builder::new()
        .prefix(PREFIX)
        .tempdir_in(&store.root)?;
    let new = directory.path().join("new");
    let backup = directory.path().join("backup");
    fs::create_dir(&new)?;
    fs::create_dir(&backup)?;
    let mut plan = Plan {
        version: version.into(),
        before: BTreeMap::new(),
        after: BTreeMap::new(),
    };
    // Keep the complete verified release inside the transaction. Only files
    // managed by this installation belong in its backup and replacement plan.
    for name in FILES {
        copy_synced(&package.join(name), &new.join(name))?;
    }
    let files = match expected {
        Installed::Bundled(_) => FILES,
        Installed::Standalone(_) => &[BINARY],
    };
    for name in files {
        copy_synced(&prefix.join(name), &backup.join(name))?;
        plan.before
            .insert((*name).into(), hash(&backup.join(name))?);
        plan.after.insert((*name).into(), hash(&new.join(name))?);
    }
    ensure!(
        installed(&backup, CURRENT_VERSION)? == expected,
        "The installed version changed while preparing the update"
    );
    copy_synced(&backup.join(BINARY), &directory.path().join("helper.exe"))?;
    let mut output = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(directory.path().join("plan.json"))?;
    let encoded = serde_json::to_vec(&plan)?;
    output.write_all(&encoded)?;
    output.sync_all()?;
    Ok(Prepared {
        store: store.clone(),
        directory,
        plan_sha256: Sha256::digest(encoded).into(),
        _lock: lock,
    })
}

impl Plan {
    #[cfg(any(windows, test))]
    fn files(&self) -> &'static [&'static str] {
        if self.before.contains_key(MANIFEST) {
            FILES
        } else {
            &[BINARY]
        }
    }

    #[cfg(any(windows, test))]
    pub(super) fn verify_files(
        &self,
        prefix: &Path,
        expected: &BTreeMap<String, [u8; 32]>,
    ) -> Result<()> {
        for name in self.files() {
            ensure!(
                hash(&prefix.join(name))? == expected[*name],
                "Update file checksum changed"
            );
        }
        Ok(())
    }
}

#[cfg(any(windows, test))]
pub(super) fn plan(directory: &Path) -> Result<Plan> {
    regular(directory, true)?;
    ensure!(
        directory
            .file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|s| s.starts_with(PREFIX)),
        "Invalid update directory"
    );
    regular(&directory.join("plan.json"), false)?;
    let plan: Plan = serde_json::from_slice(&read_bounded(
        File::open(directory.join("plan.json"))?,
        16384,
    )?)?;
    let files = plan.files();
    ensure!(
        plan.before.len() == files.len()
            && plan.after.len() == files.len()
            && files
                .iter()
                .all(|name| plan.before.contains_key(*name) && plan.after.contains_key(*name)),
        "Invalid update file list"
    );
    Ok(plan)
}

// Older bundles installed the manifest last and did not record a handoff in
// the user cache. Once the new image runs, only that manifest can be pending.
#[cfg(any(windows, test))]
pub(super) fn finish_legacy_bundle(directory: &Path, running_version: &str) -> Result<()> {
    let prefix = directory.parent().context("No installation directory")?;
    let plan = plan(directory)?;
    let before = plan.before.get(MANIFEST).context("Not a bundled update")?;
    let marker = prefix.join(MANIFEST);
    ensure!(
        plan.version == running_version && hash(&marker)? == *before,
        "Unknown legacy update"
    );
    let old: serde_json::Value =
        serde_json::from_slice(&read_bounded(File::open(&marker)?, 16384)?)?;
    let old_version = old["version"]
        .as_str()
        .context("Missing installed version")?;
    ensure!(
        validate_installation(&directory.join("backup"), old_version)? == *before,
        "Unknown installed bundle"
    );
    let new = directory.join("new");
    ensure!(
        validate_installation(&new, running_version)? == plan.after[MANIFEST],
        "Unknown staged bundle"
    );
    plan.verify_files(&new, &plan.after)?;
    for name in FILES.iter().copied().filter(|name| *name != MANIFEST) {
        ensure!(
            hash(&prefix.join(name))? == plan.after[name],
            "The new bundle is incomplete"
        );
    }
    let bytes = read_bounded(File::open(new.join(MANIFEST))?, 16384)?;
    ensure!(
        Sha256::digest(&bytes)[..] == plan.after[MANIFEST],
        "Manifest changed"
    );
    let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
    temporary.write_all(&bytes)?;
    temporary.as_file().sync_all()?;
    temporary.persist(marker)?;
    Ok(())
}

#[cfg(any(windows, test))]
pub(super) fn rollback(store: &Store, directory: &Path, plan: &Plan) -> Result<()> {
    store.check_stage(directory)?;
    let prefix = &store.prefix;
    // Validate all backups before replacing any destination.
    regular(&directory.join("backup"), true)?;
    plan.verify_files(&directory.join("backup"), &plan.before)?;
    if plan.before.contains_key(MANIFEST) {
        validate_installation(&directory.join("backup"), CURRENT_VERSION)?;
        let marker = hash(&prefix.join(MANIFEST))?;
        ensure!(
            marker == plan.before[MANIFEST] || marker == plan.after[MANIFEST],
            "Installed release manifest does not match this update"
        );
    }
    // Rollback can also follow a committed replacement if the new process fails
    // to start. Keep recovery enabled if rollback itself is interrupted.
    File::create(directory.join("applying"))?.sync_all()?;
    if directory.join("complete").try_exists()? {
        fs::remove_file(directory.join("complete"))?;
    }
    for name in plan.files().iter().rev() {
        let destination = prefix.join(name);
        let current = hash(&destination)?;
        if current == plan.before[*name] {
            continue;
        }
        ensure!(
            current == plan.after[*name],
            "An installation file changed during rollback; backups were preserved"
        );
        replace_synced(
            directory,
            &directory.join("backup").join(name),
            &destination,
        )?;
    }
    if directory.join("applying").try_exists()? {
        fs::remove_file(directory.join("applying"))?;
    }
    Ok(())
}

#[cfg(test)]
fn apply(prepared: &Prepared) -> Result<()> {
    let directory = prepared.directory.path();
    apply_with(&prepared.store, directory, &plan(directory)?, |_| Ok(()))
}

#[cfg(any(windows, test))]
pub(super) fn apply_with(
    store: &Store,
    directory: &Path,
    plan: &Plan,
    mut before_replace: impl FnMut(usize) -> Result<()>,
) -> Result<()> {
    store.check_stage(directory)?;
    let prefix = &store.prefix;
    if directory.join("applying").try_exists()? {
        rollback(store, directory, plan)?;
    }
    regular(&directory.join("new"), true)?;
    plan.verify_files(prefix, &plan.before)?;
    plan.verify_files(&directory.join("new"), &plan.after)?;
    if plan.before.contains_key(MANIFEST) {
        validate_installation(prefix, CURRENT_VERSION)?;
    }
    validate_installation(&directory.join("new"), &plan.version)?;
    File::create(directory.join("applying"))?.sync_all()?;
    let replace = (|| -> Result<()> {
        for (index, name) in plan.files().iter().enumerate() {
            before_replace(index)?;
            replace_synced(
                directory,
                &directory.join("new").join(name),
                &prefix.join(name),
            )?;
        }
        plan.verify_files(prefix, &plan.after)?;
        File::create(directory.join("complete"))?.sync_all()?;
        fs::remove_file(directory.join("applying"))?;
        Ok(())
    })();
    if let Err(error) = replace {
        rollback(store, directory, plan).context(format!("Update failed ({error}); rollback could not finish. Backups are preserved in the update directory"))?;
        return Err(error).context("Update failed; the previous version was restored");
    }
    Ok(())
}

#[cfg(test)]
mod tests;
