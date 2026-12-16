#!/usr/bin/env bash
# Every release is named after its build time: yyyy.MM.dd.HH.mm, e.g. 2026.12.14.22.30.
#
#   packaging/stamp-version.sh                    # now; run once, then build all three apps
#   packaging/stamp-version.sh 2026.12.14.22.30   # a given version
#
# Writes it to VERSION (which the apps and packaging scripts read), INSTALL.txt and the Flatpak metainfo.
# The version in Cargo.toml is internal: Cargo doesn't allow five numbers.
set -euo pipefail
cd "$(dirname "$0")/.."
new="${1:-$(date +%Y.%m.%d.%H.%M)}"
[[ "$new" =~ ^20[0-9]{2}(\.[0-9]{2}){4}$ ]] || { echo "not yyyy.MM.dd.HH.mm: $new" >&2; exit 1; }
old=$(cat VERSION)
printf '%s\n' "$new" > VERSION
sed -i "s/${old//./\\.}/$new/g" INSTALL.txt
day=$(echo "$new" | cut -d. -f1-3 | tr . -)
sed -i "0,/<release version=/s|<release version=\"[^\"]*\" date=\"[^\"]*\"|<release version=\"$new\" date=\"$day\"|" \
    packaging/flatpak/io.github.lumacast.Lumacast.metainfo.xml
echo "$new"
