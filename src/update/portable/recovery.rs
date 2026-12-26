//! Bind each handoff to its verified plan and reclaim only finished or abandoned work.
use super::*;

// Receipts stay outside the staged payload. Older releases recorded them in cache.
pub(in crate::update) fn receipt_path(store: &Store, directory: &Path) -> Result<PathBuf> {
    let digest = Sha256::digest(directory.canonicalize()?.as_os_str().as_encoded_bytes());
    if store.is_legacy(directory) {
        return Ok(crate::config::cache_dir()?
            .join("portable-updates")
            .join(hex::encode(digest)));
    }
    store.check_stage(directory)?;
    Ok(store.root.join(format!("{}.receipt", hex::encode(digest))))
}

pub(in crate::update) fn record_handoff(prepared: &Prepared) -> Result<PathBuf> {
    let receipt = receipt_path(&prepared.store, prepared.directory.path())?;
    let parent = receipt.parent().context("No update state directory")?;
    fs::create_dir_all(parent)?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    temporary.write_all(&prepared.plan_sha256)?;
    temporary.as_file().sync_all()?;
    temporary.persist(&receipt)?;
    Ok(receipt)
}

pub(in crate::update) fn authorized_plan(directory: &Path, receipt: &Path) -> Result<Plan> {
    let receipt = read_bounded(File::open(receipt)?, 32)?;
    let plan = plan(directory)?;
    let digest = Sha256::digest(serde_json::to_vec(&plan)?);
    ensure!(
        receipt[..] == digest[..],
        "Update authorization does not match the staged plan"
    );
    Ok(plan)
}

fn cleanup_plan(directory: &Path, receipt: &Path) -> Result<Plan> {
    if receipt.try_exists()? {
        return authorized_plan(directory, receipt);
    }
    let prefix = directory.parent().context("No installation directory")?;
    let plan = plan(directory)?;
    let marker = plan.after.get(MANIFEST).context("Unregistered update")?;
    ensure!(
        plan.version == CURRENT_VERSION
            && validate_installation(prefix, CURRENT_VERSION)? == *marker
            && validate_installation(&directory.join("new"), CURRENT_VERSION)? == *marker,
        "Unknown legacy update"
    );
    // A legacy folder is recognized by its contents. Leave it alone if it
    // contains anything beyond the old helper's transaction files.
    for (folder, allowed) in [
        (
            directory.to_owned(),
            &[
                "backup",
                "new",
                "helper.exe",
                "helper.log",
                "helper.pid",
                "plan.json",
                "applying",
                "complete",
                "replacement",
                "restore",
            ][..],
        ),
        (directory.join("backup"), FILES),
        (directory.join("new"), FILES),
    ] {
        regular(&folder, true)?;
        for entry in fs::read_dir(&folder)? {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_str().context("Unknown update path")?;
            ensure!(
                allowed.contains(&name),
                "Unrelated files in update directory"
            );
            regular(
                &entry.path(),
                folder == directory && matches!(name, "new" | "backup"),
            )?;
        }
    }
    Ok(plan)
}

// Only a missing marker means preparation never reached that step.
fn has_marker(path: &Path) -> Result<bool> {
    match regular(path, false) {
        Ok(()) => Ok(true),
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
        {
            Ok(false)
        }
        Err(error) => Err(error),
    }
}

pub(in crate::update) fn cleanup_stage(
    store: &Store,
    directory: &Path,
    ensure_helper_exited: impl FnOnce(u32) -> Result<()>,
) -> Result<()> {
    let _lock = store.lock()?;
    let complete = has_marker(&directory.join("complete"))?;
    let applying = has_marker(&directory.join("applying"))?;
    if store.is_legacy(directory) && !complete && !applying {
        return Ok(());
    }
    let receipt = receipt_path(store, directory)?;
    // The parent holds the installation lock until the helper has published its PID.
    let pid = directory.join("helper.pid");
    if has_marker(&pid)? {
        ensure_helper_exited(fs::read_to_string(pid)?.parse()?)?;
    } else {
        ensure!(!complete && !applying, "Missing update helper PID");
    }
    if complete || applying {
        let plan = if store.is_legacy(directory) {
            cleanup_plan(directory, &receipt)?
        } else {
            authorized_plan(directory, &receipt)?
        };
        if plan.verify_files(&store.prefix, &plan.after).is_err() {
            ensure!(
                !complete && !plan.before.contains_key(MANIFEST),
                "Update is not committed"
            );
            plan.verify_files(&store.prefix, &plan.before)?;
        }
    }
    fs::remove_dir_all(directory)?;
    let _ = fs::remove_file(receipt);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn neighboring_standalone_plans_require_the_recorded_handoff_for_recovery_and_cleanup()
    -> Result<()> {
        let desktop = tempfile::tempdir()?;
        let stage = desktop.path().join(format!("{}example", PREFIX));
        let receipt = desktop.path().join("receipt");
        fs::create_dir(&stage)?;
        let mut plan = Plan {
            version: CURRENT_VERSION.to_owned(),
            before: [(BINARY.to_owned(), [1; 32])].into(),
            after: [(BINARY.to_owned(), [2; 32])].into(),
        };
        let encoded = serde_json::to_vec(&plan)?;
        fs::write(stage.join("plan.json"), &encoded)?;
        assert!(authorized_plan(&stage, &receipt).is_err());
        assert!(cleanup_plan(&stage, &receipt).is_err());
        fs::write(&receipt, Sha256::digest(encoded))?;
        assert!(cleanup_plan(&stage, &receipt).is_ok());
        plan.after.insert(BINARY.to_owned(), [3; 32]);
        fs::write(stage.join("plan.json"), serde_json::to_vec(&plan)?)?;
        assert!(authorized_plan(&stage, &receipt).is_err());
        assert!(cleanup_plan(&stage, &receipt).is_err());
        Ok(())
    }
}
