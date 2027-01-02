# Developing LumaCast

A modern, open Miracast receiver for Linux (x86_64 and aarch64), Windows (x86_64) and Android TV.
It works like Windows 11 Wireless Display, but **the receiver stays on your Wi-Fi**,
has a proper settings UI, and lets you control the PC with the receiver's keyboard and mouse.

> The app is called LumaCast (lumen + cast). The code, crates and app ID spell it in lowercase, `lumacast` (app ID `io.github.lumacast.Lumacast`).

## How it stays connected to Wi-Fi

| Mode | How it streams | Wi-Fi impact |
|---|---|---|
| **MICE** (Miracast over Infrastructure, default) | Over your normal LAN; Windows connects to TCP 7250 | None. The receiver never leaves your network. |
| Wi-Fi Direct fallback | P2P group owned by the receiver | Needs an adapter with station + P2P-GO concurrency. Single-channel chips must use the router's channel while connected. |

## Layout

```
crates/
  wfd-core/     sans-IO RTSP codec + WFD sink state machine (M1–M16), video/audio negotiation
  mice/         MS-MICE message codec (TCP 7250) + discovery data (WFD IE, WPS vendor ext)
  uibc/         keyboard/mouse back-channel encoder (Generic + HID)
  wifi-config/  band / channel / Wi-Fi 4–7 / width model, validation, wpa_supplicant settings
  receiver/     the engine: advertising, MICE listener, WFD session, status events, RTP/MPEG-TS demuxer
apps/
  lumacast/     the app: shared Slint TV UI (ui/) for Linux, Windows and Android TV
                  Linux video: GStreamer → appsink → UI;  Android: MediaCodec + AAudio
                  Linux and Windows: own playback (Cisco's OpenH264, LPCM, AAC-LC); WASAPI on Windows
  lumacastd/    headless receiver (video opens in a GStreamer window)
config/         example configuration
packaging/      flatpak/, android/ (APK manifest, banner, build-apk.sh), windows/ (MSIX), dbus/, systemd/
```

The UI logic (screens, remote-control focus, Wi-Fi rules) is plain Rust in
`apps/lumacast/src/state.rs`, so the APK and the Flatpak behave identically.

## Releases

| Platform | Package |
|---|---|
| Linux | Flatpak (`1-`, `2-`, `3-lumacast-<version>.flatpak`) and AppImage (`lumacast-<version>-linux.AppImage`) |
| Windows | Setup (`-windows-setup.exe`), portable (`-windows-portable.exe`), PortableApps.com (`LumaCastPortable_<version>_English.paf.exe`) and Microsoft Store (`-windows-store.msix`) |
| Android TV | No download: Android does not let it receive casts. Code only, on hold |

`dist/` holds only these packages. `lumacastd` and the `cargo` commands below are for development.

## Build

```sh
cargo test --workspace
cargo run --release -p lumacast                                       # the app
cargo build --release -p lumacastd                                    # headless receiver
```

Linux needs the GStreamer development packages (`libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev`)
and `gstreamer1.0-libav` for H.264. Keys: arrows move, Enter selects, Esc goes back, F11 full screen.

Developer tools:
- `crates/receiver/examples/fake_source.rs` pretends to be a Windows PC (MICE + RTSP + a test video stream).
- `cargo run -p lumacast --features screenshots` with `LUMACAST_SCREENSHOTS=<dir>` saves every screen as PNG.

Runtime dependencies on Linux: `wpa_supplicant` (with P2P), `gstreamer1.0-plugins-{base,good,bad}`,
plus a hardware decoder (`gstreamer1.0-vaapi`/`va` on Intel/AMD, V4L2 on ARM).

```sh
lumacastd default-config > /etc/lumacast/lumacast.toml
lumacastd --config /etc/lumacast/lumacast.toml wifi-plan   # check radio settings
lumacastd --config /etc/lumacast/lumacast.toml run
```

## Flatpak

On a Linux machine with `flatpak`, `flatpak-builder` and `python3`:

```sh
cd packaging/flatpak
./build.sh            # installs io.github.lumacast.Lumacast for your user
./build.sh --bundle   # also writes lumacast.flatpak to copy to other machines
flatpak run io.github.lumacast.Lumacast
```

- **Config:** `~/.var/app/io.github.lumacast.Lumacast/config/lumacast/lumacast.toml`, created on first run.
- **PCs on your network** (GNOME Network Displays, Win+K over the network) cast with no setup.
- **Phones and Win+K** need Wi-Fi Direct, which only root may configure on Linux (NetworkManager has no API
  for a receiver waiting for a phone). Turn on **Settings → Receiver → Phones & Win + K**: LumaCast
  asks for the admin password once (polkit, via `flatpak-spawn --host pkexec`) and installs a D-Bus
  policy for your user at `/etc/dbus-1/system.d/io.github.lumacast.Lumacast.conf`. Terminal
  alternative: `flatpak run io.github.lumacast.Lumacast enable-phones`
  (`disable-phones` removes it). Details: [packaging/dbus/README.md](../packaging/dbus/README.md).
- **Offline build:** the Flatpak builds without network access. After changing dependencies, `build.sh` regenerates `cargo-sources.json` from `Cargo.lock`.

## Android TV

See [packaging/android/README.md](../packaging/android/README.md):
`packaging/android/build-apk.sh` produces `lumacast.apk` (app ID `io.github.lumacast.Lumacast`, the same as the Flatpak).

## Windows

Everything is built on Linux, no Windows tools needed. `packaging/windows/build-windows.sh` cross-builds
`lumacast.exe` (x86_64) with MinGW-w64 and lays out `build/windows/msix-layout/`. Then
`packaging/windows/package-windows.sh` makes the three downloads:

- **Setup** (`-windows-setup.exe`, `apps/lumacast-setup`): LumaCast's own small installer. Installs for the
  current user into `%LOCALAPPDATA%\Programs\LumaCast` (no administrator rights), adds a Start-menu entry
  and an entry in Settings > Apps > Installed apps with an uninstaller. LumaCast is packed inside,
  deflate-compressed.
- **Portable** (`-windows-portable.exe`): the program itself; nothing to install.
- **PortableApps.com** (`LumaCastPortable_<version>_English.paf.exe`, `packaging/windows/package-portableapps.sh`):
  the PortableApps.com Format, made with PortableApps.com's own Launcher 2.2.9 and Installer 3.9.26
  compiled by Linux `makensis`, doing what their Windows wizards do. Settings in
  `packaging/windows/portableapps/`; the launcher points `APPDATA` and `LOCALAPPDATA` into the
  package's `Data` folder and asks for administrator rights (Wi-Fi Direct). The tools come from
  portableapps.com (checked against their published SHA-256) and Ubuntu's `nsis` and `7zip`
  packages, unpacked into the build cache; see the script's header.
- **Microsoft Store** (`-windows-store.msix`, `packaging/windows/msix.py`): unsigned, the Store signs it.
  For the Store, put the Identity Name, Publisher and Publisher display name from Partner Center into
  `packaging/windows/identity.json`. Empty, the package gets an unsigned test publisher: install it as
  administrator with `Add-AppxPackage -AllowUnsigned <file>.msix`. Store review asks why the app needs
  `runFullTrust`: it is a desktop app with its own decoder and UI.
- **Firewall:** the manifest opens TCP 7250, UDP 1028 and UDP 5353 for `lumacast.exe` on private and
  domain networks. If Windows calls your network Public, switch it to Private. A changed `rtp_port`
  is not covered by the rule.
- **Config:** `%APPDATA%\Lumacast\lumacast.toml`. **Log:** `%LOCALAPPDATA%\Lumacast\lumacast.log`, written only while Settings → Display → **Log file** is on (off by default).
  Windows keeps both inside the package's own data folder and removes them on uninstall.
- **Win + K on other PCs: not possible.** Tested on Windows 11 with `examples/p2p_probe.rs`: Windows aborts any app's
  Wi-Fi Direct advertisement that carries the Wi-Fi Display or WSC IE (it keeps those for its own receiver).
  The app shows this on the Win + K chip. GNOME Network Displays still finds the PC through mDNS.
  The code still tries: LumaCast adds the Miracast data to the PC's Wi-Fi Direct advertisement
  (`WiFiDirectAdvertisementPublisher`, `wiFiControl` capability). The PC stays on its Wi-Fi or Ethernet;
  Wi-Fi must be switched on. Windows shows the PC's computer name in Wi-Fi Direct; apps can't change it.
- **Conflicts:** turn off Windows' own "Projecting to this PC" (Settings > System), which uses
  the same port 7250 and Wi-Fi Direct.
- Windows' `Windows.Media.Miracast` receiver isn't used: it needs the optional Wireless Display app.
  `crates/receiver/src/windows_own.rs` receives phones directly (method found by castaway, MIT).
- **Testing:** [packaging/windows/lumacast-sandbox.wsb](../packaging/windows/lumacast-sandbox.wsb) opens
  Windows Sandbox with `dist\` mapped to `C:\Lumacast` and installs the test package. The sandbox has
  no Wi-Fi and is behind NAT, so it covers install, start, UI, firewall rules and uninstall.
  Win + K and casting need a real PC.

## Store release checklist

**Google Play (Android TV and phones, one app)**
- [ ] Build an Android App Bundle (`.aab`) with `armeabi-v7a` and `arm64-v8a`; Play delivers the right one per device
- [ ] Target API 36 (required for phone apps since 31 Aug 2026; the TV-only floor is 34)
- [ ] 16 KB page alignment for the native library (NDK r28+, or `-Wl,-z,max-page-size=16384`)
- [ ] Sign with an upload key and use Play App Signing (not the debug keystore)
- [ ] Phone layout: touch, portrait and landscape (the manifest is landscape-only for TV today)
- [ ] In-app guide for the one-time helper start (Android 11+), written for non-technical users
- [ ] Privacy policy, Data safety form, TV quality review (banner, D-pad, no touch required)
- [ ] Final app name and application ID (LumaCast and `io.github.lumacast.Lumacast` are working names)

**Microsoft Store:** MSIX with Partner Center identity (see Windows). **Flathub:** Flatpak manifest review.

What works without root depends on the device: Android 11+ with the helper can be found by phones
(and Win + K on 13+). Android 8–10 receives from Linux senders (GNOME Network Displays) only.

## Status

**Done (MVP):**
- RTSP WFD sink: M1–M7, M16 keep-alive, source- and sink-initiated teardown, IDR request
- H.264 CEA/VESA/HH format negotiation, AAC/LPCM audio
- MICE per [MS-MICE] v20240423 (written from the spec, not copied from lazycast):
  - message codec and the sink state machine: 30 s session establishment timer, tear-down on unexpected messages, port 7250 and RTSP lifetimes tied together
  - mDNS `<friendly name>._display._tcp` with a `container_id` TXT record
  - the WSC Vendor Extension (`00 01 37`: capability, host name, IP address)
  - Wi-Fi Display IE without the HDCP bit
- Wi-Fi P2P advertising over wpa_supplicant D-Bus: `listen` mode (probe responses, extended listen) or `group` mode (also beacons)
- Linux, phones (classic Miracast): a phone's Wi-Fi Direct request (wpa_supplicant signal) is answered by
  NetworkManager, which forms the group and sets up addresses; LumaCast then pulls RTSP from the phone
  (`p2p_phones.rs`). Needs NetworkManager, a Wi-Fi adapter with P2P and the one-time "Phones & Win + K"
  setup (`linux_setup.rs`). The Wi-Fi interface is found automatically. Tested with a Samsung Galaxy A24.
- UIBC negotiation and connection; Generic and HID packet encoders
- Radio model: 2.4/5/6 GHz, Wi-Fi 4/5/6/7, 20–320 MHz, DFS and generation/width rules, single-channel concurrency

**Differences from lazycast:**
- Never claims HDCP.
- Always advertises the IP address.
- Uses the friendly name as the mDNS instance name.
- Advertises without forcing a P2P group.
- Recovers from wpa_supplicant restarts and group loss.
- Follows the spec's timers and teardown rules.

- The LumaCast app with the shared TV UI:
  - Ready, Connecting, Casting and Settings screens, driven by the remote.
  - In-window video on Linux, tested end to end with `fake_source`.
  - Android TV APK with MediaCodec video and AAudio sound.

- Windows app: cross-builds and packs the MSIX; runs on a real Windows PC.
- Black-bar trimming (`apps/lumacast/src/trim.rs`): finds the picture inside the frame and shows only that,
  on every platform that draws through the shared window (Linux, Windows).

**Needs verification on real hardware:**
- Windows 11 discovery end to end (listen vs group mode)
- The APK on a real Android TV (built and signed, not yet run on a device)
- Android video speed at 1080p60 (frames are converted to RGBA on the CPU)
- Generic UIBC scroll encoding

**Next:**
1. Stream encryption (DTLS) and PIN, so the capability can advertise `StreamEncryption`/`PinSupported`
2. Input capture (evdev → HID reports → UIBC)
3. Android: draw video through a GPU texture instead of the CPU conversion
4. Wi-Fi Direct fallback: group owner using `wifi-config` settings
5. H.265 and 4K (WFD R2), HDR

HDCP is not supported, so DRM-protected content will show black.
