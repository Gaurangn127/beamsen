#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
version=$(sed -n 's/^version = "\([0-9.]*\)".*/\1/p' Cargo.toml | head -1)
cd target/dist
files=(
    "Beamsen-$version-windows-x64-setup.exe"
    "Beamsen-$version-windows-x64-portable.exe"
    "Beamsen-$version-x86_64.AppImage"
    "beamsen_${version}_amd64.deb"
    "beamsen-$version.x86_64.rpm"
    "beamsen-$version-linux-x64.tar.gz"
)
sha256sum "${files[@]}" > SHA256SUMS.tmp
mv SHA256SUMS.tmp SHA256SUMS
sha256sum -c SHA256SUMS
