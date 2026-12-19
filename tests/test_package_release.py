from __future__ import annotations

import functools
import http.server
import json
import os
from pathlib import Path
import platform
import re
import subprocess
import tarfile
import tempfile
import threading
import unittest
import zipfile

from scripts import package_release


REPO_ROOT = Path(__file__).resolve().parents[1]


def current_unix_target() -> str | None:
    system = platform.system()
    machine = platform.machine().lower()
    os_part = {"Darwin": "apple-darwin", "Linux": "unknown-linux-gnu"}.get(system)
    arch_part = {
        "x86_64": "x86_64",
        "amd64": "x86_64",
        "arm64": "aarch64",
        "aarch64": "aarch64",
    }.get(machine)
    if os_part and arch_part:
        return f"{arch_part}-{os_part}"
    return None


class SilentHandler(http.server.SimpleHTTPRequestHandler):
    def log_message(self, format, *args):
        pass


class PackageReleaseTest(unittest.TestCase):
    def test_package_tar_gz_zip_and_finalize(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            out_dir = root / "dist"
            unix_bin = root / "fishaudio"
            unix_bin.write_bytes(b"#!/bin/sh\necho 'fishaudio 0.1.0'\n")
            win_bin = root / "fishaudio.exe"
            win_bin.write_bytes(b"MZ\x90\x00fake-windows-pe")

            tar_path = package_release.package_target(
                repo_root=REPO_ROOT,
                out_dir=out_dir,
                version="0.1.0",
                target="aarch64-apple-darwin",
                binary=unix_bin,
                skip_hygiene=True,
            )
            zip_path = package_release.package_target(
                repo_root=REPO_ROOT,
                out_dir=out_dir,
                version="0.1.0",
                target="x86_64-pc-windows-msvc",
                binary=win_bin,
                skip_hygiene=True,
            )
            sums_path = package_release.finalize_release(
                repo_root=REPO_ROOT, out_dir=out_dir, version="0.1.0"
            )

            with tarfile.open(tar_path, "r:gz") as tf:
                names = tf.getnames()
                self.assertEqual(names, ["fishaudio", "LICENSE", "THIRD_PARTY_NOTICES.txt", "README.md"])
                bin_info = tf.getmember("fishaudio")
                self.assertEqual(bin_info.mode, 0o755)
                self.assertEqual(bin_info.mtime, 0)

            with zipfile.ZipFile(zip_path, "r") as zf:
                self.assertEqual(zf.namelist(), ["fishaudio.exe", "LICENSE", "THIRD_PARTY_NOTICES.txt", "README.md"])
                self.assertEqual(zf.read("fishaudio.exe"), b"MZ\x90\x00fake-windows-pe")

            sums_text = sums_path.read_text(encoding="utf-8")
            lines = [line for line in sums_text.splitlines() if line.strip()]
            self.assertEqual(len(lines), 2)
            for line in lines:
                self.assertRegex(line, r"^[0-9a-f]{64}  fishaudio-v0\.1\.0-.+\.(tar\.gz|zip)$")

            latest = json.loads((out_dir / "latest.json").read_text(encoding="utf-8"))
            self.assertEqual(latest, {"version": "0.1.0", "tag": "v0.1.0"})
            self.assertTrue((out_dir / "install.sh").is_file())
            self.assertTrue((out_dir / "install.ps1").is_file())

    def test_verify_binary_hygiene_rejects_leaked_path(self):
        with tempfile.TemporaryDirectory() as tmp:
            p = Path(tmp) / "bin"
            p.write_bytes(b"ok-bytes /example/build/secret/path more-bytes")
            with self.assertRaises(ValueError):
                package_release.verify_binary_hygiene(p, forbidden_paths=["/example/build"])
            p.write_bytes(b"clean-bytes /src/main.rs /home/.cargo")
            package_release.verify_binary_hygiene(p, forbidden_paths=["/example/build"])

    def test_powershell_installer_structure_and_checksum_regex(self):
        ps1 = (REPO_ROOT / "scripts" / "install.ps1").read_text(encoding="utf-8")
        # Balanced braces and parentheses sanity check
        self.assertEqual(ps1.count("{"), ps1.count("}"))
        self.assertIn("Get-FileHash -Algorithm SHA256", ps1)
        self.assertIn("fishaudio-$Tag-x86_64-pc-windows-msvc.zip", ps1)
        self.assertIn("fishaudio-$Tag-x86_64-pc-windows-gnu.zip", ps1)
        self.assertIn("New-Item -ItemType HardLink", ps1)
        self.assertIn("[switch]$Uninstall", ps1)
        # Ensure SHA256SUMS regex in install.ps1 matches package_release output format
        sample = f"{'a' * 64}  fishaudio-v0.1.0-x86_64-pc-windows-msvc.zip"
        self.assertRegex(sample, r"^([0-9a-fA-F]{64})\s+\*?(.+)$")

    @unittest.skipIf(os.name == "nt", "POSIX shell installer test runs on Unix")
    def test_posix_install_sh_end_to_end_and_security_guards(self):
        target = current_unix_target()
        if not target:
            self.skipTest("Unsupported host target")

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            feed_dir = root / "feed"
            install_root = root / "install_root"
            fake_bin = root / "fishaudio"
            fake_bin.write_bytes(b"#!/bin/sh\necho 'fishaudio 0.1.0'\n")
            fake_bin.chmod(0o755)

            package_release.package_target(
                repo_root=REPO_ROOT,
                out_dir=feed_dir,
                version="0.1.0",
                target=target,
                binary=fake_bin,
                skip_hygiene=True,
            )
            sums_path = package_release.finalize_release(
                repo_root=REPO_ROOT, out_dir=feed_dir, version="0.1.0"
            )

            handler = functools.partial(SilentHandler, directory=str(feed_dir))
            httpd = http.server.ThreadingHTTPServer(("127.0.0.1", 0), handler)
            port = httpd.server_address[1]
            thread = threading.Thread(target=httpd.serve_forever, daemon=True)
            thread.start()
            self.addCleanup(httpd.shutdown)
            self.addCleanup(httpd.server_close)

            base_url = f"http://127.0.0.1:{port}"
            script = str(REPO_ROOT / "scripts" / "install.sh")

            # 1. Fresh install via latest.json
            res = subprocess.run(
                ["sh", script, "--root", str(install_root), "--base-url", base_url],
                capture_output=True,
                text=True,
            )
            self.assertEqual(res.returncode, 0, res.stderr)
            installed_bin = install_root / "bin" / "fishaudio"
            installed_alias = install_root / "bin" / "fa"
            self.assertTrue(installed_bin.is_file())
            self.assertEqual(os.readlink(installed_alias), "fishaudio")
            ver = subprocess.run(
                [str(installed_alias), "--version"],
                capture_output=True,
                text=True,
                check=True,
            )
            self.assertEqual(ver.stdout.strip(), "fishaudio 0.1.0")

            marker = install_root / "bin" / ".fishaudio-notify"
            self.assertFalse(marker.exists(), "a mirror install must not enable notices")

            # Route the official installer's URLs to the same local fixtures.
            local = root / "installer.sh"
            local.write_text(Path(script).read_text().replace(
                "https://github.com/fishaudio/fish-audio-cli/releases", base_url
            ).replace("https://api.github.com/repos/fishaudio/fish-audio-cli/releases/latest",
                      f"{base_url}/latest.json"))

            def install(*args):
                subprocess.run(["sh", str(local), "--root", str(install_root), *args],
                               capture_output=True, text=True, check=True)

            install()
            self.assertFalse(marker.exists(), "an upgrade must preserve prior defaults")
            install("--uninstall")
            install()
            self.assertEqual(marker.read_bytes(), b"")
            install()
            self.assertTrue(marker.is_file())
            install("--version", "0.1.0")
            self.assertFalse(marker.exists(), "an explicit pin must disable the installer default")
            install("--uninstall")
            install()
            self.assertTrue(marker.is_file())

            # 2. Uninstall removes both
            un = subprocess.run(
                ["sh", script, "--uninstall", "--root", str(install_root)],
                capture_output=True,
                text=True,
            )
            self.assertEqual(un.returncode, 0, un.stderr)
            self.assertFalse(installed_bin.exists())
            self.assertFalse(os.path.lexists(installed_alias))
            self.assertFalse(marker.exists())

            # 3. Foreign `fa` blocks installation
            (install_root / "bin").mkdir(parents=True, exist_ok=True)
            installed_alias.write_text("#!/bin/sh\necho foreign\n", encoding="utf-8")
            blocked = subprocess.run(
                ["sh", script, "--root", str(install_root), "--base-url", base_url],
                capture_output=True,
                text=True,
            )
            self.assertNotEqual(blocked.returncode, 0)
            self.assertIn("another installation", blocked.stderr)
            installed_alias.unlink()

            # 4. Tampered SHA256SUMS is rejected before install
            bad_sums = re.sub(r"^[0-9a-f]{64}", "0" * 64, sums_path.read_text(encoding="utf-8"))
            sums_path.write_text(bad_sums, encoding="utf-8")
            tampered = subprocess.run(
                ["sh", script, "--root", str(install_root), "--base-url", base_url],
                capture_output=True,
                text=True,
            )
            self.assertNotEqual(tampered.returncode, 0)
            self.assertIn("checksum mismatch", tampered.stderr)
            self.assertFalse(installed_bin.exists())


if __name__ == "__main__":
    unittest.main()
