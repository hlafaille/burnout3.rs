#!/usr/bin/env python3
"""Scan an XISO image for byte offsets of one or more byte strings (chunked, mmap-free)."""
import sys

path, pats = sys.argv[1], [p.encode() for p in sys.argv[2:]]
f = open(path, "rb")
CH = 1 << 24
pos, tail = 0, b""          # pos = absolute offset of `blob`
while True:
    blob = f.read(CH)
    if not blob:
        break
    buf = tail + blob                    # starts at pos - len(tail)
    base = pos - len(tail)
    for p in pats:
        i = buf.find(p)
        while i >= 0:
            print(f"0x{base+i:010x}  <- {p!r}")
            i = buf.find(p, i + 1)
    tail = buf[-max(len(p) for p in pats):]
    pos += len(blob)
