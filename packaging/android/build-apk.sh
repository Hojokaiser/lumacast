#!/usr/bin/env bash
# Build the LumaCast Android TV APK (same UI and app ID as the Flatpak).
#
#   packaging/android/build-apk.sh          # 64-bit ARM (arm64-v8a)
#   packaging/android/build-apk.sh --all    # also 32-bit ARM (armeabi-v7a); builds Skia from source, slow
#
# cargo-apk compiles the native library; the APK itself is linked here with our own
# AndroidManifest.xml (cargo-apk can't set the Android TV banner).
#
# Needs: Rust targets aarch64-linux-android (+ armv7-linux-androideabi for --all), cargo-apk,
# Android SDK with platforms;android-34 and build-tools;34.0.0, NDK r27, plus ninja,
# python3 and libclang (Ubuntu: libclang-dev) for --all. Signs with CARGO_APK_RELEASE_KEYSTORE / CARGO_APK_RELEASE_KEYSTORE_PASSWORD
# if set, otherwise with the Android debug keystore (fine for sideloading, not for Google Play).
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
app="$here/../../apps/lumacast"
cd "$app"

: "${ANDROID_HOME:?set ANDROID_HOME to your Android SDK}"
export ANDROID_SDK_ROOT="$ANDROID_HOME"
export ANDROID_NDK_ROOT="${ANDROID_NDK_ROOT:-$(ls -d "$ANDROID_HOME"/ndk/* | sort -V | tail -1)}"
export ANDROID_NDK="$ANDROID_NDK_ROOT" ANDROID_NDK_HOME="$ANDROID_NDK_ROOT"
tools="$ANDROID_HOME/build-tools/34.0.0"
platform="$ANDROID_HOME/platforms/android-34/android.jar"

if [[ -z "${CARGO_APK_RELEASE_KEYSTORE:-}" ]]; then
    keystore="$HOME/.android/debug.keystore"
    if [[ ! -f "$keystore" ]]; then
        mkdir -p "$(dirname "$keystore")"
        keytool -genkeypair -keystore "$keystore" -storepass android -alias androiddebugkey -keypass android \
            -dname "CN=Android Debug,O=Android,C=US" -keyalg RSA -validity 10000 >/dev/null
    fi
    export CARGO_APK_RELEASE_KEYSTORE="$keystore" CARGO_APK_RELEASE_KEYSTORE_PASSWORD=android
    echo "note: signing with the debug keystore"
fi

echo "==> native library"
if [[ "${1:-}" == "--all" ]]; then
    cargo apk build --lib --release
else
    cargo apk build --lib --release --target aarch64-linux-android
fi
target_dir="${CARGO_TARGET_DIR:-$(cargo metadata --format-version 1 --no-deps | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')}"
apk_dir="$target_dir/release/apk"

echo "==> check that Android ${min_api:=26} has everything the library needs"
llvm="$ANDROID_NDK_ROOT/toolchains/llvm/prebuilt/linux-x86_64"
check=$(mktemp -d)
unzip -q "$apk_dir/lumacast-unaligned.apk" 'lib/*' -d "$check"
for so in "$check"/lib/*/liblumacast.so; do
    case "$so" in
        */arm64-v8a/*) stubs="$llvm/sysroot/usr/lib/aarch64-linux-android/$min_api" ;;
        *) stubs="$llvm/sysroot/usr/lib/arm-linux-androideabi/$min_api" ;;
    esac
    syms() { "$llvm/bin/llvm-readelf" --dyn-syms -W "$1" | awk -v want="$2" '($7 == "UND") == (want == "UND") && $5 != "WEAK" || want != "UND" {print $8}' | sed 's/@.*//' | sort -u; }
    for lib in $("$llvm/bin/llvm-readelf" -d "$so" | sed -n 's/.*(NEEDED).*\[\(.*\)\]/\1/p'); do syms "$stubs/$lib" DEF; done | sort -u > "$check/have"
    missing=$(syms "$so" UND | sed '/^$/d' | comm -23 - "$check/have")
    if [[ -n "$missing" ]]; then
        echo "error: $(basename "$(dirname "$so")") library needs functions Android doesn't have; it would not start:" >&2
        echo "$missing" >&2
        exit 1
    fi
done
rm -rf "$check"

echo "==> link APK with the LumaCast manifest"
version=$(cat ../../VERSION)
# Android needs a whole number that only grows: the build time in minutes since 1970.
IFS=. read -r y mo d h mi <<< "$version"
version_code=$(($(date -u -d "$y-$mo-$d $h:$mi" +%s) / 60))
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
"$tools/aapt2" compile --dir android/res -o "$work/res.zip"
"$tools/aapt2" link -o "$work/base.apk" -I "$platform" --manifest "$here/AndroidManifest.xml" \
    --min-sdk-version 26 --target-sdk-version 34 \
    --version-name "$version" --version-code "$version_code" \
    "$work/res.zip"
echo "==> Win+K discovery helper (runs with adb-shell rights, see android/helper)"
mkdir -p "$work/classes"
javac -source 8 -target 8 -bootclasspath "$platform" -classpath "$platform" -nowarn -Xlint:-options \
    -d "$work/classes" android/helper/io/github/lumacast/Helper.java android/app/io/github/lumacast/*.java
"$tools/d8" --release --min-api 26 --lib "$platform" --output "$work" $(find "$work/classes" -name '*.class')
(cd "$work" && unzip -q "$apk_dir/lumacast-unaligned.apk" 'lib/*' && zip -qr base.apk lib classes.dex)
"$tools/zipalign" -p -f 4 "$work/base.apk" "$work/aligned.apk"
"$tools/apksigner" sign --ks "$CARGO_APK_RELEASE_KEYSTORE" --ks-pass "pass:$CARGO_APK_RELEASE_KEYSTORE_PASSWORD" \
    --out "$apk_dir/lumacast.apk" "$work/aligned.apk"
"$tools/apksigner" verify "$apk_dir/lumacast.apk"
ls -l "$apk_dir/lumacast.apk"
