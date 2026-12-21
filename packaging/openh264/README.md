# H.264 decoding with Cisco's OpenH264

LunaCast doesn't ship an H.264 decoder of its own. It uses Cisco's OpenH264 binary,
which each user downloads straight from Cisco when installing. Cisco pays the MPEG LA / Via LA
H.264 patent fees for that binary, so LunaCast and its users don't have to.

- **Flatpak:** the manifest adds the `org.freedesktop.Platform.openh264` extension. Flatpak fetches
  `libopenh264.so.7` from ciscobinary.openh264.org while installing.
- **AppImage:** the first start downloads the same file from Cisco into
  `~/.local/share/lumacast/openh264` and checks its SHA-256 (see `packaging/appimage/AppRun`).
- **Windows:** the first start downloads `openh264-2.5.1-win64.dll.bz2` from Cisco into
  `%LOCALAPPDATA%\Lumacast\openh264`, checks its SHA-256 and calls it directly
  (`apps/lumacast/src/openh264_win.rs`).

OpenH264 Video Codec provided by Cisco Systems, Inc.

This folder builds GStreamer's `openh264dec` element (from gst-plugins-bad, LGPL-2.1+) on its own,
decoder only, with the OpenH264 API headers (BSD-2-Clause). It links against a stub with the same
file name, which is not shipped: the real library comes from Cisco at install time.

`build.sh <folder with the GStreamer and OpenH264 source files> <output folder>`
