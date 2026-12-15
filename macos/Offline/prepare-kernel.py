"""Extract the raw arm64 Image and add a minimal offline init to Alpine's initrd."""
import gzip
from pathlib import Path
import struct
import subprocess
import sys
import zlib


def prepare(boot, dest):
    # Linux EFI zboot header: offset, compressed payload size, compression type.
    data = (boot / "vmlinuz-virt").read_bytes()
    if data[4:8] != b"zimg" or data[24:28] != b"gzip":
        raise ValueError("Expected Alpine's gzip EFI zboot kernel")
    offset, size = struct.unpack_from("<II", data, 8)
    if offset < 32 or size <= 0 or offset + size > len(data):
        raise ValueError("Invalid zboot payload bounds")
    kernel = zlib.decompress(data[offset:offset + size], wbits=31)
    if kernel[56:60] != b"ARM\x64":
        raise ValueError("Expected an uncompressed Linux arm64 Image")
    (dest / "vmlinuz").write_bytes(kernel)

    # Linux supports concatenated compressed newc archives. Keep Alpine's
    # stock modules and tools, and select our own PID 1 through rdinit.
    extra = subprocess.check_output(
        ["/usr/bin/tar", "--format", "newc", "--uid", "0", "--gid", "0",
         "-cf", "-", "bolt-boot"], cwd=Path(__file__).resolve().parent
    )
    original = (boot / "initramfs-virt").read_bytes()
    (dest / "initramfs").write_bytes(original + gzip.compress(extra, mtime=0))


if __name__ == "__main__":
    prepare(Path(sys.argv[1]), Path(sys.argv[2]))
