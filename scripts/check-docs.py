"""Check inline local links in Bolt's current Markdown guides."""
from functools import lru_cache
from pathlib import Path
import re
import sys
from urllib.parse import unquote, urlsplit

ROOT = Path(__file__).resolve().parents[1]
LINK = re.compile(r'\]\(([^ )]+)\)|(?:href|src)="([^"]+)"')


def prose(path):
    fence = None
    for number, line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
        marker = re.match(r"^ {0,3}(\x60{3,}|~{3,})", line)
        if marker:
            if fence is None:
                fence = marker[1]
            elif marker[1].startswith(fence):
                fence = None
        elif fence is None:
            yield number, line


@lru_cache(None)
def headings(path):
    anchors = set()
    for _, line in prose(path):
        match = re.match(r"^#{1,6}\s+(.+)", line)
        if match:
            title = re.sub(r"\[([^]]+)\]\([^)]+\)", r"\1", match[1])
            slug = re.sub(r"[^\w -]", "", title.lower().strip()).replace(" ", "-")
            anchor = slug
            i = 0
            while anchor in anchors:
                i += 1
                anchor = f"{slug}-{i}"
            anchors.add(anchor)
    return anchors


def main():
    errors = []
    count = 0
    for pattern in ("*.md", "docs/*.md", "examples/**/*.md"):
        for path in sorted(ROOT.glob(pattern)):
            for number, line in prose(path):
                for markdown, html in LINK.findall(line):
                    raw = markdown or html
                    link = urlsplit(raw)
                    if link.scheme or link.netloc:
                        continue
                    count += 1
                    target = (path.parent / unquote(link.path)).resolve() if link.path else path
                    if target.is_dir() and link.fragment:
                        target /= "README.md"
                    if not target.is_relative_to(ROOT) or not target.exists() or (
                        link.fragment and target.suffix == ".md"
                        and unquote(link.fragment) not in headings(target)
                    ):
                        errors.append(f"{path.relative_to(ROOT)}:{number} broken link {raw}")
    if errors:
        sys.exit("\n".join(errors))
    print(f"Checked {count} local documentation links.")


if __name__ == "__main__":
    main()
