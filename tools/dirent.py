#!/usr/bin/env python3
"""Dump candidate XISO directory-entry tables at aligned offsets."""
import struct
import sys

path = sys.argv[1]
off = int(sys.argv[2], 0)
n = int(sys.argv[3]) if len(sys.argv) > 3 else 16
f = open(path, "rb")
f.seek(off)
d = f.read(n * 0x28)
for i in range(n):
    rec = d[i * 0x28:(i + 1) * 0x28]
    if len(rec) < 0x28:
        break
    a, b = struct.unpack_from("<II", rec, 0)
    name = rec[8:].split(b"\x80")[0].split(b"\x00")[0]
    print(f"{off + i * 0x28:#010x}  a=0x{a:08x} b=0x{b:08x}  name={name!r}")
