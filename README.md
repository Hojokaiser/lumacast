# LunaCast

Turn a Linux PC, Windows PC or Android TV into a wireless display. LunaCast is an open
Miracast receiver: cast to it from a phone or PC with the casting already built in,
with no extra app on the sending side. The receiver stays on your network while you cast.

## Status: early preview (0.1.3)

| Receiver on | State |
|---|---|
| Linux (Flatpak) | Works with a Samsung Galaxy A24 as the sender. Needs NetworkManager, wpa_supplicant and a Wi-Fi adapter with Wi-Fi Direct for phones. |
| Windows 10 2004+ and 11 | Version 0.1.3 builds, but has not been tested on a PC yet. |
| Android TV and Android | Version 0.1.3 builds, but has not been tested on a device yet. |

Protected video (HDCP, used by many streaming services) is not supported and shows black.

## Features

- Cast from phones, Windows (Win + K) and GNOME Network Displays
- Up to 1080p60 H.264 video with AAC or LPCM sound
- Choose the name that other devices see
- Shows your Wi-Fi and LAN hardware, and only offers the Wi-Fi settings it supports
- Works with a keyboard, a mouse or a TV remote

For Linux, Windows and Android steps on a fresh device, see [INSTALL.txt](INSTALL.txt).

## Install on Linux

Download `lumacast-<version>.flatpak` from this repository's Releases page, then:

```sh
flatpak install --user lumacast-<version>.flatpak
flatpak run io.github.lumacast.Lumacast
```

To let phones and Win + K find the PC, switch on **Settings → Receiver → Phones & Win + K**.
LunaCast asks for the administrator password once and adds a D-Bus policy that lets your
user set up Wi-Fi Direct. Switching the setting off removes it.
[What it changes](packaging/dbus/README.md).

## Android

Network casting works after a normal install. To be found by phones and Win + K, LunaCast
needs a helper that runs with Android's debugging rights, which you switch on yourself in
Developer options. Most devices need Android 13 or newer for this.
[Details](packaging/android/README.md).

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
