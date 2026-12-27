#!/bin/bash
# Builds every LumaCast package into dist/: tests, Windows (setup, portable, Store, PortableApps.com),
# Flatpak and AppImage. See LumaCast-Build/all.sh. Run it through App Keys, which seals first:
#   app-keys build <this folder>
# The credit must be as its maker sealed it; compiling needs no key.
set -e
cd "$(dirname "$0")"
python3 credit/seal.py check
exec bash LumaCast-Build/all.sh "$@"
