import json
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from scripts import install


class InstallTest(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        (self.root / "bin").mkdir()
        suffix = ".exe" if os.name == "nt" else ""
        self.full = self.root / "bin" / ("fishaudio" + suffix)
        self.short = self.full.with_name("fa" + suffix)

    def replace_binary(self, args, check, env=None):
        self.assertTrue(check)
        if args[1] == "uninstall":
            self.full.unlink()
        else:
            self.assertIsNotNone(env)
            flags = env.get("RUSTFLAGS", "")
            self.assertIn("--remap-path-prefix=", flags)
            self.assertIn("=/src", flags)
            self.assertIn("=/home", flags)
            staging = self.full.with_suffix(".new")
            staging.write_bytes(b"fixture")
            staging.replace(self.full)

    def test_fresh_install_upgrade_and_uninstall(self):
        with patch.object(install.subprocess, "run", self.replace_binary):
            for _ in range(2):
                install.install(self.root)
                self.assertTrue(self.short.samefile(self.full))
            install.install(self.root, uninstall=True)
            self.assertFalse(os.path.lexists(self.short))
            self.assertFalse(self.full.exists())

    def test_upgrading_a_prior_cargo_install(self):
        self.full.touch()
        self.short.touch()
        manifest = {"installs": {"fish-audio-cli 0.0.1 (path+file:///fixture)": {
            "bins": [self.full.name, self.short.name]}}}
        (self.root / ".crates2.json").write_text(json.dumps(manifest), encoding="utf-8")

        def upgrade(args, check, env=None):
            self.replace_binary(args, check, env=env)
            self.short.unlink()  # Cargo removes the retired target.

        with patch.object(install.subprocess, "run", upgrade):
            install.install(self.root)
        self.assertTrue(self.short.samefile(self.full))

    def test_upgrade_refreshes_a_hard_link_to_the_old_executable(self):
        self.full.write_bytes(b"old")
        os.link(self.full, self.short)
        with patch.object(install.subprocess, "run", self.replace_binary):
            install.install(self.root)
        self.assertTrue(self.short.samefile(self.full))
        self.assertEqual(self.short.read_bytes(), b"fixture")

    def test_foreign_command_blocks_install_before_building(self):
        self.short.write_bytes(b"another program")
        with patch.object(install.subprocess, "run") as cargo:
            with self.assertRaises(ValueError):
                install.install(self.root)
            cargo.assert_not_called()
        self.assertEqual(self.short.read_bytes(), b"another program")
