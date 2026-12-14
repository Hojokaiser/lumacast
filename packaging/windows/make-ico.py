#!/usr/bin/env python3
"""Packs PNG files into a Windows .ico (PNG-compressed entries, Vista and later).

    make-ico.py out.ico 16.png 32.png 48.png 256.png
"""
import struct
import sys

out, pngs = sys.argv[1], sys.argv[2:]
images = [open(p, "rb").read() for p in pngs]
header = struct.pack("<HHH", 0, 1, len(images))
offset = 6 + 16 * len(images)
entries, data = b"", b""
for img in images:
    w, h = struct.unpack(">II", img[16:24])  # PNG IHDR
    entries += struct.pack("<BBBBHHII", w % 256, h % 256, 0, 0, 1, 32, len(img), offset + len(data))
    data += img
open(out, "wb").write(header + entries + data)
