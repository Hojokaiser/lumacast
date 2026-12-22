# H.264 decoding with Cisco's OpenH264

LunaCast doesn't ship an H.264 decoder of its own. It uses Cisco's OpenH264 binary,
which each user downloads straight from Cisco when installing. Cisco pays the MPEG LA / Via LA
H.264 patent fees for that binary, so LunaCast and its users don't have to.

- **Flatpak:** the manifest adds the `org.freedesktop.Platform.openh264` extension. Flatpak fetches
  `libopenh264.so.7` from ciscobinary.openh264.org while installing.
- **AppImage:** the first start downloads the same file from Cisco into
  `~/.local/share/lumacast/openh264` and checks its SHA-256 (see `packaging/appimage/AppRun`).
- **Windows:** with "LunaCast's own receiver" on, LunaCast downloads Cisco's `openh264-2.5.1-win64.dll`
  into `%LOCALAPPDATA%\Lumacast\openh264` and checks its SHA-256. With Windows' own receiver, Windows decodes.

OpenH264 Video Codec provided by Cisco Systems, Inc.

LunaCast loads the library at run time (`apps/lumacast/src/openh264.rs`, `dlopen` on Linux,
`LoadLibrary` on Windows) and never links against it, so it starts without it.
