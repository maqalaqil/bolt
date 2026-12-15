"""Create a reproducible .tar.gz with no local account names or filesystem metadata."""
from pathlib import Path
import gzip
import sys
import tarfile


def archive(root, output):
    root, output = Path(root), Path(output)
    with output.open("xb") as file, gzip.GzipFile(
        filename="", mode="wb", fileobj=file, mtime=0
    ) as stream, tarfile.open(fileobj=stream, mode="w|", format=tarfile.USTAR_FORMAT) as tar:
        for item in [root, *sorted(root.rglob("*"))]:
            if item.is_symlink() or not (item.is_file() or item.is_dir()):
                raise ValueError(f"Unexpected file type in distribution: {item}")
            entry = tarfile.TarInfo(item.relative_to(root.parent).as_posix())
            entry.mode = 0o755 if item.is_dir() or item.stat().st_mode & 0o111 else 0o644
            if item.is_dir():
                entry.type = tarfile.DIRTYPE
                tar.addfile(entry)
            else:
                entry.size = item.stat().st_size
                with item.open("rb") as source:
                    tar.addfile(entry, source)


if __name__ == "__main__":
    archive(*sys.argv[1:])
