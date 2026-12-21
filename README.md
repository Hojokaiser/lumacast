# LunaCast

Turn a Linux or Windows PC into a wireless display. LunaCast is an open
Miracast receiver: cast to it from a phone or PC with the casting already built in,
with no extra app on the sending side. The receiver stays on your network while you cast.

## Status: preview

Versions are named after their build time: `2026.12.16.06.22` was built on 16 December 2026 at 06:22.

| Receiver on | State |
|---|---|
| **Linux** | **Supported.** Tested with a Samsung Galaxy A24 (Smart View) and with GNOME Network Displays. Phones and Win + K need NetworkManager, wpa_supplicant and a Wi-Fi adapter with Wi-Fi Direct. |
| **Windows 10 2004+ and 11** | **Supported.** Works on a real PC. |
| Android TV and Android | **Doesn't work.** See the note below. |

Protected video (HDCP, used by many streaming services) is not supported and shows black.

> [!WARNING]
> **The Android app doesn't work as a receiver, and there's nothing to buy to fix it.**
> LunaCast is free. Android only lets an app receive Miracast from phones or Win + K if the
> app is certified (signed) by the TV's maker, or the device is rooted. LunaCast can't get that
> certification, so the Android app (`lumacast-2026.12.16.10.01-android-does-not-work.apk`) is only included for people
> who want to experiment. Android development has stopped.
>
> **Why it isn't on Google Play:** an app that can't do its main job without the TV maker's
> certification or root would only disappoint people, and publishing it would cost a store fee
> for something that can't work. So the APK and its code stay here on GitHub only.
>
> The only thing it did: receive from a Linux PC over the network (tested on a Mi Box S at 1080p).
> The code stays in `apps/lumacast/android` and `packaging/android`, and forks are welcome.

## Features

- Cast from phones, Windows (Win + K) and GNOME Network Displays to a Linux or Windows PC
- Leaves out the black bars a phone adds around its picture, or fills the whole screen
  (Settings → Video → Picture)
- Up to 1080p60 H.264 video with AAC or LPCM sound
- Choose the name that other devices see
- Shows your Wi-Fi and LAN hardware, and only offers the Wi-Fi settings it supports
- Works with a keyboard, a mouse or a TV remote

## Install

Download the files from this repository's **Releases** page. [INSTALL.txt](INSTALL.txt) has
step-by-step instructions for each device.

On Linux there are two choices. Both include video and sound decoding, and need no internet:

- `lumacast-<version>-linux.AppImage`: make it executable and double-click it.
- The folder `lumacast-<version>-flatpak`: install its four files in numbered order with `flatpak install --user -y <file>`.

To let phones and Win + K find the PC, switch on **Settings → Receiver → Phones & Win + K**.
LunaCast asks for the administrator password once and adds a D-Bus policy that lets your
user set up Wi-Fi Direct. Switching the setting off removes it.
[What it changes](packaging/dbus/README.md).

## Privacy

LunaCast has no accounts, ads or tracking, and sends nothing to the developer.
See [PRIVACY.md](PRIVACY.md).

## Build it yourself

See [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md). The code and app ID still use the app's first
name, Lumacast.

## License

Licensed under either of [Apache License 2.0](LICENSE-APACHE) or [MIT](LICENSE-MIT), at your option.
The Inter font has its [own license](apps/lumacast/ui/fonts/LICENSE-Inter.txt).

The interface is made with Slint, used under its Royalty-free License:

[![Made with Slint](https://raw.githubusercontent.com/slint-ui/slint/master/logo/MadeWithSlint-logo-light.svg)](https://slint.dev)

Miracast is a trademark of Wi-Fi Alliance. LunaCast is not certified by or affiliated with Wi-Fi Alliance.
