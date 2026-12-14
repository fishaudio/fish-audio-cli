# Contributing to Fish Audio CLI

Start with the regression commands in the [README](README.md). Use fixture data and loopback servers for tests. Keep credentials, recordings and generated audio out of commits. Report security issues [privately](SECURITY.md).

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
