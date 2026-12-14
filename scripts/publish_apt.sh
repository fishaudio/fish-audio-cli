#!/usr/bin/env bash
# Publish to a GitHub Pages checkout. Keep older pool files for cached indexes.
set -euo pipefail
tag=${1:?Expected a release tag}
repo=${2:?Expected an APT checkout}
[[ $tag =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]]
version=${tag#v}
assets="$PWD/dist/download/$tag"
cd "$repo"
mkdir -p pool/main/f/fishaudio
touch .nojekyll
for arch in amd64 arm64; do
  file="fishaudio_${version}_${arch}.deb"
  deb="$assets/$file"
  [[ $(dpkg-deb -f "$deb" Package) == fishaudio ]]
  [[ $(dpkg-deb -f "$deb" Architecture) == "$arch" ]]
  [[ $(dpkg-deb -f "$deb" Version) == "$version" ]]
  dest="pool/main/f/fishaudio/$file"
  if [[ -f $dest ]]; then
    cmp "$deb" "$dest"
  else
    cp "$deb" "$dest"
  fi
  index="dists/stable/main/binary-$arch"
  mkdir -p "$index"
  dpkg-scanpackages --arch "$arch" pool /dev/null > "$index/Packages"
  gzip -9nc "$index/Packages" > "$index/Packages.gz"
done

export GNUPGHOME
GNUPGHOME=$(mktemp -d)
trap 'rm -rf "$GNUPGHOME"' EXIT
gpg --batch --import <<< "${APT_SIGNING_KEY:?Set the armored APT signing key}"
unset APT_SIGNING_KEY
gpg --batch --export > "$GNUPGHOME/key.gpg"
if [[ -f fishaudio.gpg ]]; then
  cmp fishaudio.gpg "$GNUPGHOME/key.gpg" || { echo "Unexpected signing key change" >&2; exit 1; }
else
  cp "$GNUPGHOME/key.gpg" fishaudio.gpg
fi
cd dists/stable
# Reuse the existing signature on an identical retry.
if [[ -f InRelease ]] && git diff --quiet HEAD -- main && git ls-files --error-unmatch InRelease >/dev/null; then
  gpgv --keyring "$PWD/../../fishaudio.gpg" InRelease
  exit 0
fi
rm -f Release Release.gpg InRelease
apt-ftparchive -o APT::FTPArchive::Release::Origin="Fish Audio" \
  -o APT::FTPArchive::Release::Suite=stable \
  -o APT::FTPArchive::Release::Codename=stable \
  -o APT::FTPArchive::Release::Architectures="amd64 arm64" \
  -o APT::FTPArchive::Release::Components=main release . > "$GNUPGHOME/Release"
mv "$GNUPGHOME/Release" Release
gpg --batch --digest-algo SHA256 --clearsign -o InRelease Release
gpg --batch --digest-algo SHA256 --armor --detach-sign -o Release.gpg Release
gpgv --keyring "$PWD/../../fishaudio.gpg" InRelease
