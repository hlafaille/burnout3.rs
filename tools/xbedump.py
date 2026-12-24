#!/usr/bin/env python3
"""Dump an XBE header at a byte offset: u32 fields + candidate section entries."""
import struct
import sys
import binascii

path = sys.argv[1]
off = int(sys.argv[2], 0)
f = open(path, "rb")
f.seek(off)
d = f.read(0x400)

print(f"XBE candidate @{off:#012x}")
print(f"  magic 0x{struct.unpack_from('<I', d, 0)[0]:08x}  (LE 'XBE!' = 0x21454258)")
print(f"  magic {struct.unpack_from('<I', d, 4)[0]:08x}")
print(f"  bytes : {binascii.hexlify(d[:8]).decode()}")
print("\nu32 fields (small values only):")
for i in range(0x08, 0x100, 4):
    v, = struct.unpack_from("<I", d, i)
    if 0 < v < 0x100000:
        print(f"  +0x{i:03x} = {v}  0x{v:x}")

print("\nsection-table scan (u32 quad = fileoff,size,memaddr,memsize):")
for i in range(0x90, 0x140, 4):
    q = struct.unpack_from("<IIII", d, i)
    fo, sz, ma, msz = q
    if 0 < sz < 0x2000000 and 0 < ma < 0x08000000 and msz == sz:
        print(f"  @+0x{i:03x}: file=0x{fo:x} size=0x{sz:x} mem=0x{ma:x} memsz=0x{msz:x}")
