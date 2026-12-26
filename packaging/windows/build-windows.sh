#!/usr/bin/env bash
# Cross-builds the LumaCast Windows app (x86_64) from Linux and lays out the MSIX contents.
#
#   packaging/windows/build-windows.sh
#
# Needs: Rust target x86_64-pc-windows-gnu, MinGW-w64 (Ubuntu: gcc-mingw-w64-x86-64,
# g++-mingw-w64-x86-64), rsvg-convert (librsvg2-bin) and python3.
# Writes build/windows/msix-layout/. package-windows.sh turns it into the downloads.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$here/../.." && pwd)"
app="$root/apps/lumacast"
svg="$root/packaging/flatpak/io.github.lumacast.Lumacast.svg"
target=x86_64-pc-windows-gnu
layout="$root/build/windows/msix-layout"

png() { rsvg-convert -w "$1" -h "$1" "$svg" -o "$2"; }

echo "==> icon"
if [[ ! -f "$app/windows/lumacast.ico" || "$svg" -nt "$app/windows/lumacast.ico" ]]; then
    work=$(mktemp -d)
    for s in 16 24 32 48 64 256; do png $s "$work/$s.png"; done
    mkdir -p "$app/windows"
    python3 "$here/make-ico.py" "$app/windows/lumacast.ico" "$work"/{16,24,32,48,64,256}.png
    rm -rf "$work"
fi

echo "==> lumacast.exe"
cd "$root"
cargo build --release --target $target -p lumacast
target_dir="${CARGO_TARGET_DIR:-$root/target}"
exe="$target_dir/$target/release/lumacast.exe"
x86_64-w64-mingw32-strip "$exe"

echo "==> MSIX layout"
rm -rf "$layout"
mkdir -p "$layout/Assets"
cp "$exe" "$layout/lumacast.exe"
a="$layout/Assets"
# Plain names, so the package needs no resource index (resources.pri) and builds on Linux.
png 50  "$a/StoreLogo.png"
png 150 "$a/Square150x150Logo.png"
png 44  "$a/Square44x44Logo.png"
# PortableApps.com icons (package-portableapps.sh)
icons="$layout/../portableapps-icons"
rm -rf "$icons" && mkdir -p "$icons"
for s in 16 32 75 128; do png $s "$icons/appicon_$s.png"; done
cp VERSION "$layout/../version.txt"
ls -l "$layout/lumacast.exe"
