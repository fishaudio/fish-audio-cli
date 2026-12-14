#!/usr/bin/env bash
# Run on the native Linux runner so dpkg can resolve the actual library versions.
set -euo pipefail
tag=${1:?Expected a release tag}
target=${2:?Expected a Rust target}
[[ $tag =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]]
version=${tag#v}
arch=$(dpkg --print-architecture)
case "$arch:$target" in
  amd64:x86_64-unknown-linux-gnu|arm64:aarch64-unknown-linux-gnu) ;;
  *) echo "Unsupported architecture: $arch $target" >&2; exit 1 ;;
esac
release_dir="$PWD/dist/download/$tag"
build=$(mktemp -d)
trap 'rm -rf "$build"' EXIT
mkdir -p "$build"/{debian,pkg/DEBIAN,pkg/usr/bin,pkg/usr/share/fishaudio}
tar -xzf "$release_dir/fishaudio-$tag-$target.tar.gz" -C "$build/pkg/usr/bin" fishaudio
ln -s fishaudio "$build/pkg/usr/bin/fa"
touch "$build/pkg/usr/share/fishaudio/apt"
install -Dm644 LICENSE "$build/pkg/usr/share/doc/fishaudio/copyright"
install -Dm644 THIRD_PARTY_NOTICES.txt "$build/pkg/usr/share/doc/fishaudio/THIRD_PARTY_NOTICES.txt"
cd "$build"
touch debian/control
dependencies=$(dpkg-shlibdeps -O pkg/usr/bin/fishaudio)
cat > pkg/DEBIAN/control <<EOF
Package: fishaudio
Version: $version
Architecture: $arch
Maintainer: Fish Audio <support@fish.audio>
Section: sound
Priority: optional
Depends: ${dependencies#shlibs:Depends=}, ca-certificates
Suggests: ffmpeg | mpv, alsa-utils
Homepage: https://fish.audio/
Description: Fish Audio command-line client
EOF
dpkg-deb --root-owner-group --build pkg "$release_dir/fishaudio_${version}_${arch}.deb"
