"""Install the Rust executable and its short command using Python 3."""

import argparse
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile


def cargo_owned_alias(root, name):
    # Check Cargo ownership before replacing an existing executable.
    manifest = root / ".crates2.json"
    if not manifest.exists():
        return False
    installs = json.loads(manifest.read_text(encoding="utf-8"))["installs"]
    return any(
        package.split()[0] == "fish-audio-cli" and name in info["bins"]
        for package, info in installs.items()
    )


def is_alias(alias, program):
    if os.name != "nt" and alias.is_symlink():
        return os.readlink(alias) == program.name
    return alias.is_file() and program.is_file() and alias.samefile(program)


def build_env(source):
    env = os.environ.copy()
    home = Path.home()
    cargo_home = Path(env.get("CARGO_HOME") or (home / ".cargo")).expanduser()
    rustup_home = Path(env.get("RUSTUP_HOME") or (home / ".rustup")).expanduser()
    mappings = []
    seen = set()
    for base, target in [
        (home, "/home"),
        (cargo_home, "/cargo"),
        (rustup_home, "/rustup"),
        (source, "/src"),
    ]:
        for candidate in (base, base.resolve()):
            raw = str(candidate)
            if raw not in seen:
                seen.add(raw)
                mappings.append(f"--remap-path-prefix={raw}={target}")
    existing = env.get("RUSTFLAGS", "").strip()
    env["RUSTFLAGS"] = " ".join(part for part in [existing, *mappings] if part)
    return env


def install(root, uninstall=False):
    suffix = ".exe" if os.name == "nt" else ""
    program = root / "bin" / ("fishaudio" + suffix)
    alias = program.with_name("fa" + suffix)
    managed = is_alias(alias, program)
    old = alias.lstat() if managed else None
    if os.path.lexists(alias) and not managed and not cargo_owned_alias(root, alias.name):
        raise ValueError(f"{alias} already exists and belongs to another installation.")

    if uninstall:
        subprocess.run(["cargo", "uninstall", "--root", root, "fish-audio-cli"], check=True)
        if managed and os.path.lexists(alias) and os.path.samestat(old, alias.lstat()):
            alias.unlink()
        return

    source = Path(__file__).resolve().parents[1]
    subprocess.run(
        ["cargo", "install", "--locked", "--path", source, "--root", root],
        check=True,
        env=build_env(source),
    )
    if is_alias(alias, program):
        return
    if not os.path.lexists(alias):
        if os.name == "nt":
            os.link(program, alias)
        else:
            alias.symlink_to(program.name)
        return

    # Cargo can rename a new executable over the old one during an upgrade.
    # A Windows hard link still points to the old file until we replace it.
    if not managed or not os.path.samestat(old, alias.lstat()):
        raise ValueError(f"Cannot replace the existing command at {alias}.")
    with tempfile.TemporaryDirectory(dir=program.parent) as scratch:
        new_alias = Path(scratch) / alias.name
        os.link(program, new_alias)
        os.replace(new_alias, alias)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    default_root = os.environ.get("CARGO_INSTALL_ROOT") or os.environ.get("CARGO_HOME") or "~/.cargo"
    parser.add_argument("--root", type=Path, default=Path(default_root))
    parser.add_argument("--uninstall", action="store_true")
    options = parser.parse_args()
    try:
        install(options.root.expanduser().resolve(), options.uninstall)
    except (ValueError, OSError, subprocess.CalledProcessError) as error:
        sys.exit(str(error))
