#!/usr/bin/env bash
# Makes the three Windows downloads from build/windows/msix-layout (run build-windows.sh first):
#   dist/lumacast-<version>-windows-setup.exe     standard install: Start menu, Installed apps, uninstaller
#   dist/lumacast-<version>-windows-portable.exe  the program itself, nothing to install
#   dist/lumacast-<version>-windows-store.msix    Microsoft Store package (unsigned; the Store signs it)
# Runs on Linux; no Windows tools needed.
set -euo pipefail
root="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$root"
layout="$root/build/windows/msix-layout"
version=$(cat VERSION)
target=x86_64-pc-windows-gnu
target_dir="${CARGO_TARGET_DIR:-$root/target}"
mkdir -p dist

echo "==> setup"
LUMACAST_EXE="$layout/lumacast.exe" cargo build --release --target $target -p lumacast-setup
cp "$target_dir/$target/release/lumacast-setup.exe" "dist/lumacast-$version-windows-setup.exe"

echo "==> portable"
cp "$layout/lumacast.exe" "dist/lumacast-$version-windows-portable.exe"

echo "==> Store package"
python3 packaging/windows/msix.py pack "$layout" "$version" "dist/lumacast-$version-windows-store.msix"
ls -l dist/lumacast-"$version"-windows-*
