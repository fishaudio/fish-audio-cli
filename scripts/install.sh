#!/bin/sh
# Download, verify, and install the precompiled Fish Audio CLI (fishaudio + fa).
set -eu

DEFAULT_BASE_URL="https://github.com/fishaudio/fish-audio-cli/releases"
DEFAULT_GITHUB_API="https://api.github.com/repos/fishaudio/fish-audio-cli/releases/latest"

VERSION=""
INSTALL_ROOT="${FISHAUDIO_INSTALL_ROOT:-$HOME/.local}"
BASE_URL="${FISHAUDIO_RELEASE_BASE_URL:-$DEFAULT_BASE_URL}"
UNINSTALL=0
GITHUB_CLI=0

usage() {
  cat <<'EOF'
Install or uninstall the precompiled Fish Audio CLI (fishaudio and fa).

Usage:
  install.sh [options]

Options:
  --version <VERSION>   Install a specific release version (e.g. 0.1.0 or v0.1.0)
  --root <DIR>          Installation root (default: $FISHAUDIO_INSTALL_ROOT or ~/.local)
  --base-url <URL>      Release base URL (default: $FISHAUDIO_RELEASE_BASE_URL or GitHub Releases)
  --github-cli          Download using an authenticated GitHub CLI (gh)
  --uninstall           Remove fishaudio and its managed fa symlink from <root>/bin
  -h, --help            Show this help text
EOF
}

die() {
  printf 'error: %s\n' "$*" >&2
  exit 1
}

while [ "$#" -gt 0 ]; do
  case "$1" in
    --version)
      [ "$#" -ge 2 ] || die "--version requires a value"
      VERSION="$2"
      shift 2
      ;;
    --root)
      [ "$#" -ge 2 ] || die "--root requires a value"
      INSTALL_ROOT="$2"
      shift 2
      ;;
    --base-url)
      [ "$#" -ge 2 ] || die "--base-url requires a value"
      BASE_URL="$2"
      shift 2
      ;;
    --github-cli)
      GITHUB_CLI=1
      shift
      ;;
    --uninstall)
      UNINSTALL=1
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      die "Unknown argument: $1"
      ;;
  esac
done

BASE_URL="${BASE_URL%/}"
BIN_DIR="$INSTALL_ROOT/bin"
PROGRAM_PATH="$BIN_DIR/fishaudio"
ALIAS_PATH="$BIN_DIR/fa"
NOTICE_MARKER="$BIN_DIR/.fishaudio-notify"

remove_notice_marker() {
  if [ -f "$NOTICE_MARKER" ] && [ ! -s "$NOTICE_MARKER" ] && [ ! -L "$NOTICE_MARKER" ]; then
    rm -f "$NOTICE_MARKER"
  fi
}

check_foreign_alias() {
  if [ -L "$ALIAS_PATH" ]; then
    link_target="$(readlink "$ALIAS_PATH" || true)"
    if [ "$link_target" != "fishaudio" ] && [ "$link_target" != "$PROGRAM_PATH" ]; then
      die "$ALIAS_PATH already exists as a symlink to '$link_target' and belongs to another installation."
    fi
  elif [ -e "$ALIAS_PATH" ]; then
    if [ ! -e "$PROGRAM_PATH" ] || [ ! "$ALIAS_PATH" -ef "$PROGRAM_PATH" ]; then
      die "$ALIAS_PATH already exists and belongs to another installation."
    fi
  fi
}

if [ "$UNINSTALL" -eq 1 ]; then
  check_foreign_alias
  remove_notice_marker
  if [ -L "$ALIAS_PATH" ]; then
    rm -f "$ALIAS_PATH"
  elif [ -e "$ALIAS_PATH" ] && [ -e "$PROGRAM_PATH" ] && [ "$ALIAS_PATH" -ef "$PROGRAM_PATH" ]; then
    rm -f "$ALIAS_PATH"
  fi
  if [ -e "$PROGRAM_PATH" ] || [ -L "$PROGRAM_PATH" ]; then
    rm -f "$PROGRAM_PATH"
    printf 'Removed %s\n' "$PROGRAM_PATH"
  else
    printf 'fishaudio is not installed at %s\n' "$PROGRAM_PATH"
  fi
  exit 0
fi

detect_target() {
  os="$(uname -s)"
  arch="$(uname -m)"
  case "$os" in
    Darwin) os_part="apple-darwin" ;;
    Linux) os_part="unknown-linux-gnu" ;;
    *) die "Unsupported operating system: $os" ;;
  esac
  case "$arch" in
    x86_64|amd64) arch_part="x86_64" ;;
    arm64|aarch64) arch_part="aarch64" ;;
    *) die "Unsupported CPU architecture: $arch" ;;
  esac
  printf '%s-%s\n' "$arch_part" "$os_part"
}

fetch_to_file() {
  url="$1"
  dest="$2"
  if command -v curl >/dev/null 2>&1; then
    curl -fsSL -A "fish-audio-cli-installer" "$url" -o "$dest"
  elif command -v wget >/dev/null 2>&1; then
    wget -q -U "fish-audio-cli-installer" -O "$dest" "$url"
  else
    die "Neither curl nor wget is installed. Install one of them and retry."
  fi
}

sha256_of() {
  file="$1"
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$file" | awk '{print tolower($1)}'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$file" | awk '{print tolower($1)}'
  elif command -v openssl >/dev/null 2>&1; then
    openssl dgst -sha256 "$file" | awk '{print tolower($NF)}'
  else
    die "No SHA-256 tool found (need sha256sum, shasum, or openssl)."
  fi
}

normalize_version() {
  raw="$1"
  ver="${raw#v}"
  case "$ver" in
    ""|*..*|*/*|*" "*) die "Invalid version: $raw" ;;
  esac
  if ! printf '%s\n' "$ver" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$'; then
    die "Invalid semantic version: $raw"
  fi
  printf '%s\n' "$ver"
}

extract_json_version() {
  json_file="$1"
  parsed="$(sed -n 's/.*"tag_name"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "$json_file" | head -n 1)"
  if [ -z "$parsed" ]; then
    parsed="$(sed -n 's/.*"version"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "$json_file" | head -n 1)"
  fi
  if [ -z "$parsed" ]; then
    parsed="$(sed -n 's/.*"tag"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "$json_file" | head -n 1)"
  fi
  printf '%s\n' "$parsed"
}

resolve_latest_version() {
  if [ "$GITHUB_CLI" -eq 1 ]; then
    tag="$(gh release view --repo fishaudio/fish-audio-cli --json tagName --jq .tagName)" || die "Could not read the latest release with gh."
    normalize_version "$tag"
    return
  fi
  tmp_meta="$1/latest.json"
  if [ "$BASE_URL" = "$DEFAULT_BASE_URL" ]; then
    if fetch_to_file "$DEFAULT_GITHUB_API" "$tmp_meta" 2>/dev/null; then
      ver="$(extract_json_version "$tmp_meta")"
      if [ -n "$ver" ]; then
        normalize_version "$ver"
        return
      fi
    fi
    if command -v curl >/dev/null 2>&1; then
      loc="$(curl -fsSI -o /dev/null -w '%{redirect_url}' "$BASE_URL/latest" 2>/dev/null || true)"
      if [ -n "$loc" ]; then
        tag="${loc##*/}"
        if [ "$tag" != "latest" ] && [ -n "$tag" ]; then
          normalize_version "$tag"
          return
        fi
      fi
    fi
    die "No published release found at $BASE_URL. Pass --version or set FISHAUDIO_RELEASE_BASE_URL."
  else
    if fetch_to_file "$BASE_URL/latest.json" "$tmp_meta" 2>/dev/null; then
      ver="$(extract_json_version "$tmp_meta")"
      if [ -n "$ver" ]; then
        normalize_version "$ver"
        return
      fi
    fi
    die "Could not determine latest version from $BASE_URL/latest.json."
  fi
}

check_foreign_alias
TARGET="$(detect_target)"
NOTICES=keep
if [ -n "$VERSION" ] || [ "$BASE_URL" != "$DEFAULT_BASE_URL" ]; then
  NOTICES=off
elif [ ! -e "$PROGRAM_PATH" ] && [ ! -L "$PROGRAM_PATH" ] && [ ! -e "$ALIAS_PATH" ] && [ ! -L "$ALIAS_PATH" ]; then
  NOTICES=notify
fi

TMPDIR_WORK="$(mktemp -d)"
cleanup() {
  rm -rf "$TMPDIR_WORK"
}
trap cleanup EXIT INT TERM

if [ -n "$VERSION" ]; then
  VERSION="$(normalize_version "$VERSION")"
else
  VERSION="$(resolve_latest_version "$TMPDIR_WORK")"
fi

TAG="v$VERSION"
ARCHIVE="fishaudio-${TAG}-${TARGET}.tar.gz"
SUMS_FILE="$TMPDIR_WORK/SHA256SUMS"
ARCHIVE_FILE="$TMPDIR_WORK/$ARCHIVE"

printf 'Downloading %s...\n' "$ARCHIVE"
if [ "$GITHUB_CLI" -eq 1 ]; then
  gh release download "$TAG" --repo fishaudio/fish-audio-cli --dir "$TMPDIR_WORK" --pattern SHA256SUMS --pattern "$ARCHIVE"
else
  fetch_to_file "$BASE_URL/download/$TAG/SHA256SUMS" "$SUMS_FILE" || die "Failed to download SHA256SUMS for $TAG"
  fetch_to_file "$BASE_URL/download/$TAG/$ARCHIVE" "$ARCHIVE_FILE" || die "Failed to download $ARCHIVE"
fi

EXPECTED_SHA="$(awk -v name="$ARCHIVE" '
  $0 !~ /^[[:space:]]*#/ && NF >= 2 {
    f = $2
    sub(/^\*/, "", f)
    if (f == name) { print tolower($1); exit }
  }
' "$SUMS_FILE")"

[ -n "$EXPECTED_SHA" ] || die "SHA256SUMS does not contain an entry for $ARCHIVE"

ACTUAL_SHA="$(sha256_of "$ARCHIVE_FILE")"
if [ "$ACTUAL_SHA" != "$EXPECTED_SHA" ]; then
  die "SHA-256 checksum mismatch for $ARCHIVE (expected $EXPECTED_SHA, got $ACTUAL_SHA)"
fi

EXTRACT_DIR="$TMPDIR_WORK/extract"
mkdir -p "$EXTRACT_DIR"
tar -xzf "$ARCHIVE_FILE" -C "$EXTRACT_DIR"

EXTRACTED_BIN="$EXTRACT_DIR/fishaudio"
if [ ! -f "$EXTRACTED_BIN" ]; then
  EXTRACTED_BIN="$(find "$EXTRACT_DIR" -type f -name fishaudio | head -n 1)"
fi
[ -n "$EXTRACTED_BIN" ] && [ -f "$EXTRACTED_BIN" ] || die "Archive $ARCHIVE did not contain fishaudio binary"

chmod 755 "$EXTRACTED_BIN"
if ! VER_OUT="$("$EXTRACTED_BIN" --version 2>&1)"; then
  die "Downloaded binary failed to run on this system ($VER_OUT). On Linux, glibc is required."
fi

mkdir -p "$BIN_DIR"
STAGED_BIN="$BIN_DIR/.fishaudio.tmp.$$"
STAGED_LINK="$BIN_DIR/.fa.tmp.$$"

cp "$EXTRACTED_BIN" "$STAGED_BIN"
chmod 755 "$STAGED_BIN"
mv -f "$STAGED_BIN" "$PROGRAM_PATH"

rm -f "$STAGED_LINK"
ln -s fishaudio "$STAGED_LINK"
mv -f "$STAGED_LINK" "$ALIAS_PATH"

printf 'Installed %s to %s (alias: %s)\n' "$VER_OUT" "$PROGRAM_PATH" "$ALIAS_PATH"

if [ "$NOTICES" = off ]; then
  remove_notice_marker
elif [ "$NOTICES" = notify ] && [ ! -e "$NOTICE_MARKER" ] && [ ! -L "$NOTICE_MARKER" ]; then
  if (umask 077; set -C; : > "$NOTICE_MARKER") 2>/dev/null; then
    printf '%s\n' 'New installs check GitHub daily after interactive online commands. No automatic installs. To disable, run fa update policy off.'
  fi
fi

case ":${PATH:-}:" in
  *":$BIN_DIR:"*) ;;
  *)
    printf '\nAdd %s to your PATH to run `fa` and `fishaudio`:\n' "$BIN_DIR"
    printf '  export PATH="%s:$PATH"\n' "$BIN_DIR"
    ;;
esac
