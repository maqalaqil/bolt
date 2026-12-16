"""Extract Alpine's raw arm64 kernel and build a minimal RAM disk around Bolt's own init.

The RAM disk is an uncompressed cpio archive with one static program and the few
kernel modules needed before the system image is mounted. The kernel neither
decompresses an archive nor starts a shell.
"""
import gzip
from pathlib import Path, PurePosixPath
import struct
import sys
import zlib

# ext4 requests crc32c by algorithm name, which modules.dep does not record.
# Each list loads in order in its own thread. See macos/guest/src/boot.rs.
STAGES = {
    "disks": ["virtio_blk", "crc32c_generic", "ext4"],
    "services": ["vmw_vsock_virtio_transport", "virtio-rng", "overlay"],
}


def kernel(source):
    # Linux EFI zboot header: offset, compressed payload size, compression type.
    data = source.read_bytes()
    if data[4:8] != b"zimg" or data[24:28] != b"gzip":
        raise ValueError("Expected Alpine's gzip EFI zboot kernel")
    offset, size = struct.unpack_from("<II", data, 8)
    if offset < 32 or size <= 0 or offset + size > len(data):
        raise ValueError("Invalid zboot payload bounds")
    image = zlib.decompress(data[offset:offset + size], wbits=31)
    if image[56:60] != b"ARM\x64":
        raise ValueError("Expected an uncompressed Linux arm64 Image")
    return image


def module_tree(image):
    """Map each module path to its contents, plus the dependency index."""
    from PySquashfsImage import SquashFsImage
    files, index = {}, None
    with SquashFsImage.from_file(str(image)) as fs:
        for item in fs.root.riter():
            path = str(item.path)
            if item.is_file and item.name == "modules.dep":
                index = fs.read_file(item.inode).decode()
            elif item.is_file and "/kernel/" in path and ".ko" in item.name:
                files["kernel/" + path.split("/kernel/", 1)[1]] = item.inode
        if not index:
            raise ValueError("The kernel image has no module index")
        dependencies = {}
        for line in index.splitlines():
            name, _, needs = line.partition(":")
            dependencies[name] = needs.split()
        return dependencies, {name: fs.read_file(inode) for name, inode in files.items()
                              if name in wanted(dependencies)}


def stem(path):
    return PurePosixPath(path).name.split(".ko", 1)[0].replace("-", "_")


def order(dependencies, names):
    """Dependencies first. modules.dep already lists them transitively."""
    paths = {stem(path): path for path in dependencies}
    result = []
    for name in names:
        path = paths.get(name.replace("-", "_"))
        if path is None:
            raise ValueError(f"Missing kernel module {name}")
        for item in [*reversed(dependencies[path]), path]:
            if item not in result:
                result.append(item)
    return result


def wanted(dependencies):
    return {path for names in STAGES.values() for path in order(dependencies, names)}


def cpio(entries):
    """Write a newc archive with root ownership and fixed timestamps.

    Data is file contents, or a (major, minor) pair for a character device.
    """
    out = bytearray()
    for number, (name, mode, data) in enumerate([*entries, ("TRAILER!!!", 0, b"")], 1):
        encoded = name.encode() + b"\0"
        device = data if isinstance(data, tuple) else (0, 0)
        data = b"" if isinstance(data, tuple) else data
        links = 2 if mode & 0o170000 == 0o40000 else 1
        fields = [number, mode, 0, 0, links, 0, len(data), 0, 0, *device, len(encoded), 0]
        out += b"070701" + b"".join(b"%08X" % field for field in fields) + encoded
        out += bytes(-len(out) % 4)
        out += data
        out += bytes(-len(out) % 4)
    return bytes(out)


def prepare(boot, init, dest):
    dependencies, contents = module_tree(boot / "modloop-virt")
    entries = [(name, 0o40755, b"") for name in ("dev", "proc", "newroot", "modules")]
    # Without a console the first process starts with closed standard streams.
    entries.append(("dev/null", 0o20666, (1, 3)))
    entries.append(("dev/console", 0o20600, (5, 1)))
    entries.append(("init", 0o100755, init.read_bytes()))
    packed = set()
    for stage, names in STAGES.items():
        paths = order(dependencies, names)
        listing = "".join(stem(path) + ".ko\n" for path in paths)
        entries.append((f"modules/{stage}", 0o100644, listing.encode()))
        for path in paths:
            if path not in packed:
                packed.add(path)
                data = contents[path]
                data = gzip.decompress(data) if path.endswith(".gz") else data
                entries.append((f"modules/{stem(path)}.ko", 0o100644, data))
    (dest / "vmlinuz").write_bytes(kernel(boot / "vmlinuz-virt"))
    (dest / "initramfs").write_bytes(cpio(entries))


if __name__ == "__main__":
    work, init, resources = map(Path, sys.argv[1:])
    # The build script verifies the exact wheel hash before importing it.
    sys.path.insert(0, str(work / "squashfs.whl"))
    prepare(work / "boot", init, resources)
