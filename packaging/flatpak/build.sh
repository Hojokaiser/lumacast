#!/usr/bin/env bash
# Build and install the LumaCast Flatpak for the current user.
#
#   ./build.sh            build + install
#   ./build.sh --bundle   also write lumacast.flatpak (a single file you can copy to other machines)
#
# Needs: flatpak, flatpak-builder, python3 (3.11+).
set -euo pipefail
cd "$(dirname "$0")"

APP=io.github.lumacast.Lumacast
BRANCH=25.08

for tool in flatpak flatpak-builder python3; do
    command -v "$tool" >/dev/null || { echo "missing: $tool" >&2; exit 1; }
done

echo "==> Runtimes"
flatpak remote-add --user --if-not-exists flathub https://dl.flathub.org/repo/flathub.flatpakrepo
flatpak install --user -y --noninteractive flathub \
    "org.freedesktop.Platform//$BRANCH" \
    "org.freedesktop.Sdk//$BRANCH" \
    "org.freedesktop.Sdk.Extension.rust-stable//$BRANCH" \
    "org.freedesktop.Platform.codecs-extra//$BRANCH-extra"

echo "==> Offline crate list"
python3 gen-cargo-sources.py ../../Cargo.lock cargo-sources.json

echo "==> Build"
flatpak-builder --user --install --force-clean --repo=repo build-dir "$APP.yml"

if [[ "${1:-}" == "--bundle" ]]; then
    echo "==> Bundle"
    flatpak build-bundle repo lumacast.flatpak "$APP" \
        --runtime-repo=https://dl.flathub.org/repo/flathub.flatpakrepo
    echo "wrote $(pwd)/lumacast.flatpak"
fi

echo "==> Checks"
if flatpak run --command=sh "$APP" -c 'command -v gst-launch-1.0' >/dev/null; then
    echo "gst-launch-1.0: ok"
else
    echo "WARNING: gst-launch-1.0 not found in the runtime; video playback will fail" >&2
fi

cat <<EOF

Installed $APP.
Run:     flatpak run $APP
Config:  ~/.var/app/$APP/config/lumacast/lumacast.toml  (created on first run)
Logs:    switch on Settings → Display → Log file; then ~/.var/app/$APP/cache/lumacast/lumacast.log

For Wi-Fi discovery, wpa_supplicant must run with -u (D-Bus) and your user
must be allowed to talk to it. See ../dbus/README.md.
EOF
