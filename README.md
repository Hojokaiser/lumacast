# LumaCast

**Turn your Linux PC into a wireless screen for your phone or Windows PC.**

LumaCast is a free, open Miracast receiver. Cast to it with what your phone or PC already has
(Smart View, Cast or Screen mirroring, Win + K, GNOME Network Displays): no app is needed on
the sending side, and your PC stays on your network while you cast.

<!-- Demo video goes here (about 20 seconds of a phone appearing on the PC). -->

<p align="center">
  <img src="docs/screenshots/lumacast.png" alt="LumaCast on one page: the name to choose on your device, how to cast from Windows, Android and Linux, and the settings panel" width="820">
</p>

<p align="center">
  <a href="https://github.com/Hojokaiser/lumacast/releases/latest"><b>⬇ Download the latest LumaCast</b></a>
  &nbsp;·&nbsp; Linux (AppImage or Flatpak) and Windows 10/11 &nbsp;·&nbsp;
  <a href="INSTALL.txt">How to install</a> &nbsp;·&nbsp; <a href="https://hojokaiser.github.io/lumacast/">Website</a>
</p>

## How to cast

1. Start LumaCast on the PC. It shows the name to look for, for example "LumaCast".
2. On your device, choose that name:
   - **Windows:** press **Win + K**.
   - **Android:** Cast, Smart View or Screen mirroring in the quick settings.
   - **Linux:** GNOME Network Displays.
   - **iPhone, iPad or Mac:** these need the separate app [LumaPort](https://github.com/Hojokaiser/lumaport) (Linux). On Linux, LumaCast has a line that opens it.
3. Your screen appears on the PC. The button at the bottom right of LumaCast switches full screen on or off.

Phones and Win + K need a Wi-Fi adapter with Wi-Fi Direct on the LumaCast PC. GNOME Network
Displays also works over your normal network (LAN).

## Status: preview

Versions are named after their build time: `2026.12.16.06.22` was built on 16 December 2026 at 06:22.

| Receiver on | State |
|---|---|
| **Linux** | **Supported.** Tested with a Samsung Galaxy A24 (Smart View) and with GNOME Network Displays. Phones and Win + K need NetworkManager, wpa_supplicant and a Wi-Fi adapter with Wi-Fi Direct. |
| **Windows 10 2004+ and 11** | **Being tested.** LumaCast receives by itself, without Windows' optional Wireless Display app. Not yet confirmed on a real PC. |
| Android TV and Android | **Doesn't work.** See the note below. |

Protected video (HDCP, used by many streaming services) is not supported and shows black.

> [!WARNING]
> **The Android app doesn't work as a receiver, and there's nothing to buy to fix it.**
> LumaCast is free. Android only lets an app receive Miracast from phones or Win + K if the
> app is certified (signed) by the TV's maker, or the device is rooted. LumaCast can't get that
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
- Everything on one page: the settings slide out from the right, and while they're hidden a
  thin strip shows the current ones; the hardware bar at the top folds open to show your
  network adapters and what your Wi-Fi card can do
- Leaves out the black bars a phone adds around its picture, or fills the whole screen
  (Picture in the settings panel)
- Up to 1080p60 H.264 video with LPCM or AAC-LC sound
- Choose the name that other devices see (the pencil next to the name)
- Shows your Wi-Fi and LAN hardware, and only offers the Wi-Fi settings it supports
- Works with a keyboard, a mouse or a TV remote, and while a PC casts, the keyboard and mouse can control that PC (Ctrl + Alt + Esc brings back LumaCast's controls; not yet tested with a real Windows PC)

## Install

Download the files from this repository's **Releases** page. [INSTALL.txt](INSTALL.txt) has
step-by-step instructions for each device.

On Linux there are two choices:

- `lumacast-<version>-linux.AppImage`: make it executable and double-click it.
- The folder `lumacast-<version>-flatpak`: install its three files in numbered order with
  `flatpak install --user -y <file>`, then `flatpak install --user -y flathub org.freedesktop.Platform.openh264//2.5.1`.

## Codecs: free of royalties

| | Codec | Decoded by |
|---|---|---|
| **Video** | H.264 | **Cisco's OpenH264** |
| **Sound** | LPCM, 48 kHz stereo (required by Miracast) | LumaCast itself |
| **Sound** | AAC-LC, 48 kHz stereo | LumaCast itself, with [Symphonia](https://github.com/pdeljanov/Symphonia)'s LC-only decoder |

That's the same on Linux and Windows: LumaCast plays the stream itself, with no GStreamer,
FFmpeg or Windows Miracast receiver.

OpenH264 is fetched from Cisco once (about 0.5 MB): by Flatpak while installing, or by the AppImage
on its first start, so the PC needs internet once. Cisco pays the H.264 patent
fees for that copy, so LumaCast stays free for everyone and nobody has to pay anything. LumaCast
carries no H.264 or H.265 decoder of its own. For sound, LPCM is uncompressed, and the patents on
AAC-LC have expired. HE-AAC and later AAC profiles, AC-3 and H.265 are optional in Miracast, and
LumaCast doesn't offer them. [More about this](packaging/openh264/README.md).

To let phones and Win + K find the PC, open the settings panel (the tab on the right edge) and switch on **Phones & Win + K**.
LumaCast asks for the administrator password once and adds a D-Bus policy that lets your
user set up Wi-Fi Direct. Switching the setting off removes it.
[What it changes](packaging/dbus/README.md).

## How it was made

LumaCast is built by one person with a lot of help from an AI (Claude). Everything marked
"tested" above was tried on real devices; things marked experimental or untested haven't been
yet. Bug reports are very welcome in [Issues](https://github.com/Hojokaiser/lumacast/issues).

## Privacy

LumaCast has no accounts, ads or tracking, and sends nothing to the developer.
See [PRIVACY.md](PRIVACY.md).

## Build it yourself

See [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md). The code, crates and app ID spell the name
in lowercase: `lumacast`, app ID `io.github.lumacast.Lumacast`.

## Credits

- OpenH264 Video Codec provided by Cisco Systems, Inc. ([license](https://www.openh264.org/BINARY_LICENSE.txt))
- AAC-LC sound: [Symphonia](https://github.com/pdeljanov/Symphonia)'s AAC decoder (MPL-2.0).
- Windows: the way to make Windows advertise a Miracast display was found by
  [castaway](https://github.com/schlarpc/castaway) (MIT), see [castaway #410](https://github.com/schlarpc/castaway/issues/410).
- [Slint](https://slint.dev) for the interface, and the [Inter](https://rsms.me/inter/) font (SIL Open Font License).

## License

Licensed under the [GNU General Public License, version 3](LICENSE), with the credit terms in
[NOTICE](NOTICE): the "Made with" credit stays, changed versions say so, and the names LumaCast
and Hojokaiser are not for other products. Versions published before 27 December 2026 were
MIT or Apache-2.0 and keep that licence.
The Inter font has its [own license](apps/lumacast/ui/fonts/LICENSE-Inter.txt).

### The sealed credit

`credit/credit.txt` holds the "Made with" words, the maker, the page behind the QR code and the
coffee link. Its first line is a seal (RSA-4096 with SHA-512) that only the maker's private key
can make; `credit/credit.key` is the public half. Both are built into the program, and LumaCast
checks the seal when it starts, on Linux, Windows and Android. A copy whose file was changed only
says "This copy was changed". The file comes with the source, so compiling needs no key: leave
`credit/credit.txt` as it is. `credit/seal.py check` tells whether a copy is the maker's own.

The interface is made with Slint, used under the GNU GPL, version 3:

[![Made with Slint](https://raw.githubusercontent.com/slint-ui/slint/master/logo/MadeWithSlint-logo-light.svg)](https://slint.dev)

Miracast is a trademark of Wi-Fi Alliance. LumaCast is not certified by or affiliated with Wi-Fi Alliance.
