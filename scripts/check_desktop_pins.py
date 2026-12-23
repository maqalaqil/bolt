"""Check all Desktop wheel pins against release-specific PyPI metadata."""

from datetime import datetime
import json
from pathlib import Path
import re
import sys
import time
from urllib.error import HTTPError
from urllib.request import urlopen


DESKTOP = Path(__file__).resolve().parents[1] / "desktop"
REQUIREMENTS = ("requirements.txt", "requirements-build.txt", "requirements-ssh.txt")


def pins(path):
    """Accept only Bolt's narrow lock format. Check every platform on any host."""
    directives = ({"-r requirements.txt"} if path.name == "requirements-build.txt"
                  else {"--require-hashes", "--only-binary=:all:"})
    lines = path.read_text(encoding="utf-8").replace("\\\n", " ").splitlines()
    found = False
    for line in map(str.strip, lines):
        if not line or line.startswith("#"):
            continue
        if line in directives:
            directives.remove(line)
            continue
        match = re.fullmatch(
            r'([a-zA-Z0-9][\w.-]*)==([0-9]+(?:\.[0-9]+)+)'
            r'(?:\s*;\s*sys_platform == "(?:darwin|win32)")?'
            r'((?:\s+--hash=sha256:[0-9a-f]{64})+)', line, re.ASCII)
        if not match:
            raise ValueError(f"{path.name}: unsupported requirement or missing wheel hash")
        name, version, hashes = match.groups()
        found = True
        yield name, version, {item.split(":")[1] for item in hashes.split()}
    if directives or not found:
        raise ValueError(f"{path.name}: missing wheel policy or pins")


def canonical(name):
    return re.sub(r"[-_.]+", "-", name).lower()


def fetch(name, version):
    url = f"https://pypi.org/pypi/{canonical(name)}/{version}/json"
    for attempt in range(3):
        try:
            with urlopen(url, timeout=12) as response:
                return json.load(response)
        except OSError as error:
            if attempt == 2 or (isinstance(error, HTTPError) and error.code < 500
                                and error.code != 429):
                raise
            time.sleep(2 ** attempt)


def check(name, version, hashes, release):
    info = release["info"]
    if canonical(info["name"]) != canonical(name) or info["version"] != version:
        raise ValueError("wrong PyPI release")
    if info["yanked"] is not False:
        raise ValueError("yanked release")
    wheels = {file["digests"]["sha256"] for file in release["urls"]
              if file["packagetype"] == "bdist_wheel" and file["yanked"] is False}
    if hashes - wheels:
        raise ValueError("missing or yanked wheel hashes: " + ", ".join(sorted(hashes - wheels)))
    advisories = release["vulnerabilities"]
    if not isinstance(advisories, list):
        raise ValueError("expected a list of advisories")
    for advisory in advisories:
        withdrawn = advisory["withdrawn"]
        if withdrawn is None:
            raise ValueError(f"active advisory {advisory['id']}")
        if datetime.fromisoformat(withdrawn.replace("Z", "+00:00")).tzinfo is None:
            raise ValueError("invalid advisory withdrawal timestamp")


def main():
    for filename in REQUIREMENTS:
        for name, version, hashes in pins(DESKTOP / filename):
            print(f"Checking {name}=={version} (wheel pins: {len(hashes)})", flush=True)
            check(name, version, hashes, fetch(name, version))


if __name__ == "__main__":
    try:
        main()
    except (OSError, KeyError, TypeError, ValueError, AttributeError) as error:
        sys.exit(f"Desktop dependency check failed: {error}")
