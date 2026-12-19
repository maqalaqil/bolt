"""Pack the sparse ext4 template for a new Linux disk."""
import errno
import os
from pathlib import Path
import struct
import sys


def template(disk, destination):
    # Each record describes a populated 4 KiB block. A fresh install never has
    # to copy or decompress four gigabytes of zeros to make a writable drive.
    size = disk.stat().st_size
    if size not in (4 << 30, 64 << 30):
        raise ValueError("Expected a 4 or 64 GiB store")
    with disk.open("rb", buffering=0) as src, destination.open("xb") as out:
        out.write(b"BOLTFS01")
        offset = 0
        while offset < size:
            try:
                offset = os.lseek(src.fileno(), offset, os.SEEK_DATA)
            except OSError as exc:
                if exc.errno == errno.ENXIO:
                    break
                raise
            end = os.lseek(src.fileno(), offset, os.SEEK_HOLE)
            if offset % 4096 or end % 4096 or end <= offset:
                raise ValueError("Unexpected disk allocation")
            src.seek(offset)
            while offset < end:
                data = src.read(4096)
                if len(data) != 4096:
                    raise ValueError("Short read from store")
                if data != bytes(4096):
                    out.write(struct.pack(">I", offset // 4096))
                    out.write(data)
                offset += 4096


if __name__ == "__main__":
    work, resources = map(Path, sys.argv[1:])
    template(work / "store-4.img", resources / "store.seed")
    template(work / "store-64.img", resources / "store-64.seed")
