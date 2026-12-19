"""Write the non-executable update notice alongside a verified package index."""

import json
from pathlib import Path
import re
import sys


def metadata(repo: Path, channel: str, tag: str, checksums: str) -> dict:
    if not re.fullmatch(r"v[0-9]+\.[0-9]+\.[0-9]+", tag):
        raise ValueError("Expected a stable release tag")
    version = tag[1:]
    targets = []
    sums = {}
    for line in checksums.splitlines():
        digest, name = line.split()
        if not re.fullmatch("[0-9a-f]{64}", digest) or name in sums:
            raise ValueError("Invalid release checksums")
        sums[name] = digest

    if channel == "homebrew-tap":
        formula = (repo / "Formula/fishaudio.rb").read_text()
        if f'  version "{version}"\n' not in formula:
            raise ValueError("Unexpected formula version")
        for os in ("apple-darwin", "unknown-linux-gnu"):
            for cpu in ("aarch64", "x86_64"):
                target = f"{cpu}-{os}"
                name = f"fishaudio-{tag}-{target}.tar.gz"
                url = f"https://github.com/fishaudio/fish-audio-cli/releases/download/{tag}/{name}"
                if f'url "{url}"\n      sha256 "{sums[name]}"' not in formula:
                    raise ValueError(f"Unverified formula archive for {target}")
                targets.append(target)
        channel = "homebrew"
    elif channel == "apt":
        for arch, cpu in (("arm64", "aarch64"), ("amd64", "x86_64")):
            packages = repo / f"dists/stable/main/binary-{arch}/Packages"
            name = f"fishaudio_{version}_{arch}.deb"
            required = {
                "Package: fishaudio",
                f"Version: {version}",
                f"Architecture: {arch}",
                f"Filename: pool/main/f/fishaudio/{name}",
                f"SHA256: {sums[name]}",
            }
            if not any(
                required.issubset(row.splitlines())
                for row in packages.read_text().split("\n\n")
            ):
                raise ValueError(f"Unverified APT index for {arch}")
            targets.append(f"{cpu}-unknown-linux-gnu")
    else:
        raise ValueError("Unknown package channel")
    return {"channel": channel, "version": version, "targets": sorted(targets)}


if __name__ == "__main__":
    repo, channel, tag, sums = sys.argv[1:]
    feed = metadata(Path(repo), channel, tag, Path(sums).read_text())
    out = Path(repo, "updates/fishaudio/latest.json")
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(json.dumps(feed, indent=2) + "\n")
