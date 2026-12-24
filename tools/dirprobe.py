#!/usr/bin/env python3
"""Brute-force the XISO dirent layout over a region of the image.

Given a table region, try every (stride, name_offset, name_len) and keep the ones
where every record's name field is printable-ASCII-or-0xFF/0x00-padded and the
record after the last entry is all 0xFF (the XISO end-of-table marker).
"""
import sys

path = sys.argv[1]
base = int(sys.argv[2], 0)
size = int(sys.argv[3], 0)
f = open(path, "rb")
f.seek(base)
d = f.read(size)


def printable_name(b):
    for c in b:
        if not (32 <= c < 127 or c in (0x00, 0xFF, 0x20)):
            return False
    return True


good = []
for stride in range(0x18, 0x49):
    for nlen in range(6, stride - 3):
        for name_off in range(0, stride - nlen + 1):
            ok = True
            i = 0
            nrec = 0
            while i + stride <= len(d):
                rec = d[i:i + stride]
                if rec[0] == 0xFF and rec[1] == 0xFF and rec[2] == 0xFF and rec[3] == 0xFF:
                    break
                nm = rec[name_off:name_off + nlen]
                if not printable_name(nm):
                    ok = False
                    break
                nrec += 1
                i += stride
            if ok and nrec >= 3:
                good.append((stride, name_off, nlen, nrec))

good.sort(key=lambda t: (-t[3], t[0]))
for s, o, n, c in good[:15]:
    print(f"stride=0x{s:02x} name_off=0x{o:02x} name_len=0x{n:02x} records={c}")
