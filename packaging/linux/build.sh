#!/usr/bin/env bash
# Package the prebuilt x86-64 Linux executable. Also works under Git Bash.
set -euo pipefail
export LC_ALL=C
cd "$(dirname "$0")/../.."
binary=${1:-target/release/beamsen}
version=$(sed -n 's/^version = "\([0-9.]*\)".*/\1/p' Cargo.toml | head -1)
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || exit 1
header=$(od -An -tx1 -N20 "$binary" | tr -d ' \n')
if [[ $header != 7f454c460201????????????????????????3e00 ]]; then
    echo "Expected an x86-64 Linux ELF executable at $binary" >&2
    exit 1
fi
glibc=$(grep -aoE 'GLIBC_[0-9]+(\.[0-9]+)+' "$binary" | sort -Vu | tail -1)
mkdir -p target/dist
stage=$(mktemp -d target/beamsen-build.XXXXXXXX)
trap 'rm -rf -- "$stage"' EXIT
export BEAMSEN_BINARY="$binary" BEAMSEN_VERSION="$version" BEAMSEN_GLIBC="${glibc#GLIBC_}"
export BEAMSEN_LICENSE="$stage/LICENSE"
cat LICENSE packaging/linux/OPENH264-LICENSE > "$BEAMSEN_LICENSE"
envsubst < packaging/linux/nfpm.yaml > "$stage/nfpm.yaml"
nfpm package --config "$stage/nfpm.yaml" --packager deb --target "$stage/beamsen_${version}_amd64.deb"
nfpm package --config "$stage/nfpm.yaml" --packager rpm --target "$stage/beamsen-$version.x86_64.rpm"

# The AppImage runtime mounts the appended SquashFS and starts AppRun.
runtime=target/packaging-tools/runtime-20251108
digest=2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d
if [[ ! -f "$runtime" ]]; then
    mkdir -p target/packaging-tools
    curl -fL --retry 3 https://github.com/AppImage/type2-runtime/releases/download/20251108/runtime-x86_64 -o "$stage/runtime"
    echo "$digest  $stage/runtime" | sha256sum --check
    mv "$stage/runtime" "$runtime"
fi
echo "$digest  $runtime" | sha256sum --check
appdir="$stage/Beamsen.AppDir"
mkdir -p "$appdir/usr/bin" "$appdir/usr/share/doc/beamsen"
install -m755 "$binary" "$appdir/usr/bin/beamsen"
install -m644 packaging/linux/beamsen.desktop assets/beamsen.png "$appdir/"
install -m644 "$BEAMSEN_LICENSE" "$appdir/usr/share/doc/beamsen/copyright"
mksquashfs "$appdir" "$stage/image.squashfs" -noappend -all-root -no-xattrs -no-progress -comp gzip \
    -p 'usr/bin/beamsen m 0755 0 0' \
    -p 'AppRun s 0777 0 0 usr/bin/beamsen' \
    -p '.DirIcon s 0777 0 0 beamsen.png'
image="$stage/Beamsen-x86_64.AppImage"
cat "$runtime" "$stage/image.squashfs" > "$image"
chmod 755 "$image"

# Set modes explicitly so archives built on NTFS carry Unix permissions.
name="beamsen-$version-linux-x64"
bundle="$stage/$name"
mkdir "$bundle"
install -m755 "$binary" "$bundle/beamsen"
install -m755 packaging/linux/install.sh "$bundle/"
install -m644 "$BEAMSEN_LICENSE" assets/beamsen.png packaging/linux/beamsen.desktop "$bundle/"
(
    cd "$stage"
    tar --owner=0 --group=0 --mode=755 -cf bundle.tar --no-recursion "$name" "$name/beamsen" "$name/install.sh"
    tar --owner=0 --group=0 --mode=644 -rf bundle.tar "$name/LICENSE" "$name/beamsen.png" "$name/beamsen.desktop"
    gzip -n -c bundle.tar > "$name.tar.gz"
)
mv "$stage"/*.deb "$stage"/*.rpm "$image" "$stage/$name.tar.gz" target/dist/
echo "Packaged Beamsen $version for Linux x64 (glibc $BEAMSEN_GLIBC+) in target/dist"
