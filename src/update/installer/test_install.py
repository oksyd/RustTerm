"""Small filesystem-only installer regressions; never launch RustTerm or build a binary."""

import hashlib
import contextlib
import io
import importlib.util
import json
from pathlib import Path
import os
import subprocess
import sys
import tempfile
import unittest
from unittest import mock
import uuid


spec = importlib.util.spec_from_file_location("rustterm_installer", Path(__file__).with_name("install.py"))
installer = importlib.util.module_from_spec(spec)
spec.loader.exec_module(installer)
DESKTOP = Path("applications/io.rustterm.RustTerm.desktop")
ICON = Path("icons/hicolor/scalable/apps/io.rustterm.RustTerm.svg")


class InstallerTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        root = Path(self.temporary.name)
        self.package = root / "package"
        self.prefix = root / 'user install % "$`'
        for source, _ in installer.FILES.values():
            path = self.package / source
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(b"fixture")
        desktop = self.package / "share/applications/io.rustterm.RustTerm.desktop"
        desktop.write_text("[Desktop Entry]\nType=Application\nName=RustTerm\nExec=rustterm\n")
        self.set_binary(b"old binary fixture")

    def set_binary(self, data):
        (self.package / "bin/rustterm").write_bytes(data)
        (self.package / "build-info.json").write_text(json.dumps({"binary_sha256": hashlib.sha256(data).hexdigest()}))

    def snapshot(self):
        return {relative: (self.prefix / relative).read_bytes() for relative in installer.FILES}

    def run_installer(self, *args, data_home=""):
        home = self.package.parent
        environment = {"HOME": str(home), "XDG_DATA_HOME": str(data_home), "PATH": ""}
        (self.package / "install.py").write_bytes(Path(installer.__file__).read_bytes())
        subprocess.run([sys.executable, "-I", "install.py", *args], cwd=self.package,
                       env=environment, check=True, capture_output=True)

    def test_desktop_files_follow_xdg_for_install_update_and_uninstall(self):
        prefix = self.package.parent / ".local"
        data = self.package.parent / "desktop data 中文"
        self.run_installer(data_home=data)
        marker = prefix / "share/doc/rustterm/build-info.json"
        self.assertIn(f'Exec="{prefix}/bin/rustterm"', (data / DESKTOP).read_text())
        self.assertEqual((data / ICON).read_bytes(), b"fixture")
        self.assertFalse((prefix / "share" / DESKTOP).exists())
        self.assertFalse((prefix / "share" / ICON).exists())
        self.assertEqual(data.stat().st_mode & 0o777, 0o700)
        digest = hashlib.sha256(marker.read_bytes()).hexdigest()
        self.set_binary(b"new binary")
        (self.package / "share" / ICON).write_bytes(b"new icon")
        self.run_installer("--prefix", str(prefix), "--expected-manifest-sha256", digest, data_home=data)
        self.assertEqual((prefix / "bin/rustterm").read_bytes(), b"new binary")
        self.assertEqual((data / ICON).read_bytes(), b"new icon")
        self.assertEqual(marker.read_bytes(), (self.package / "build-info.json").read_bytes())
        self.run_installer("--uninstall", data_home=data)
        for path in [data / DESKTOP, data / ICON, marker, prefix / "bin/rustterm"]:
            self.assertFalse(path.exists(), path)

    def test_relative_xdg_and_custom_prefix_keep_their_own_share(self):
        prefix = self.package.parent / ".local"
        self.run_installer(data_home="invalid/relative")
        self.assertTrue((prefix / "share" / DESKTOP).is_file())
        self.assertFalse((self.package / "invalid").exists())
        data = self.package.parent / "data"
        self.run_installer("--prefix", str(self.prefix), data_home=data)
        self.assertTrue((self.prefix / "share" / ICON).is_file())
        self.assertFalse(data.exists())

    def test_desktop_registration_moves_between_custom_and_default_locations(self):
        home = self.package.parent
        first, second, default = home / "first 中文", home / "second", home / ".local/share"
        self.run_installer(data_home=first)
        for old, new in [(first, second), (second, default), (default, first)]:
            self.set_binary(str(new).encode())
            (self.package / "share" / ICON).write_bytes(str(new).encode())
            self.run_installer(data_home=new if new != default else "")
            for name in (DESKTOP, ICON):
                self.assertFalse((old / name).exists(), old / name)
                self.assertTrue((new / name).is_file(), new / name)
            self.assertEqual((new / ICON).read_bytes(), str(new).encode())
        self.run_installer("--uninstall")
        self.assertFalse((first / DESKTOP).exists())
        self.assertFalse((first / ICON).exists())

    def test_uninstall_uses_the_installed_location_and_preserves_personal_files(self):
        home = self.package.parent
        first, second = home / "a", home / "b"
        self.run_installer(data_home=first)
        (first / ICON).write_bytes(b"my own icon")
        for name in (DESKTOP, ICON):
            (second / name).parent.mkdir(parents=True, exist_ok=True)
            (second / name).write_bytes(b"other installation")
        self.run_installer("--uninstall", data_home=second)
        self.assertFalse((first / DESKTOP).exists())
        self.assertEqual((first / ICON).read_bytes(), b"my own icon")
        for name in (DESKTOP, ICON):
            self.assertEqual((second / name).read_bytes(), b"other installation")

    def test_migration_keeps_a_modified_launcher_and_removes_the_original_icon(self):
        home = self.package.parent
        first = home / "a"
        self.run_installer(data_home=first)
        launcher = (first / DESKTOP).read_bytes() + b"X-Personal=true\n"
        (first / DESKTOP).write_bytes(launcher)
        self.run_installer(data_home=home / "b")
        self.assertEqual((first / DESKTOP).read_bytes(), launcher)
        self.assertFalse((first / ICON).exists())

    def test_repeated_uninstall_does_not_claim_personal_desktop_files(self):
        share = self.package.parent / ".local/share"
        self.run_installer()
        (share / ICON).write_bytes(b"my icon")
        for _ in range(2):
            self.run_installer("--uninstall")
            self.assertFalse((share / DESKTOP).exists())
            self.assertEqual((share / ICON).read_bytes(), b"my icon")

    def test_migration_does_not_overwrite_another_installation_at_the_destination(self):
        home = self.package.parent
        first, second = home / "first", home / "second"
        self.run_installer(data_home=first)
        (second / ICON).parent.mkdir(parents=True)
        (second / ICON).write_bytes(b"other installation")
        with mock.patch.dict(os.environ, HOME=str(home), XDG_DATA_HOME=str(second)), \
             self.assertRaisesRegex(ValueError, "already exists"):
            installer.install(self.package, home / ".local")
        self.assertEqual((second / ICON).read_bytes(), b"other installation")
        self.assertFalse((second / DESKTOP).exists())
        self.assertTrue((first / DESKTOP).is_file())
        self.assertTrue((first / ICON).is_file())

    def test_migration_never_follows_a_redirected_previous_data_home(self):
        home = self.package.parent
        first, outside = home / "first", home / "outside"
        self.run_installer(data_home=first)
        first.rename(outside)
        first.symlink_to(outside, target_is_directory=True)
        self.run_installer(data_home=home / "second")
        self.assertTrue((outside / DESKTOP).is_file())
        self.assertTrue((outside / ICON).is_file())

    def test_unrecognized_desktop_record_is_preserved_before_uninstall(self):
        home = self.package.parent
        prefix = home / ".local"
        data = home / "first"
        self.run_installer(data_home=data)
        record = prefix / installer.REGISTRATION
        record.write_bytes(b"personal file")
        with mock.patch.dict(os.environ, HOME=str(home), XDG_DATA_HOME=str(home / "second")), \
             self.assertRaisesRegex(ValueError, "desktop installation record"):
            installer.install(self.package, prefix, uninstall=True)
        self.assertEqual(record.read_bytes(), b"personal file")
        self.assertTrue((prefix / "bin/rustterm").is_file())
        self.assertTrue((data / DESKTOP).is_file())

    def test_failed_migration_preserves_the_previous_location_for_uninstall(self):
        home = self.package.parent
        first, second = home / "first", home / "second"
        self.run_installer(data_home=first)
        self.set_binary(b"updated")
        write_journal = installer.write_journal

        def interrupt_commit(prefix, journal):
            if journal["state"] == "committed":
                raise OSError("commit interrupted")
            write_journal(prefix, journal)

        with mock.patch.dict(os.environ, HOME=str(home), XDG_DATA_HOME=str(second)), \
             mock.patch.object(installer, "write_journal", side_effect=interrupt_commit), \
             self.assertRaisesRegex(OSError, "commit interrupted"):
            installer.install(self.package, home / ".local")
        for name in (DESKTOP, ICON):
            self.assertTrue((first / name).is_file())
            self.assertFalse((second / name).exists())
        self.run_installer("--uninstall", data_home=second)
        self.assertFalse((first / DESKTOP).exists())
        self.assertFalse((first / ICON).exists())

    def test_interrupted_cleanup_resumes_without_removing_a_replaced_file(self):
        home = self.package.parent
        first, second = home / "first", home / "second"
        self.run_installer(data_home=first)
        unlink = Path.unlink

        def interrupt_cleanup(path, *args, **kwargs):
            if path == first / ICON:
                raise OSError("cleanup interrupted")
            return unlink(path, *args, **kwargs)

        with mock.patch.dict(os.environ, HOME=str(home), XDG_DATA_HOME=str(second)), \
             mock.patch.object(Path, "unlink", interrupt_cleanup), \
             self.assertRaisesRegex(OSError, "cleanup interrupted"):
            installer.install(self.package, home / ".local")
        self.assertFalse((first / DESKTOP).exists())
        self.assertTrue((first / ICON).is_file())
        (first / DESKTOP).write_bytes(b"personal file")
        self.run_installer(data_home=second)
        self.assertEqual((first / DESKTOP).read_bytes(), b"personal file")
        self.assertFalse((first / ICON).exists())
        self.assertTrue((second / DESKTOP).is_file())
        self.assertTrue((second / ICON).is_file())

    def test_upgrade_moves_only_the_old_installations_desktop_files(self):
        home = self.package.parent
        share = home / ".local/share"
        data = home / "data"
        self.run_installer()
        original = (share / DESKTOP).read_bytes()
        with mock.patch.dict(os.environ, HOME=str(home), XDG_DATA_HOME=str(data)):
            refresh = installer.install(self.package, home / ".local")
        self.assertEqual(refresh, {share / "applications", data / "applications"})
        self.assertEqual((data / DESKTOP).read_bytes(), original)
        self.assertFalse((share / DESKTOP).exists())
        self.assertFalse((share / ICON).exists())
        (share / DESKTOP).write_text("Exec=/other/bin/rustterm\n")
        (share / ICON).write_bytes(b"other installation")
        self.run_installer("--uninstall", data_home=data)
        self.assertEqual((share / DESKTOP).read_text(), "Exec=/other/bin/rustterm\n")
        self.assertEqual((share / ICON).read_bytes(), b"other installation")

    def test_uninstall_old_layout_does_not_create_a_new_desktop_tree(self):
        home = self.package.parent
        data = home / "data"
        self.run_installer()
        (home / ".local" / installer.REGISTRATION).unlink()
        self.run_installer("--uninstall", data_home=data)
        self.assertFalse(data.exists())
        self.assertFalse((home / ".local/share" / DESKTOP).exists())
        self.assertFalse((home / ".local/share" / ICON).exists())

    def test_desktop_registration_never_follows_redirected_application_directories(self):
        home = self.package.parent
        data = home / "data"
        outside = home / "outside"
        data.mkdir()
        outside.mkdir()
        (data / "applications").symlink_to(outside, target_is_directory=True)
        with mock.patch.dict(os.environ, HOME=str(home), XDG_DATA_HOME=str(data)), \
             self.assertRaisesRegex(ValueError, "not a symlink"):
            installer.install(self.package, home / ".local")
        self.assertEqual(list(outside.iterdir()), [])
        self.assertFalse((home / ".local/bin/rustterm").exists())

    def test_failed_icon_replacement_rolls_back_both_roots(self):
        home = self.package.parent
        data = home / "data"
        self.prefix = home / ".local"
        self.run_installer()
        previous = self.snapshot()
        self.set_binary(b"updated")
        replace = os.replace

        def fail_icon(source, target):
            if target == data / ICON:
                raise OSError("icon replacement failed")
            return replace(source, target)

        with mock.patch.dict(os.environ, HOME=str(home), XDG_DATA_HOME=str(data)), \
             mock.patch.object(installer.os, "replace", side_effect=fail_icon), \
             self.assertRaisesRegex(OSError, "icon replacement failed"):
            installer.install(self.package, self.prefix)
        self.assertEqual(self.snapshot(), previous)
        self.assertFalse((self.prefix / installer.JOURNAL).exists())
        self.assertFalse(any(p.is_file() for p in data.rglob("*")))

    def test_recovery_cannot_redirect_a_pending_install_to_another_data_home(self):
        home = self.package.parent
        prefix, data, other = home / ".local", home / "data", home / "other"
        prefix.mkdir()
        for root in [data, other]:
            (root / DESKTOP).parent.mkdir(parents=True)
            (root / DESKTOP).write_bytes(b"launcher")
        installer.write_journal(prefix, {
            "id": str(uuid.uuid4()), "state": "prepared", "data_home": str(data),
            "files": [{"relative": str(DESKTOP), "existed": False}],
        })
        with mock.patch.dict(os.environ, HOME=str(home), XDG_DATA_HOME=str(other)), \
             self.assertRaisesRegex(ValueError, "XDG_DATA_HOME"):
            installer.recover(prefix)
        self.assertTrue((prefix / installer.JOURNAL).is_file())
        with mock.patch.dict(os.environ, HOME=str(home), XDG_DATA_HOME=str(data)):
            installer.recover(prefix)
        self.assertFalse((data / DESKTOP).exists())
        self.assertEqual((other / DESKTOP).read_bytes(), b"launcher")

    def test_install_and_uninstall_preserve_user_configuration(self):
        installer.install(self.package, self.prefix)
        config = self.prefix / "config.toml"
        config.write_text("user data")
        self.assertEqual((self.prefix / "bin/rustterm").stat().st_mode & 0o777, 0o755)
        desktop = (self.prefix / "share/applications/io.rustterm.RustTerm.desktop").read_text()
        self.assertIn("%%", desktop)
        self.assertNotIn("Exec=rustterm\n", desktop)
        installer.install(self.package, self.prefix, uninstall=True)
        self.assertEqual(config.read_text(), "user data")
        self.assertTrue(all(not (self.prefix / relative).exists() for relative in installer.FILES))

    def test_group_writable_user_directories_are_preserved_through_install_update_and_remove(self):
        directories = [self.prefix, *(self.prefix / name for name in [
            'bin', 'share', 'share/icons', 'share/icons/hicolor',
            'share/icons/hicolor/scalable', 'share/icons/hicolor/scalable/apps',
        ])]
        for path in directories:
            path.mkdir(parents=True, exist_ok=True)
            path.chmod(0o775)
        unrelated = self.prefix / 'bin/other-program'
        unrelated.write_bytes(b'untouched')
        installer.install(self.package, self.prefix)
        self.set_binary(b'new version')
        installer.install(self.package, self.prefix)
        self.assertEqual((self.prefix / 'bin/rustterm').read_bytes(), b'new version')
        installer.install(self.package, self.prefix, uninstall=True)
        for path in directories:
            self.assertEqual(path.stat().st_mode & 0o777, 0o775)
        self.assertEqual(unrelated.read_bytes(), b'untouched')

    def test_world_writable_foreign_owned_and_symlink_directories_are_rejected(self):
        self.prefix.mkdir()
        self.prefix.chmod(0o777)
        with self.assertRaisesRegex(ValueError, 'writable by everyone'):
            installer.install(self.package, self.prefix)
        self.prefix.chmod(0o775)
        with mock.patch.object(installer.os, 'geteuid', return_value=os.geteuid() + 1):
            with self.assertRaisesRegex(ValueError, 'owned by the current user'):
                installer.install(self.package, self.prefix)
        outside = self.prefix.parent / 'outside'
        outside.mkdir()
        (self.prefix / 'bin').symlink_to(outside, target_is_directory=True)
        with self.assertRaisesRegex(ValueError, 'not a symlink'):
            installer.install(self.package, self.prefix)
        self.assertEqual(list(outside.iterdir()), [])

    def test_recovery_hint_only_appears_for_a_pending_transaction(self):
        self.prefix.mkdir()
        for pending in [False, True]:
            if pending:
                (self.prefix / installer.JOURNAL).write_text('pending transaction')
            error = io.StringIO()
            with mock.patch.object(installer.sys, 'argv', ['install.py', '--prefix', str(self.prefix)]), \
                 mock.patch.object(installer, 'install', side_effect=ValueError('directory error')), \
                 contextlib.redirect_stderr(error):
                self.assertEqual(installer.main(), 1)
            self.assertIn('directory error', error.getvalue())
            self.assertEqual('transaction remains' in error.getvalue(), pending)

    def test_mid_commit_failure_restores_every_old_file(self):
        installer.install(self.package, self.prefix)
        previous = self.snapshot()
        self.set_binary(b"new binary fixture")
        replace = os.replace
        failed = False
        def injected(source, destination):
            nonlocal failed
            if not failed and str(source).endswith(".new") and str(destination).endswith(".desktop"):
                failed = True
                raise OSError("injected disk error")
            return replace(source, destination)
        with mock.patch.object(installer.os, "replace", side_effect=injected):
            with self.assertRaises(OSError):
                installer.install(self.package, self.prefix)
        self.assertTrue(failed)
        self.assertEqual(self.snapshot(), previous)
        self.assertFalse((self.prefix / installer.JOURNAL).exists())

    def test_corrupt_package_fails_before_any_installed_file_changes(self):
        installer.install(self.package, self.prefix)
        previous = self.snapshot()
        (self.package / "bin/rustterm").write_bytes(b"corrupt")
        with self.assertRaises(ValueError):
            installer.install(self.package, self.prefix)
        self.assertEqual(self.snapshot(), previous)

    def test_stale_updater_cannot_overwrite_a_newer_installation(self):
        installer.install(self.package, self.prefix)
        marker = self.prefix / "share/doc/rustterm/build-info.json"
        expected = hashlib.sha256(marker.read_bytes()).hexdigest()
        self.set_binary(b"newer release")
        installer.install(self.package, self.prefix)
        newer = self.snapshot()
        self.set_binary(b"stale downloaded release")
        with self.assertRaisesRegex(ValueError, "installed version changed"):
            installer.install(self.package, self.prefix, expected_manifest_sha256=expected)
        self.assertEqual(self.snapshot(), newer)

    def test_symlink_destination_never_redirects_writes(self):
        installer.install(self.package, self.prefix)
        target = self.prefix / "share/doc/rustterm/LICENSE"
        target.unlink()
        outside = self.prefix.parent / "outside"
        outside.write_bytes(b"untouched")
        target.symlink_to(outside)
        with self.assertRaises(ValueError):
            installer.install(self.package, self.prefix)
        self.assertEqual(outside.read_bytes(), b"untouched")
        self.assertEqual((self.prefix / "bin/rustterm").read_bytes(), b"old binary fixture")

    def test_interrupted_prepared_transaction_is_recovered(self):
        installer.install(self.package, self.prefix)
        item = {"relative": "bin/rustterm", "existed": True}
        identifier = str(uuid.uuid4())
        target, staged, backup = installer.transaction_paths(self.prefix, item, identifier)
        os.link(target, backup)
        staged.write_bytes(b"interrupted replacement")
        installer.write_journal(self.prefix, {"id": identifier, "state": "prepared", "files": [item]})
        os.replace(staged, target)
        installer.recover(self.prefix)
        self.assertEqual(target.read_bytes(), b"old binary fixture")
        self.assertFalse(backup.exists())

    def test_upgrade_does_not_require_or_remove_legacy_patch_notice(self):
        installer.install(self.package, self.prefix)
        relative = "share/doc/rustterm/THIRD_PARTY_PATCHES.md"
        legacy = self.prefix / relative
        legacy.write_text("Historical patch notice")
        self.assertFalse((self.package / relative).exists())
        self.set_binary(b"new upstream binary fixture")
        installer.install(self.package, self.prefix)
        self.assertEqual((self.prefix / "bin/rustterm").read_bytes(), b"new upstream binary fixture")
        self.assertEqual(legacy.read_text(), "Historical patch notice")
        self.assertTrue((self.prefix / "share/doc/rustterm/alacritty_terminal-LICENSE-APACHE").is_file())
        installer.install(self.package, self.prefix, uninstall=True)
        self.assertEqual(legacy.read_text(), "Historical patch notice")

    def test_previous_installer_transaction_recovers_retired_patch_notice(self):
        installer.install(self.package, self.prefix)
        previous = self.snapshot()
        relative = "share/doc/rustterm/THIRD_PARTY_PATCHES.md"
        legacy = self.prefix / relative
        legacy.write_bytes(b"previous patch notice")
        identifier = str(uuid.uuid4())
        items = []
        for name in [*installer.FILES, relative]:
            item = {"relative": name, "existed": True}
            target, staged, backup = installer.transaction_paths(self.prefix, item, identifier)
            os.link(target, backup)
            staged.write_bytes(b"interrupted replacement")
            items.append(item)
        installer.write_journal(self.prefix, {"id": identifier, "state": "prepared", "files": items})
        for item in items:
            target, staged, _ = installer.transaction_paths(self.prefix, item, identifier)
            os.replace(staged, target)
        installer.recover(self.prefix)
        self.assertEqual(self.snapshot(), previous)
        self.assertEqual(legacy.read_bytes(), b"previous patch notice")
        self.assertFalse((self.prefix / installer.JOURNAL).exists())


if __name__ == "__main__":
    unittest.main()
