#!/usr/bin/env python3
"""Build and package reproducible Fish Audio CLI release archives and SHA256SUMS."""

from __future__ import annotations

import argparse
import gzip
import hashlib
import io
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tarfile
import zipfile

REPO_ROOT = Path(__file__).resolve().parents[1]
ARCHIVE_SUFFIXES = (".tar.gz", ".zip")


def read_cargo_version(repo_root: Path) -> str:
    cargo_toml = (repo_root / "Cargo.toml").read_text(encoding="utf-8")
    in_package = False
    for line in cargo_toml.splitlines():
        stripped = line.strip()
        if stripped.startswith("["):
            in_package = stripped == "[package]"
            continue
        if in_package:
            match = re.match(r'^version\s*=\s*"([^"]+)"', stripped)
            if match:
                return match.group(1)
    raise ValueError("Could not find [package] version in Cargo.toml")


def normalize_version(raw: str) -> str:
    ver = raw.strip().removeprefix("v")
    if not re.fullmatch(r"\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?", ver) or ".." in ver:
        raise ValueError(f"Invalid semantic version: {raw}")
    return ver


def build_env(repo_root: Path, extra_env: dict[str, str] | None = None) -> dict[str, str]:
    env = os.environ.copy()
    if extra_env:
        env.update(extra_env)
    home = Path.home()
    cargo_home = Path(env.get("CARGO_HOME") or (home / ".cargo")).expanduser()
    rustup_home = Path(env.get("RUSTUP_HOME") or (home / ".rustup")).expanduser()

    mappings = []
    seen = set()
    candidates = [
        (home, "/home"),
        (cargo_home, "/cargo"),
        (rustup_home, "/rustup"),
        (repo_root, "/src"),
    ]
    for base, target in candidates:
        for path in (base, base.resolve()):
            raw = str(path)
            if raw not in seen and raw != "/":
                seen.add(raw)
                mappings.append(f"--remap-path-prefix={raw}={target}")
    existing = env.get("RUSTFLAGS", "").strip()
    env["RUSTFLAGS"] = " ".join(part for part in [existing, *mappings] if part)
    return env


def verify_binary_hygiene(binary_path: Path, forbidden_paths: list[str] | None = None) -> None:
    data = binary_path.read_bytes()
    checks = []
    if forbidden_paths is not None:
        checks.extend(p for p in forbidden_paths if p)
    else:
        home_str = str(Path.home())
        # Avoid false positives when running as root in Docker where home is /root
        if home_str not in ("/", "/root") and len(home_str) > 3:
            checks.append(home_str)
        repo_str = str(REPO_ROOT)
        if repo_str not in ("/", "/src") and len(repo_str) > 4:
            checks.append(repo_str)
    for needle in checks:
        if needle.encode("utf-8") in data:
            raise ValueError(
                f"Binary hygiene check failed: found host path '{needle}' in {binary_path}"
            )


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(65536), b""):
            h.update(chunk)
    return h.hexdigest()


def is_windows_target(target: str) -> bool:
    return "windows" in target


def archive_filename(version: str, target: str) -> str:
    ext = "zip" if is_windows_target(target) else "tar.gz"
    return f"fishaudio-v{version}-{target}.{ext}"


def package_tar_gz(binary: Path, archive_path: Path, repo_root: Path) -> None:
    archive_path.parent.mkdir(parents=True, exist_ok=True)
    files = [
        (binary, "fishaudio", 0o755),
        (repo_root / "LICENSE", "LICENSE", 0o644),
        (repo_root / "THIRD_PARTY_NOTICES.txt", "THIRD_PARTY_NOTICES.txt", 0o644),
        (repo_root / "README.md", "README.md", 0o644),
    ]
    raw_tar = io.BytesIO()
    with tarfile.open(fileobj=raw_tar, mode="w", format=tarfile.PAX_FORMAT) as tf:
        for src, arcname, mode in files:
            content = src.read_bytes()
            info = tarfile.TarInfo(name=arcname)
            info.size = len(content)
            info.mode = mode
            info.mtime = 0
            info.uid = 0
            info.gid = 0
            info.uname = ""
            info.gname = ""
            tf.addfile(info, io.BytesIO(content))

    with archive_path.open("wb") as out_f:
        with gzip.GzipFile(filename="", mode="wb", fileobj=out_f, mtime=0) as gz:
            gz.write(raw_tar.getvalue())


def package_zip(binary: Path, archive_path: Path, repo_root: Path) -> None:
    archive_path.parent.mkdir(parents=True, exist_ok=True)
    files = [
        (binary, "fishaudio.exe", 0o755),
        (repo_root / "LICENSE", "LICENSE", 0o644),
        (repo_root / "THIRD_PARTY_NOTICES.txt", "THIRD_PARTY_NOTICES.txt", 0o644),
        (repo_root / "README.md", "README.md", 0o644),
    ]
    with zipfile.ZipFile(archive_path, mode="w", compression=zipfile.ZIP_DEFLATED) as zf:
        for src, arcname, mode in files:
            info = zipfile.ZipInfo(filename=arcname, date_time=(1980, 1, 1, 0, 0, 0))
            info.compress_type = zipfile.ZIP_DEFLATED
            info.external_attr = (mode & 0xFFFF) << 16
            zf.writestr(info, src.read_bytes())


def build_target_binary(
    repo_root: Path,
    target: str,
    target_dir: Path | None = None,
    strip_cmd: str | None = None,
) -> Path:
    extra_env: dict[str, str] = {}
    if target_dir is not None:
        extra_env["CARGO_TARGET_DIR"] = str(target_dir)
    if strip_cmd:
        # Disable rustc's host strip when cross-compiling and run the target strip explicitly.
        extra_env["CARGO_PROFILE_RELEASE_STRIP"] = "none"

    cmd = [
        "cargo",
        "build",
        "--manifest-path",
        str(repo_root / "Cargo.toml"),
        "--release",
        "--locked",
        "--target",
        target,
    ]
    subprocess.run(cmd, check=True, env=build_env(repo_root, extra_env))

    effective_target_dir = (
        target_dir
        if target_dir is not None
        else Path(os.environ.get("CARGO_TARGET_DIR") or (repo_root / "target"))
    )
    bin_name = "fishaudio.exe" if is_windows_target(target) else "fishaudio"
    binary = effective_target_dir / target / "release" / bin_name
    if not binary.is_file():
        raise FileNotFoundError(f"Expected compiled binary at {binary}")

    if strip_cmd:
        subprocess.run([strip_cmd, "--strip-unneeded", str(binary)], check=True)
    return binary


def package_target(
    repo_root: Path,
    out_dir: Path,
    version: str,
    target: str,
    binary: Path | None = None,
    target_dir: Path | None = None,
    strip_cmd: str | None = None,
    skip_hygiene: bool = False,
) -> Path:
    if binary is None:
        binary = build_target_binary(
            repo_root=repo_root,
            target=target,
            target_dir=target_dir,
            strip_cmd=strip_cmd,
        )
    if not skip_hygiene:
        verify_binary_hygiene(binary)

    release_dir = out_dir / "download" / f"v{version}"
    archive_path = release_dir / archive_filename(version, target)
    if is_windows_target(target):
        package_zip(binary, archive_path, repo_root)
    else:
        package_tar_gz(binary, archive_path, repo_root)
    return archive_path


def finalize_release(repo_root: Path, out_dir: Path, version: str) -> Path:
    release_dir = out_dir / "download" / f"v{version}"
    if not release_dir.is_dir():
        raise FileNotFoundError(f"Release directory not found: {release_dir}")

    prefix = f"fishaudio-v{version}-"
    archives = sorted(
        p
        for p in release_dir.iterdir()
        if p.is_file() and (
            (p.name.startswith(prefix) and p.name.endswith(ARCHIVE_SUFFIXES))
            or p.name in {f"fishaudio_{version}_{arch}.deb" for arch in ("arm64", "amd64")}
        )
    )
    if not archives:
        raise ValueError(f"No release archives found in {release_dir} matching {prefix}*")

    lines = [f"{sha256_file(p)}  {p.name}\n" for p in archives]
    sums_path = release_dir / "SHA256SUMS"
    sums_path.write_text("".join(lines), encoding="utf-8")

    latest_payload = {"version": version, "tag": f"v{version}"}
    (out_dir / "latest.json").write_text(
        json.dumps(latest_payload, indent=2) + "\n", encoding="utf-8"
    )

    for script_name in ("install.sh", "install.ps1"):
        src = repo_root / "scripts" / script_name
        if src.is_file():
            dst = out_dir / script_name
            shutil.copy2(src, dst)
            if script_name.endswith(".sh"):
                dst.chmod(0o755)
    return sums_path


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo-root", type=Path, default=REPO_ROOT)
    parser.add_argument("--version", default=None)
    parser.add_argument("--out-dir", type=Path, default=None)
    parser.add_argument("--target", default=None, help="Rust target triple to build/package")
    parser.add_argument(
        "--binary",
        type=Path,
        default=None,
        help="Use an already-built binary instead of invoking cargo build",
    )
    parser.add_argument(
        "--target-dir",
        type=Path,
        default=None,
        help="Optional CARGO_TARGET_DIR override",
    )
    parser.add_argument(
        "--strip-cmd",
        default=None,
        help="Optional cross-target strip executable (e.g. x86_64-linux-gnu-strip)",
    )
    parser.add_argument(
        "--skip-hygiene",
        action="store_true",
        help="Skip host path leak check (for synthetic test binaries)",
    )
    parser.add_argument(
        "--finalize",
        action="store_true",
        help="Generate SHA256SUMS, latest.json, and copy installer entrypoints",
    )
    args = parser.parse_args()

    repo_root = args.repo_root.resolve()
    version = read_cargo_version(repo_root)
    if args.version and normalize_version(args.version) != version:
        parser.error(f"Requested release {args.version} does not match Cargo.toml version {version}")
    out_dir = (args.out_dir or (repo_root / "dist")).resolve()

    if not args.target and not args.finalize:
        parser.error("Specify --target <triple> and/or --finalize")

    if args.target:
        archive = package_target(
            repo_root=repo_root,
            out_dir=out_dir,
            version=version,
            target=args.target,
            binary=args.binary,
            target_dir=args.target_dir,
            strip_cmd=args.strip_cmd,
            skip_hygiene=args.skip_hygiene,
        )
        print(f"Packaged {archive}")

    if args.finalize:
        sums = finalize_release(repo_root=repo_root, out_dir=out_dir, version=version)
        print(f"Finalized {sums}")

    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (ValueError, OSError, subprocess.CalledProcessError) as exc:
        print(f"error: {exc}", file=sys.stderr)
        sys.exit(1)
