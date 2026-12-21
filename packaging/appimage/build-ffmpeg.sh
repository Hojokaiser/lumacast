#!/bin/bash
# Builds a small FFmpeg for the AppImage: only the decoders LunaCast needs.
# Audio only: AAC and LPCM, the formats LunaCast offers to senders. H.264 video comes from
# Cisco's OpenH264, which each user downloads from Cisco (see packaging/openh264).
# No H.265 (its patent pools are unclear) and no encoders, network or devices.
# The libraries keep the runtime's version and file names (FFmpeg 7.1.3 in
# org.freedesktop.Platform 25.08), so the runtime's GStreamer libav plugin loads them unchanged.
# The general-purpose FFmpeg would add about 75 MB of codecs LunaCast never uses.
#   Run inside org.freedesktop.Sdk//25.08:  build-ffmpeg.sh <ffmpeg-7.1.3.tar.xz> <output dir>
set -euo pipefail
src="$1"; out="$(realpath -m "$2")"
work=$(mktemp -d); trap 'rm -rf "$work"' EXIT
tar -xf "$src" -C "$work" --strip-components=1
cd "$work"
./configure --prefix="$out" --libdir="$out/lib" \
    --enable-shared --disable-static --disable-programs --disable-doc \
    --disable-autodetect --disable-network --disable-avdevice --disable-postproc \
    --disable-everything \
    --enable-decoder=aac,aac_latm,pcm_bluray,pcm_s16be,pcm_s16le \
    --enable-parser=aac,aac_latm \
    --enable-filter=yadif,scale,aresample \
    --optflags=-O2 >/dev/null
make -j"$(nproc)" >/dev/null
make install >/dev/null
rm -rf "$out/include" "$out/share" "$out/lib/pkgconfig"
ls -l "$out/lib"
