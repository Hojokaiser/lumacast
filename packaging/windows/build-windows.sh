#!/usr/bin/env bash
# Cross-builds the Lumacast Windows app (x86_64) from Linux and lays out the MSIX contents.
#
#   packaging/windows/build-windows.sh
#
# Needs: Rust target x86_64-pc-windows-gnu, MinGW-w64 (Ubuntu: gcc-mingw-w64-x86-64,
# g++-mingw-w64-x86-64), rsvg-convert (librsvg2-bin) and python3.
# Writes build/windows/msix-layout/. build-msix.ps1 (on Windows) packs it into the .msix.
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
for scale in 100 200 400; do
    png $((50 * scale / 100))  "$a/StoreLogo.scale-$scale.png"
    png $((150 * scale / 100)) "$a/Square150x150Logo.scale-$scale.png"
    png $((44 * scale / 100))  "$a/Square44x44Logo.scale-$scale.png"
done
for s in 16 24 32 48 256; do
    png $s "$a/Square44x44Logo.targetsize-$s.png"
    png $s "$a/Square44x44Logo.targetsize-${s}_altform-unplated.png"
done
grep -m1 '^version' Cargo.toml | cut -d'"' -f2 > "$layout/../version.txt"
ls -l "$layout/lumacast.exe"
