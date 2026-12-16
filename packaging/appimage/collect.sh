#!/bin/bash
# Runs INSIDE the Flatpak runtime (org.freedesktop.Platform 25.08 with codecs-extra):
# copies the LunaCast programs, the GStreamer plugins they use and every library they need,
# down to glibc, into an AppDir. Then it runs on any distribution with nothing installed.
#   collect.sh <flatpak build dir>/files <AppDir>
set -euo pipefail
app="$1"; out="$2"
gst=/usr/lib/x86_64-linux-gnu/gstreamer-1.0
extra=/usr/lib/x86_64-linux-gnu/codecs-extra/lib
rm -rf "$out"; mkdir -p "$out/bin" "$out/lib/gstreamer-1.0" "$out/libexec"
cp "$app/bin/lumacast" "$app/bin/lumacastd" "$out/bin/"
# Only the plugins the playback pipeline uses (see crates/receiver/src/media.rs).
for p in coreelements udp rtpmanager rtp mpegtsdemux videoparsersbad audioparsers playback \
         typefindfunctions audioconvert audioresample videoconvertscale autodetect app \
         pulseaudio alsa volume libav; do
    cp "$gst/libgst$p.so" "$out/lib/gstreamer-1.0/"
done
# Libraries Slint loads with dlopen, so ldd can't see them.
extras=$(ls /usr/lib/x86_64-linux-gnu/{libwayland-client,libwayland-cursor,libxkbcommon,libxkbcommon-x11,libX11-xcb,libX11,libXcursor,libXi,libXrandr,libxcb}.so.? 2>/dev/null)
export LD_LIBRARY_PATH=$extra
for f in "$out"/bin/* "$out"/lib/gstreamer-1.0/*.so $extras; do
    ldd "$f" | awk '/=> \//{print $3} /^\t\/.*ld-linux/{print $1}'
    echo "$f" | grep -v "^$out" || true
done | sort -u | while read -r lib; do
    case "$lib" in "$out"/*) continue;; esac
    cp -L "$lib" "$out/lib/"
done
cp -L /lib64/ld-linux-x86-64.so.2 "$out/lib/" 2>/dev/null || cp -L /usr/lib/x86_64-linux-gnu/ld-linux-x86-64.so.2 "$out/lib/"
# Data a bare system may lack: keyboard layouts, X11 locale names, a font and font settings.
mkdir -p "$out/share/fonts" "$out/etc/fonts"
cp -rL /usr/share/X11/xkb "$out/share/xkb"
cp -rL /usr/share/X11/locale "$out/share/x11-locale"
cp -r /usr/share/fonts/dejavu "$out/share/fonts/"
cp -r /etc/fonts/conf.d "$out/etc/fonts/" 2>/dev/null || true
cat > "$out/etc/fonts/fonts.conf" <<'CONF'
<?xml version="1.0"?>
<!DOCTYPE fontconfig SYSTEM "urn:fontconfig:fonts.dtd">
<fontconfig>
  <dir prefix="relative">../../share/fonts</dir>
  <dir>/usr/share/fonts</dir>
  <dir prefix="xdg">fonts</dir>
  <cachedir prefix="xdg">lumacast/fontconfig</cachedir>
  <include ignore_missing="yes">conf.d</include>
</fontconfig>
CONF
du -sh "$out"
