"""Pack the sparse ext4 template and the pinned guest's own virtio socket drivers."""
import errno
import os
from pathlib import Path
import struct
import sys


def template(disk, destination):
    # Each record describes a populated 4 KiB block. A fresh install never has
    # to copy or decompress four gigabytes of zeros to make a writable drive.
    size = disk.stat().st_size
    if size != 4 << 30:
        raise ValueError("Expected a 4 GiB store")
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


def modules(image, dest):
    from PySquashfsImage import SquashFsImage
    names = {"vsock.ko", "vmw_vsock_virtio_transport_common.ko", "vmw_vsock_virtio_transport.ko"}
    with SquashFsImage.from_file(str(image)) as fs:
        for item in fs.root.riter():
            if item.is_file and item.name in names and "/kernel/net/vmw_vsock/" in str(item.path):
                (dest / item.name).write_bytes(fs.read_file(item.inode))
                names.remove(item.name)
    if names:
        raise ValueError(f"Missing guest socket drivers: {names}")


if __name__ == "__main__":
    work, resources = map(Path, sys.argv[1:])
    # The build script verifies the exact wheel hash before importing it.
    sys.path.insert(0, str(work / "squashfs.whl"))
    modules(work / "boot/modloop-virt", work / "root")
    template(work / "store.img", resources / "store.seed")
