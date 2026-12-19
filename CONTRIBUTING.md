# Contributing to Fish Audio CLI

Use fixture data and loopback servers for tests. Keep credentials, recordings and generated audio out of commits. Report security issues [privately](SECURITY.md).

## Install from a checkout

From the repository root, use stable Rust and Python 3 to install or upgrade both command names.

```sh
python3 scripts/install.py
```

On Windows run `py -3 scripts/install.py`. The installer builds one executable, `fishaudio`. The short command `fa` is a relative symlink on macOS and Linux and a hard link on Windows NTFS. Both names work in scripts and interactive shells. Plain `cargo install --locked --path .` installs the full command alone.

Add the installation root's `bin` directory to PATH. The installer uses `--root`, `CARGO_INSTALL_ROOT`, `CARGO_HOME`, or `~/.cargo`, in that order. Use the same root when upgrading or when running `scripts/install.py --uninstall`.

## Alternative installers

Sign in to GitHub CLI(`gh`) with an account that can open the [release](https://github.com/fishaudio/fish-audio-cli/releases/latest). Run the line for your shell in an empty directory. If the download reports `release not found` or HTTP 404, run `gh auth status` in that directory and check the active account.

On macOS or Linux

```sh
gh release download -R fishaudio/fish-audio-cli -p install.sh && sh install.sh --github-cli
```

In Windows PowerShell

```powershell
gh release download -R fishaudio/fish-audio-cli -p install.ps1; if ($LASTEXITCODE) { throw 'Installer download failed' }; & .\install.ps1 -GitHubCli
```

To upgrade, repeat the line in a fresh directory. To pin a release, pass its tag to `gh release download` and the matching version to the installer with `--version` or `-Version`.

The default install directory is `~/.local/bin`. Override the installation root with `FISHAUDIO_INSTALL_ROOT` or the installer's `--root` / `-Root` option. When installing from a release mirror, use `FISHAUDIO_RELEASE_BASE_URL` or `--base-url` / `-BaseUrl` and omit the GitHub CLI flag. To uninstall, run the same script with `--uninstall` on macOS/Linux or `-Uninstall` on Windows.

## Making changes

When changing a command, exercise it through the binary. Cover the help text, JSON output, exit status and failure behavior. Document when a request can safely be retried.

For an API change, download the public specification and run `python3 scripts/check_catalog.py openapi.json`. Review changed routes, scopes and parameters before using `--refresh-docs` to regenerate response codes and schemas. Review the generated diff and rerun the checker without the flag.

After a dependency change, run the following from the repository root with Python 3.11 or newer and stable Rust.

```sh
cargo fetch --locked
python3 scripts/third_party.py
python3 scripts/third_party.py --check
```

Review new licenses, source URLs and copyright notices before committing the updated file. The five release targets include build dependencies. The generator reads unpacked crates offline and uses [upstream workspace notices](scripts/licenses/README.md) for packages that omit them. Keep the targets in sync with the release matrix.

Submit a pull request with a short explanation of the change and the checks you ran.

## Run the regression suite

Pull requests and pushes run the regression suite with loopback-only networking on Linux and macOS. Run the Linux check locally with Docker and BuildKit:

```sh
docker build --progress=plain -f tests/offline.Dockerfile .
```

The build downloads Rust dependencies first. The Rust and installer tests then run with only loopback networking, synthetic credentials and fixture audio. They can run without a Fish Audio account or API credit. Hardware playback is an opt-in test.

Run the native tests locally.

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
python3 -m unittest discover -s tests -p 'test_*.py'
```

To compare the catalog with the public API, run this separate online check.

```sh
(
  set -e
  spec=$(mktemp)
  trap 'rm -f "$spec"' EXIT
  curl -fsSL https://docs.fish.audio/api-reference/openapi.json -o "$spec"
  python3 scripts/check_catalog.py "$spec"
)
```

The Python suite checks README examples offline. Keep shell examples copyable and avoid commands that force an upgrade, delete a resource or expose a credential. Link to the relevant guide for those tasks.

## Publish a release

Set the package version in `Cargo.toml`, update `Cargo.lock` and merge the reviewed change into `main`. Wait for the regression workflow to pass. From a clean checkout of that exact commit, use Python 3.11 or newer to read the version and tag the release.

```sh
version=$(python3 -c 'import tomllib; print(tomllib.load(open("Cargo.toml", "rb"))["package"]["version"])') &&
  git tag -a "v$version" -m "Fish Audio CLI $version" &&
  git push origin "refs/tags/v$version"
```

The Release workflow verifies the main regression and security jobs for the exact commit, scans for secrets and known dependency vulnerabilities, then checks that the tag matches the package version and points to a commit on `main`. It builds and runs the packaged executable on each target, then publishes the archives, `SHA256SUMS`, installers and update metadata to GitHub Releases.

## Publish to Homebrew and APT

Stable tag releases also produce native amd64 and arm64 Debian packages. After **Release** succeeds, check the separate [Publish package repositories](.github/workflows/distribute.yml) run on `main`. It syncs only the latest public stable tag and verifies the build commit before using the published checksums and archives. Rebuilding that tag can retry the sync without replacing the release. Check both sync jobs and the APT Pages deployment before announcing availability.

For initial setup:

1. Install a dedicated GitHub App with Contents read/write access on `fishaudio/homebrew-tap` and `fishaudio/apt` only. Allow it to push to their default `main` branches. Set the CLI repository variable `DISTRIBUTION_APP_CLIENT_ID` for this app. Restrict the `distribution` GitHub environment to `main` and protected `v*` tags. Store `DISTRIBUTION_APP_PRIVATE_KEY` in that environment.
2. Store a dedicated ASCII-armored, noninteractive OpenPGP signing key in the same environment as `APT_SIGNING_KEY`. Keep a secure backup. Enable GitHub Pages on the root of the APT repository's `main` branch. The first sync publishes the public key. A different key requires an explicit rotation.
3. Run **Publish package repositories** from `main` after making the release public, or to retry a failed sync. Both channels can be retried independently. Verify the formula and the signed APT index after Pages deployment before announcing availability.

## Check a published release

Each package repository publishes `updates/fishaudio/latest.json` in the same
commit as its formula or signed APT index. The distribution job checks the
version, target coverage and release digests before updating the file. Confirm
`fa update --check --json` reports the correct channel on each package install.
An unavailable or mismatched feed should never direct a managed installation
to a standalone binary.

Run [Verify release installation](.github/workflows/verify-install.yml) from Actions on `main`. It exercises both commands, upgrade and removal in temporary directories. For a public release it compares the installers served by fish.audio with GitHub assets and uses anonymous downloads. For a restricted release it serves authenticated downloads on loopback. The macOS job installs the release using a temporary Homebrew tap.

Maintainers can also select the APT signing check. It uses the protected distribution environment to sign a temporary index and install the package on the runner. These checks do not push to the package repositories.
