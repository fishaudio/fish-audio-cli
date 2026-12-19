"""Exercise a released installer and updater in an isolated prefix on a native runner."""
import argparse
import functools
import hashlib
import http.server
import json
import os
from pathlib import Path
import subprocess
import tempfile
import threading


def verify(feed, public):
    metadata = json.loads((feed / "latest.json").read_text())
    version = metadata["version"]
    assert metadata["tag"] == f"v{version}"
    windows = os.name == "nt"
    filename = "install.ps1" if windows else "install.sh"
    asset = feed / "download" / metadata["tag"] / filename
    with tempfile.TemporaryDirectory() as work:
        root = Path(work)
        env = {k: v for k, v in os.environ.items()
               if not k.startswith(("GH_", "GITHUB_", "FISHAUDIO_", "FISH_"))}
        env.update(FISHAUDIO_INSTALL_ROOT=work, FISHAUDIO_CONFIG_DIR=str(root / "config"))

        def run(*args):
            return subprocess.check_output(args, env=env, cwd=work, text=True).strip()

        if public:
            print("Checking anonymous installation from fish.audio", flush=True)
            installer = root / filename
            run("curl", "-q", "-fsSL", "--retry", "3", "--proto", "=https",
                f"https://fish.audio/{filename}", "-o", installer)
            assert installer.read_bytes() == asset.read_bytes(), "Unexpected public installer"
        else:
            print("Checking restricted release assets via loopback", flush=True)
            installer = asset
            handler = functools.partial(http.server.SimpleHTTPRequestHandler, directory=str(feed))
            server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), handler)
            threading.Thread(target=server.serve_forever, daemon=True).start()
            env.update(FISHAUDIO_RELEASE_BASE_URL=f"http://127.0.0.1:{server.server_port}",
                       NO_PROXY="127.0.0.1", no_proxy="127.0.0.1")

        cmd = (["pwsh", "-NoProfile", "-File", installer, "-NoPathUpdate"]
               if windows else ["sh", installer])
        app = root / "bin" / ("fishaudio.exe" if windows else "fishaudio")
        alias = app.with_name("fa.exe" if windows else "fa")

        def check(expected):
            for exe in (app, alias):
                assert run(exe, "--version") == f"fishaudio {expected}", exe
            assert json.loads(run(alias, "api", "list", "--json"))
            return hashlib.sha256(app.read_bytes()).digest()

        def uninstall():
            run(*cmd, "-Uninstall" if windows else "--uninstall")
            assert not os.path.lexists(app) and not os.path.lexists(alias)
            assert not (root / "bin/.fishaudio-notify").exists()

        try:
            run(*cmd)
            latest = check(version)
            has_policy = tuple(map(int, version.split("."))) >= (0, 3, 0)
            if has_policy:
                policy = json.loads(run(alias, "update", "policy", "--json"))
                assert policy["effective"] == ("notify" if public else "off"), policy
                assert not policy["auto_install"]
            uninstall()
            if version != "0.1.0":
                run(*cmd, "-Version" if windows else "--version", "0.1.0")
                check("0.1.0")
                report = json.loads(run(alias, "update", "--check", "--json"))
                assert report["update_available"] and report["latest_version"] == version
                result = json.loads(run(alias, "update", "--yes", "--json"))
                assert result["updated"] and check(version) == latest
                if has_policy:
                    policy = json.loads(run(app, "update", "policy", "--json"))
                    assert policy["effective"] == "off", policy
                    run(app, "update", "policy", "notify")
                    assert json.loads(run(alias, "update", "policy", "--json"))["effective"] == "notify"
                    run(alias, "update", "policy", "off")
                uninstall()
            print(f"Verified {version}, both commands, upgrade and removal")
        finally:
            if not public:
                server.shutdown()
                server.server_close()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("feed", type=Path)
    parser.add_argument("--public", action="store_true")
    args = parser.parse_args()
    verify(args.feed.resolve(), args.public)
