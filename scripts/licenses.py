"""Emit a deterministic local notice file for the selected locked Cargo graph."""
import json
from pathlib import Path
import subprocess
import sys


def notices(target):
    graph = json.loads(subprocess.check_output([
        "cargo", "metadata", "--locked", "--format-version", "1", "--filter-platform", target
    ]))
    print("Bolt • Rust dependency notices\n")
    print("Each upstream license applies to its own component. Where several")
    print("licenses are offered as alternatives, one applicable text is included.\n")
    for package in sorted(graph["packages"], key=lambda p: (p["name"], p["version"])):
        if package["id"] in graph["workspace_members"]:
            continue
        folder = Path(package["manifest_path"]).parent
        title = f'{package["name"]} {package["version"]}'
        print(title)
        print("=" * len(title))
        print(package["license"], package.get("repository") or "", sep="\n")
        options = ("LICENSE-MIT", "LICENSE-MIT.md", "LICENSE-BOOST", "LICENSE", "LICENSE.md", "LICENSE.txt")
        paths = [next((folder / name for name in options if (folder / name).is_file()), None)]
        if "Unicode-3.0" in package["license"]:
            paths.append(folder / "LICENSE-UNICODE")
        for path in paths:
            if path is None or not path.is_file():
                raise ValueError(f"Review missing license for {title}")
            print(path.read_text(encoding="utf-8").strip(), end="\n\n")


if __name__ == "__main__":
    notices(sys.argv[1])
