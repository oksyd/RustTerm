#!/usr/bin/env python3
"""Atomic per-file installation with rollback and recovery of interrupted transactions.

Configuration and OS credentials are outside the managed file list.
"""

import argparse
import contextlib
import fcntl
import hashlib
import json
import os
from pathlib import Path
import shutil
import signal
import stat
import subprocess
import sys
import tempfile
import uuid


DESKTOP = "share/applications/io.rustterm.RustTerm.desktop"
ICON = "share/icons/hicolor/scalable/apps/io.rustterm.RustTerm.svg"
DESKTOP_FILES = {name.removeprefix("share/"): name for name in (DESKTOP, ICON)}
REGISTRATION = "share/rustterm/desktop.json"
MANIFEST = "share/doc/rustterm/build-info.json"
FILES = {
    "bin/rustterm": ("bin/rustterm", 0o755),
    DESKTOP: (DESKTOP, 0o644),
    ICON: (ICON, 0o644),
    "share/doc/rustterm/LICENSE": ("share/doc/rustterm/LICENSE", 0o644),
    "share/doc/rustterm/README.md": ("share/doc/rustterm/README.md", 0o644),
    "share/doc/rustterm/alacritty_terminal-LICENSE-APACHE": ("share/doc/rustterm/alacritty_terminal-LICENSE-APACHE", 0o644),
    MANIFEST: ("build-info.json", 0o644),
}
# Old installers included the local patch notice in their transaction journals.
# Accept that fixed path for recovery, but do not require it in new packages or
# remove a notice left by an older completed installation.
RECOVERABLE_FILES = frozenset(FILES) | {REGISTRATION, "share/doc/rustterm/THIRD_PARTY_PATCHES.md"}
JOURNAL = ".rustterm-install-transaction.json"


def user_install(prefix):
    home = Path(os.environ.get("HOME", ""))
    return home.is_absolute() and prefix == (home / ".local").resolve()


def desktop_data_home(prefix):
    # The in-app updater passes --prefix even for a default installation.
    data = Path(os.environ.get("XDG_DATA_HOME", ""))
    if not data.is_absolute() or not user_install(prefix):
        return None
    return None if data.resolve() == prefix / "share" else data


def sync_directory(path):
    fd = os.open(path, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def regular_file(path):
    info = path.lstat()
    if not stat.S_ISREG(info.st_mode):
        raise ValueError(f"Expected a regular file, not a symlink: {path}")
    return info


def safe_directory(path, *, create=True, mode=0o755):
    if create:
        path.mkdir(mode=mode, parents=True, exist_ok=True)
    info = path.lstat()
    if not stat.S_ISDIR(info.st_mode):
        raise ValueError(f"Installation path must be a directory, not a symlink: {path}")
    if info.st_uid != os.geteuid():
        raise ValueError(f"Installation directory must be owned by the current user: {path}")
    # A user may deliberately share their directories with their group (umask
    # 0002). Preserve that policy instead of chmod'ing existing directories.
    if info.st_mode & 0o002:
        raise ValueError(f"Installation directory must not be writable by everyone: {path}")


def destination(prefix, relative, *, create=True):
    path = prefix / relative
    # Reject redirected application subdirectories before modifying anything through them.
    directory = prefix
    for part in Path(relative).parts[:-1]:
        directory /= part
        safe_directory(directory, create=create)
    if path.exists() or path.is_symlink():
        info = regular_file(path)
        if info.st_uid != os.geteuid():
            raise ValueError(f"Installed file is owned by another user: {path}")
    return path


def desktop_text(source, executable):
    # Exec quoting is distinct from the Desktop Entry string-value escaping layer.
    escaped = "".join("\\" + c if c in '\\"`$' else c for c in str(executable).replace("%", "%%"))
    escaped = escaped.replace("\\", "\\\\")
    if source.count("Exec=rustterm\n") != 1:
        raise ValueError("Package desktop entry must contain exactly one Exec=rustterm line")
    return source.replace("Exec=rustterm\n", 'Exec="' + escaped + '"\n')


def owns_launcher(root, relative, prefix):
    if not (root / relative).is_file():
        return False
    launcher = destination(root, relative)
    expected = desktop_text("Exec=rustterm\n", prefix / "bin/rustterm").strip().encode()
    with launcher.open("rb") as source:
        return expected in source.read(16_384).splitlines()


def installation_files(prefix, data_home, uninstall):
    """Map each managed destination to its source, or None for removal."""
    previous = None
    if (prefix / REGISTRATION).is_file():
        previous = read_registration(destination(prefix, REGISTRATION, create=False))
        if previous is None:
            raise ValueError("Invalid desktop installation record")
    if uninstall and previous is None and not (prefix / MANIFEST).is_file():
        return {}
    files = {name: None if uninstall else source for name, source in FILES.items()}
    if uninstall and previous is not None:
        # Only the last successful installation identifies files to retire.
        for name in DESKTOP_FILES.values():
            del files[name]
        files[REGISTRATION] = None
        return files
    if previous is not None:
        check_migration(previous, data_home or prefix / "share")
    if data_home is not None:
        legacy = previous is None and owns_launcher(prefix, DESKTOP, prefix)
        if not uninstall or data_home.exists():
            safe_directory(data_home, create=not uninstall, mode=0o700)
        managed = not uninstall or owns_launcher(data_home, DESKTOP.removeprefix("share/"), prefix)
        for relative, original in DESKTOP_FILES.items():
            source = files.pop(original)
            if legacy and (prefix / original).is_file():
                files[original] = None
            if managed and (not uninstall or (data_home / relative).is_file()):
                files[relative] = source
    if not uninstall and (previous is not None or user_install(prefix)):
        # Stage last, after both desktop files have been rendered and hashed.
        files[REGISTRATION] = (None, 0o600)
    return files


def file_digest(path):
    with path.open("rb") as source:
        return hashlib.file_digest(source, "sha256").hexdigest()


def read_registration(path):
    info = regular_file(path)
    if info.st_size > 65_536 or info.st_uid != os.geteuid() or info.st_mode & 0o077:
        return None
    try:
        record = json.loads(path.read_bytes())
        root = Path(record["data_home"])
        digests = record["files"]
        if not isinstance(digests, dict) or digests.keys() != DESKTOP_FILES.keys():
            return None
        if not root.is_absolute() or ".." in root.parts:
            return None
        return root, digests
    except (OSError, KeyError, TypeError, ValueError):
        return None


def check_migration(previous, current):
    root, digests = previous
    if root == current.resolve() or not current.exists():
        return
    # The user may have moved the entire data directory, including our files.
    safe_directory(current, create=False)
    for relative in DESKTOP_FILES:
        if (current / relative).exists():
            target = destination(current, relative, create=False)
            if file_digest(target) != digests[relative]:
                raise ValueError(f"Another desktop file already exists: {target}")


def retire_desktop(prefix, transaction_id, current):
    """Only remove unmodified files recorded by the previous installation."""
    _, _, backup = transaction_paths(prefix, {"relative": REGISTRATION}, transaction_id)
    registration = read_registration(backup)
    if registration is None:
        return set()
    root, digests = registration
    try:
        if root.resolve() != root:
            return set()
        safe_directory(root, create=False)
        if current is not None and root.samefile(current):
            return set()
    except (OSError, ValueError, RuntimeError):
        return set()
    applications = set()
    for relative in DESKTOP_FILES:
        try:
            target = destination(root, relative, create=False)
            if file_digest(target) != digests[relative]:
                continue
        except (OSError, ValueError):
            continue
        target.unlink()
        sync_directory(target.parent)
        if target.suffix == ".desktop":
            applications.add(target.parent)
    return applications


def stage_file(staged, package, prefix, payload, registration):
    source, mode = payload
    with staged.open("xb") as output:
        os.fchmod(output.fileno(), mode)
        if source is None:
            output.write(json.dumps(registration).encode())
        elif source == DESKTOP:
            text = desktop_text((package / source).read_text(encoding="utf-8"), prefix / "bin/rustterm")
            output.write(text.encode("utf-8"))
        else:
            with (package / source).open("rb") as source_file:
                shutil.copyfileobj(source_file, output)
        output.flush()
        os.fsync(output.fileno())
    if source in DESKTOP_FILES.values():
        registration["files"][source.removeprefix("share/")] = file_digest(staged)


def write_journal(prefix, journal):
    descriptor, temporary = tempfile.mkstemp(prefix=".rustterm-journal-", dir=prefix)
    try:
        with os.fdopen(descriptor, "w", encoding="utf-8") as output:
            json.dump(journal, output)
            output.flush()
            os.fsync(output.fileno())
        os.replace(temporary, prefix / JOURNAL)
        sync_directory(prefix)
    finally:
        Path(temporary).unlink(missing_ok=True)


def transaction_paths(prefix, item, transaction_id, data_home=None):
    relative = item["relative"]
    if relative in DESKTOP_FILES and data_home is not None:
        target = destination(data_home, relative)
    elif relative in RECOVERABLE_FILES:
        target = destination(prefix, relative)
    else:
        raise ValueError("Invalid installation recovery record")
    # Recovery paths are generated from fixed file names, never taken verbatim from JSON.
    suffix = f".rustterm-{transaction_id}-{target.name}"
    return target, target.with_name(suffix + ".new"), target.with_name(suffix + ".old")


def recover(prefix):
    path = prefix / JOURNAL
    if not path.exists() and not path.is_symlink():
        return set()
    regular_file(path)
    if path.stat().st_size > 16_384:
        raise ValueError("Installation recovery record is too large")
    journal = json.loads(path.read_text(encoding="utf-8"))
    transaction_id = str(uuid.UUID(journal["id"]))
    if journal["state"] not in {"prepared", "committed"}:
        raise ValueError("Invalid installation recovery state")
    data_home = None
    if "data_home" in journal:
        data_home = desktop_data_home(prefix)
        if data_home is None or str(data_home) != journal["data_home"]:
            raise ValueError("Restore the original XDG_DATA_HOME to recover the interrupted installation")
        safe_directory(data_home, create=False)
    if len(journal["files"]) > len(RECOVERABLE_FILES) + len(DESKTOP_FILES):
        raise ValueError("Invalid installation recovery file count")
    for item in reversed(journal["files"]):
        target, staged, backup = transaction_paths(prefix, item, transaction_id, data_home)
        if journal["state"] == "prepared":
            if item["existed"]:
                # Keep backups until journal removal, making recovery itself repeatable.
                regular_file(backup)
                staged.unlink(missing_ok=True)
                os.link(backup, staged, follow_symlinks=False)
                os.replace(staged, target)
            else:
                target.unlink(missing_ok=True)
            sync_directory(target.parent)
    # The old registration remains backed up until cleanup completes. Replaying
    # a committed transaction after an interruption is safe.
    applications = set()
    if journal["state"] == "committed" and any(
        item["relative"] == REGISTRATION and item["existed"] for item in journal["files"]
    ):
        current = (data_home or prefix / "share") if (prefix / REGISTRATION).exists() else None
        applications = retire_desktop(prefix, transaction_id, current)
    # Once recovery/commit is durable, backup removal is only housekeeping.
    path.unlink()
    sync_directory(prefix)
    for item in journal["files"]:
        _, staged, backup = transaction_paths(prefix, item, transaction_id, data_home)
        staged.unlink(missing_ok=True)
        backup.unlink(missing_ok=True)
    return applications


def install(package, prefix, uninstall=False, expected_manifest_sha256=None):
    safe_directory(prefix)
    lock_path = prefix / ".rustterm-install.lock"
    descriptor = os.open(lock_path, os.O_CREAT | os.O_RDWR | os.O_NOFOLLOW, 0o600)
    with os.fdopen(descriptor, "r+b") as lock:
        lock_info = os.fstat(lock.fileno())
        if not stat.S_ISREG(lock_info.st_mode) or lock_info.st_uid != os.geteuid():
            raise ValueError("Installation lock is not an owned regular file")
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        applications = recover(prefix)
        if expected_manifest_sha256 is not None:
            # In-app updates pin the installation they inspected. Check under
            # the installer lock so a stale download cannot overwrite a newer
            # installation made by another process while it was downloading.
            marker = prefix / MANIFEST
            regular_file(marker)
            if marker.stat().st_size > 16_384:
                raise ValueError("Installed manifest is too large")
            digest = hashlib.sha256(marker.read_bytes()).hexdigest()
            if digest != expected_manifest_sha256:
                raise ValueError("The installed version changed. Restart RustTerm before updating again.")
        data_home = desktop_data_home(prefix)
        files = installation_files(prefix, data_home, uninstall)
        registration = {"data_home": str((data_home or prefix / "share").resolve()), "files": {}}
        prepared = []
        transaction_id = str(uuid.uuid4())
        journal_written = False
        try:
            # Check the entire package before replacing even the first installed file.
            if not uninstall:
                for source, _ in FILES.values():
                    regular_file(package / source)
                manifest = json.loads((package / "build-info.json").read_text(encoding="utf-8"))
                if manifest.get("binary_sha256") != file_digest(package / "bin/rustterm"):
                    raise ValueError("Package executable checksum does not match build-info.json")
            for relative, payload in files.items():
                item = {"relative": relative}
                target, staged, backup = transaction_paths(prefix, item, transaction_id, data_home)
                if target.suffix == ".desktop":
                    applications.add(target.parent)
                item["existed"] = target.exists()
                prepared.append(item)
                if item["existed"]:
                    os.link(target, backup, follow_symlinks=False)
                if payload is not None:
                    stage_file(staged, package, prefix, payload, registration)
                sync_directory(target.parent)
            journal = {"id": transaction_id, "state": "prepared", "files": prepared}
            if DESKTOP_FILES.keys() & files.keys():
                journal["data_home"] = str(data_home)
            # A failed fsync may follow a successful rename; inspect the actual journal.
            write_journal(prefix, journal)
            journal_written = True
            for item in prepared:
                target, staged, _ = transaction_paths(prefix, item, transaction_id, data_home)
                if files[item["relative"]] is None:
                    target.unlink(missing_ok=True)
                else:
                    os.replace(staged, target)
                sync_directory(target.parent)
            journal["state"] = "committed"
            write_journal(prefix, journal)
            applications.update(recover(prefix))
        except BaseException:
            if journal_written or (prefix / JOURNAL).exists():
                recover(prefix)
            else:
                for item in prepared:
                    _, staged, backup = transaction_paths(prefix, item, transaction_id, data_home)
                    staged.unlink(missing_ok=True)
                    backup.unlink(missing_ok=True)
            raise
        return applications


def main():
    parser = argparse.ArgumentParser(description="Install RustTerm; configuration and credentials are retained on uninstall.")
    parser.add_argument("--prefix", help="Absolute installation directory (default: ~/.local)")
    parser.add_argument("--uninstall", action="store_true")
    parser.add_argument("--expected-manifest-sha256", help=argparse.SUPPRESS)
    options = parser.parse_args()
    raw_prefix = options.prefix or (str(Path(os.environ["HOME"]) / ".local") if os.environ.get("HOME") else None)
    if not raw_prefix or not Path(raw_prefix).is_absolute():
        parser.error("An absolute --prefix is required when HOME is not set")
    prefix = Path(raw_prefix).resolve()
    if prefix == Path("/") or "=" in str(prefix) or any(ord(c) < 32 or ord(c) == 127 for c in str(prefix)):
        parser.error("Choose a directory other than /, without = or control characters")
    def interrupt(_signal, _frame):
        raise InterruptedError("Installation interrupted; the transaction will be recovered")
    signal.signal(signal.SIGTERM, interrupt)
    try:
        applications = install(Path(__file__).resolve().parent, prefix, options.uninstall,
                               options.expected_manifest_sha256)
    except (OSError, ValueError, KeyError, TypeError, KeyboardInterrupt) as error:
        print(f"RustTerm installation failed: {error}", file=sys.stderr)
        if (prefix / JOURNAL).exists() or (prefix / JOURNAL).is_symlink():
            print("An installation transaction remains. Run this installer again with the same prefix to recover.", file=sys.stderr)
        return 1
    print(f"{'Removed' if options.uninstall else 'Installed'} RustTerm in {prefix}; configuration and credentials retained.")
    # Cache refresh is best-effort and bounded; it cannot invalidate committed files.
    if shutil.which("update-desktop-database"):
        for directory in applications:
            with contextlib.suppress(OSError, subprocess.SubprocessError):
                subprocess.run(["update-desktop-database", str(directory)], check=False, timeout=10)
    return 0


if __name__ == "__main__":
    sys.exit(main())
