# Android TV APK

> [!WARNING]
> **Doesn't work, development stopped.** No payment or store account fixes this. The Android receiver can't receive from phones or Win + K. Announcing a Miracast
> receiver over Wi-Fi Direct needs `CONFIGURE_WIFI_DISPLAY`, which only device-maker-signed apps
> or rooted devices get. The tested Mi Box S (Android 12) also has no Wi-Fi Direct in its firmware.
> Casting from a Linux PC over the network works. Forks are welcome.

Same UI, icon and app ID (`io.github.lumacast.Lumacast`) as the Flatpak. The TV can be on
**Wi-Fi or Ethernet**. Casting always runs over your network, so the Windows PC stays on its Wi-Fi.

## Install

```sh
adb connect <tv-ip>:5555
adb install -r lumacast-<version>.apk
```

## Start the helper without a PC (Android 11 and newer)

In LunaCast, open Settings and switch on **Phones & Win + K**. LunaCast opens the right Settings page and
says what is missing: developer mode, then Wireless debugging. Choose **Pair device with pairing code** and
type the code into LunaCast's notification. LunaCast then starts the helper through the device's own adb
server (`src/self_adb.rs`, 127.0.0.1 only). Later it only needs Wireless debugging switched on.
TVs can't show the notification: there LunaCast uses USB or Network debugging (port 5555) if the TV offers it.
Android 11 and 12 can start the helper, but usually don't let it announce a receiver.

## Appear in Win + K

Windows lists receivers it finds by **Wi-Fi Direct**: the receiver must answer the PC's Wi-Fi search
with Wi-Fi Display data and the Miracast-over-Infrastructure extension ([MS-MICE] 2.2.8, 3.1.3).
After you pick the TV, Windows connects to the TV's IP address over the network, Wi-Fi or Ethernet.

A normal Android app isn't allowed to add that data. The adb shell user is, on Android 13 and newer.
So Lumacast ships a small helper (`android/helper/Helper.java`, inside the APK) that runs with
adb-shell rights, without root:

1. On the TV: Settings > Device Preferences > About > tap **Build** 7 times, then Developer options >
   switch on **Network debugging** (or **Wireless debugging**).
2. Open Lumacast on the TV.
3. On a PC: `start-helper.cmd <tv-ip>` (Windows) or `./start-helper.sh <tv-ip>` (Linux/macOS).
   Accept "Allow network debugging" on the TV the first time.
4. The TV shows **Visible in Win + K**. Press Win + K on the PC and pick the TV.

Repeat step 3 after each TV restart. Requirements:
- Android 13 or newer, and a Wi-Fi driver that allows extra Wi-Fi Direct data. The app shows
  "not supported on this TV" with the reason if either is missing.
- The TV's **Wi-Fi must be switched on**, even when it's on Ethernet. It doesn't need to be
  connected to a network; Windows only uses it to find the TV.

## Build

```sh
export ANDROID_HOME=~/android-sdk
packaging/android/build-apk.sh          # arm64-v8a
packaging/android/build-apk.sh --all    # + armeabi-v7a (many TVs run 32-bit Android; builds Skia from source)
```

Needs JDK 17 (javac) for the helper, plus what `build-apk.sh` lists. For `--all` without
a system libclang, the NDK's own works: set `LIBCLANG_PATH` to its `toolchains/llvm/prebuilt/linux-x86_64/musl/lib`
and `BINDGEN_EXTRA_CLANG_ARGS` to `-resource-dir=` its `lib/clang/18`. `banner.svg` is the TV launcher
banner; after editing it, re-render it:
`rsvg-convert -w 640 -h 360 banner.svg -o ../../apps/lumacast/android/res/drawable-xhdpi/banner.png`.
