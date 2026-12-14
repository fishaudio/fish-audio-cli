#!/usr/bin/env bash
# Ubuntu x86-64 CI. Verify both utilities before executing them.
set -euo pipefail
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
fetch() {
  curl -fsSL --retry 3 --proto '=https' --proto-redir '=https' "$1" -o "$work/tool.tar.gz"
  printf '%s  %s\n' "$2" "$work/tool.tar.gz" | sha256sum --check --strict
  tar -xzf "$work/tool.tar.gz" -C "$work" "$3"
}
fetch https://github.com/gitleaks/gitleaks/releases/download/v8.30.0/gitleaks_8.30.0_linux_x64.tar.gz \
  79a3ab579b53f71efd634f3aaf7e04a0fa0cf206b7ed434638d1547a2470a66e gitleaks
"$work/gitleaks" git --no-banner --redact --log-opts=--all .
"$work/gitleaks" dir --no-banner --redact .
audit=cargo-audit-x86_64-unknown-linux-gnu-v0.23.0
fetch "https://github.com/rustsec/rustsec/releases/download/cargo-audit/v0.23.0/$audit.tgz" \
  b77993532b253fcbf550996d7716465ec3d734d4e74e7f87bfb65a19add0fb59 "$audit/cargo-audit"
"$work/$audit/cargo-audit" audit
