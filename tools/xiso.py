#!/usr/bin/env python3
"""Reader for the original-Xbox "XISO" (XBOX DVD / ISO-9660) filesystem.

Layout (empirically validated against Burnout 3 - Takedown.iso):
  0x00000 raw session padding
  0x08000 ISO-9660 primary volume (sector 16)
  0x10000 XISO superblock   (sector 32)  -> "MICROSOFT*XBOX*MEDIA"
  root directory table, file-extent tables, then file data

Structures (all little-endian):
  XISO superblock @0x10000:
     char magic[20]
     u32  root_dir_offset      (byte offset of root dir table)
     u32  sector_size          (0x800)
     ...
  Directory entry (0x28 = 40 bytes):
     u32 offset      -> for dirs: byte offset of child dir table (| 0x80000000)
                       for files: byte offset of the file's extent record
     u32 attributes  -> 0x10000000 marks a directory
     char name[32]   -> "NAME.EXT" padded with 0x80
  File extent record (0x20 = 32 bytes? -> we scan for the 20-byte variant):
     u32 data_offset
     u32 length
     u32 flags       (0 = plain, 1 = CNORMAL-compressed, ...)
"""
import struct
import sys


class Xiso:
    def __init__(self, path):
        self.f = open(path, "rb")
        self.size = self.f.filesize if hasattr(self.f, "filesize") else None

    def pread(self, off, n):
        self.f.seek(off)
        return self.f.read(n)

    def superblock(self):
        sb = self.pread(0x10000, 0x900)
        assert sb[:20] == b"MICROSOFT*XBOX*MEDIA", "not an XISO image"
        root_off, sector_size = struct.unpack_from("<II", sb, 20)
        return root_off, sector_size

    def read_dir(self, off):
        """Directory tables are 0x28-byte entries terminated by 0xFFFFFFFF."""
        entries = []
        i = 0
        while True:
            rec = self.pread(off + i * 0x28, 0x28)
            if len(rec) < 0x28:
                break
            a, b = struct.unpack_from("<II", rec, 0)
            if a == 0xFFFFFFFF or b == 0xFFFFFFFF:
                break
            raw = rec[8:0x28]
            name = raw.split(b"\x80")[0].split(b"\x00")[0].decode("latin1", "?")
            entries.append((a, b, name))
            i += 1
        return entries

    def walk(self):
        root_off, sector = self.superblock()
        out = []

        def rec(dir_off, prefix):
            for a, b, name in self.read_dir(dir_off):
                is_dir = (a & 0x10000000) != 0
                if name in ("", "\x80" * 32):
                    continue
                p = prefix + "/" + name.lower() if prefix else name.lower()
                if is_dir:
                    out.append((p, None, "dir"))
                    rec(a & ~0x10000000, p)
                else:
                    extent = self.pread(a, 0x20)
                    d, ln, fl = struct.unpack_from("<III", extent, 0)
                    out.append((p, (d, ln, fl), "file"))

        rec(root_off, "")
        return out


def main(path, cmd="list", arg=None):
    x = Xiso(path)
    if cmd == "sb":
        sb = x.pread(0x10000, 0x900)
        for i in range(0, 0x60, 4):
            v, = struct.unpack_from("<I", sb, i)
            print(f"  +0x{i:02x} u32 = {v} (0x{v:08x})")
    elif cmd == "list":
        for p, ext, kind in x.walk():
            if kind == "dir":
                print(f"{p}/            <dir>")
            else:
                d, ln, fl = ext
                print(f"{p}  off=0x{d:08x} len=0x{ln:08x} ({ln}) flags={fl}")
    elif cmd == "extract":
        for p, ext, kind in x.walk():
            if kind != "file" or (arg and not p.startswith(arg)):
                continue
            d, ln, fl = ext
            if fl:
                print(f"!! {p} flags={fl} (compressed) -> skipped")
                continue
            print(f":: {p} {ln}")
    return x


if __name__ == "__main__":
    import sys
    path = sys.argv[1]
    cmd = sys.argv[2] if len(sys.argv) > 2 else "list"
    arg = sys.argv[3] if len(sys.argv) > 3 else None
    main(path, cmd, arg)
