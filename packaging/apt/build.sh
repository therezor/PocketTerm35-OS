#!/usr/bin/env bash
# Build the signed apt repository that GitHub Pages serves.
#
#   packaging/apt/build.sh DEBS OUT
#
# DEBS is a folder of .deb files. gpg must hold the private half of the key in
# pt35-desktop.sources. Needs apt-utils and gpgv.
set -euo pipefail

sources="$(cd "$(dirname "$0")" && pwd)/pt35-desktop.sources"
debs="${1:?folder of .deb files}"
out="${2:?output folder}"
index=dists/stable/main/binary-arm64

mkdir -p "$out/pool" "$out/$index"
for deb in "$debs"/*.deb; do
  cp "$deb" "$out/pool/pt35-desktop_$(dpkg-deb -f "$deb" Version)_arm64.deb"
done
cp "$sources" "$out/"

cd "$out"
# The index is a public web page, so it leaves out the maintainer's address.
apt-ftparchive packages pool | sed '/^Maintainer:/d' > "$index/Packages"
gzip -9nk "$index/Packages"
# SHA256 only: apt fetches by the strongest hash listed, and by-hash has one.
release=$(apt-ftparchive \
  -o APT::FTPArchive::MD5=false \
  -o APT::FTPArchive::SHA1=false \
  -o APT::FTPArchive::SHA512=false \
  -o APT::FTPArchive::Release::Origin=pt35-desktop \
  -o APT::FTPArchive::Release::Label=pt35-desktop \
  -o APT::FTPArchive::Release::Suite=stable \
  -o APT::FTPArchive::Release::Codename=stable \
  -o APT::FTPArchive::Release::Architectures=arm64 \
  -o APT::FTPArchive::Release::Components=main \
  -o APT::FTPArchive::Release::Acquire-By-Hash=yes \
  release dists/stable)

# Pages caches a file for ten minutes. Fetched by hash, an index can never be
# an old copy that does not match the new InRelease.
mkdir -p "$index/by-hash/SHA256"
for file in "$index/Packages" "$index/Packages.gz"; do
  cp "$file" "$index/by-hash/SHA256/$(sha256sum "$file" | cut -d' ' -f1)"
done

gpg --batch --yes --clearsign -o dists/stable/InRelease <<< "$release"

# Signed with any other key, every device would refuse the repository.
keyring=$(mktemp)
trap 'rm -f "$keyring"' EXIT
sed -n '/BEGIN PGP/,/END PGP/{s/^ //;s/^\.$//;p}' "$sources" | gpg --batch --yes --dearmor -o "$keyring"
gpgv --quiet --keyring "$keyring" dists/stable/InRelease
