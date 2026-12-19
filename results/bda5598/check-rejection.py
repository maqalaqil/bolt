"""Reproduce the reason this experiment is excluded. No scores."""
import json
from pathlib import Path

root = Path(__file__).resolve().parent
flags = []
count = 0
for path in sorted(root.glob("*/*/throughput.json")):
    for block in json.loads(path.read_text())["blocks"]:
        if "bolt_idle" not in block:
            continue
        count += 1
        before, after = block["bolt_before"]["fds"], block["bolt_idle"]["fds"]
        if after > before + 1 or block["bolt_idle"]["network_fds"]:
            flags.append((str(path.relative_to(root)), block["engine"], block["workload"],
                          block["level"], before, after, block["bolt_idle"]["network_fds"]))
if count != 192 or flags != [
    ("repeat/source-kiri-1/throughput.json", "bolt", "shell", 1, 13, 15, 0)
]:
    raise SystemExit("unexpected observations")
print("Excluded. One of 192 checks failed.", flags[0])
