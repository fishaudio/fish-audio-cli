"""Package-version notices must match the distribution artifacts."""

from pathlib import Path
import tempfile
import unittest

from scripts.channel_feed import metadata
from scripts.homebrew import formula


class ChannelFeedTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)

    def test_formula_must_cover_each_platform_with_the_expected_digest(self):
        targets = [
            f"{cpu}-{platform}"
            for cpu in ("aarch64", "x86_64")
            for platform in ("apple-darwin", "unknown-linux-gnu")
        ]
        sums = "".join(f"{'f' * 64}  fishaudio-v1.2.3-{t}.tar.gz\n" for t in targets)
        file = self.root / "Formula/fishaudio.rb"
        file.parent.mkdir()
        file.write_text(formula("v1.2.3", sums))
        info = metadata(self.root, "homebrew-tap", "v1.2.3", sums)
        self.assertEqual(
            info,
            {"version": "1.2.3", "channel": "homebrew", "targets": sorted(targets)},
        )
        file.write_text(file.read_text().replace("f" * 64, "0" * 64, 1))
        with self.assertRaises(ValueError):
            metadata(self.root, "homebrew-tap", "v1.2.3", sums)

    def test_apt_must_contain_both_architectures_in_the_same_release(self):
        sums = ""
        for arch in ("amd64", "arm64"):
            name = f"fishaudio_1.2.3_{arch}.deb"
            file = self.root / f"dists/stable/main/binary-{arch}/Packages"
            file.parent.mkdir(parents=True)
            file.write_text(
                f"Package: fishaudio\nVersion: 1.2.3\nArchitecture: {arch}\n"
                f"Filename: pool/main/f/fishaudio/{name}\nSHA256: {'a' * 64}\n"
            )
            sums += f"{'a' * 64}  {name}\n"
        info = metadata(self.root, "apt", "v1.2.3", sums)
        self.assertEqual(info["channel"], "apt")
        self.assertEqual(len(info["targets"]), 2)
        file.write_text(file.read_text().replace("Version: 1.2.3", "Version: 1.2.2"))
        with self.assertRaises(ValueError):
            metadata(self.root, "apt", "v1.2.3", sums)
        with self.assertRaises(ValueError):
            metadata(self.root, "apt", "v1.2.3-rc1", sums)
