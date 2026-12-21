#!/bin/bash
# Builds libgstopenh264.so (openh264dec only).
#   build.sh <src folder> <output folder>
# <src folder> holds gstopenh264dec.cpp, gstopenh264dec.h, gstopenh264elements.h (GStreamer 1.26)
# and wels/codec_*.h (OpenH264 2.5 API headers).
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd); src=$(realpath "$1"); out=$(realpath -m "$2")
work=$(mktemp -d); trap 'rm -rf "$work"' EXIT
mkdir -p "$out" "$work/wels"
cp "$src"/gstopenh264dec.cpp "$src"/gstopenh264dec.h "$src"/gstopenh264elements.h "$work/"
cp "$src"/wels/codec_*.h "$work/wels/" 2>/dev/null || cp "$src"/codec_*.h "$work/wels/"
cp "$here/plugin.c" "$work/"
# Rank it above FFmpeg's H.264 decoder, so Cisco's library is used whenever it is installed.
sed -i 's/GST_RANK_MARGINAL/(GstRank) (GST_RANK_PRIMARY + 1)/' "$work/gstopenh264dec.cpp"
grep -q 'GST_RANK_PRIMARY + 1' "$work/gstopenh264dec.cpp"
cat > "$work/config.h" <<'C'
#define VERSION "1.26"
#define PACKAGE "gst-plugins-bad"
#define GST_PACKAGE_NAME "LunaCast"
#define GST_PACKAGE_ORIGIN "https://github.com/Hojokaiser/lunacast"
#define GST_LICENSE "LGPL"
#define GST_API_VERSION "1.0"
C
cd "$work"
cc -shared -fPIC -O2 -Wl,-soname,libopenh264.so.7 -o libopenh264.so.7 "$here/stub.c"
ln -s libopenh264.so.7 libopenh264.so
flags="$(pkg-config --cflags gstreamer-1.0 gstreamer-video-1.0 gstreamer-pbutils-1.0) -I. -fPIC -O2 -DHAVE_CONFIG_H"
c++ $flags -c gstopenh264dec.cpp -o dec.o
cc $flags -c plugin.c -o plugin.o
c++ -shared -o "$out/libgstopenh264.so" dec.o plugin.o -Wl,--as-needed -L. -lopenh264 \
    $(pkg-config --libs gstreamer-1.0 gstreamer-video-1.0 gstreamer-pbutils-1.0)
strip "$out/libgstopenh264.so"
ls -l "$out/libgstopenh264.so"
