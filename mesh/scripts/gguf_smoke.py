"""Exercise a real GGUF on three mutually authenticated loopback processes."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import time

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("binary", type=Path)
parser.add_argument("model", type=Path)
parser.add_argument("--memory", default="2048", help="MiB per participant")
parser.add_argument("--cpus", default="1")
parser.add_argument("--gpu", action="store_true")
parser.add_argument("--tokens", default="5")
parser.add_argument("--expected", help="exact completion, including initial space")
parser.add_argument("--require-split", action="store_true", help="also check a single share cannot fit")
args = parser.parse_args()
binary = str(args.binary.resolve())
prompt = "The capital of France is"
common = ["--memory", args.memory, "--cpus", args.cpus] + (["--gpu"] if args.gpu else [])


def env(home):
    return dict(os.environ, BOLT_MESH_HOME=str(home))


def run(home, *argv, fail=False):
    result = subprocess.run([binary, *argv], env=env(home), input=prompt, text=True,
                            capture_output=True, timeout=960)
    if fail:
        assert result.returncode != 0 and "budget" in result.stderr, result
    elif result.returncode:
        raise RuntimeError(result.stderr)
    return result.stdout.strip()


def check(root):
    controller = root / "controller"
    pin = run(controller, "init")
    model = run(controller, "import", str(args.model.resolve()))
    active, pins = [], []
    try:
        for name in ("studio", "lab"):
            home = root / name
            worker_pin = run(home, "init")
            # Independent cache trees. Every reader verifies the content digest.
            cache = controller / "cache-v1"
            manifest = "model-" + model
            weights = json.loads((cache / manifest).read_text())["weights"]
            assert hashlib.sha256((weights * 2).encode()).hexdigest() == model
            for filename in (manifest, "blob-" + weights):
                shutil.copy2(cache / filename, home / "cache-v1" / filename)
            run(home, "grant", "client", "127.0.0.1:9443", pin, "status,shard")
            log = root / (name + ".log")
            with log.open("wb") as output:
                worker = subprocess.Popen([binary, "serve", "--listen", "127.0.0.1:0",
                                           "--share", model, "--parent-stdin", *common],
                                          stdin=subprocess.PIPE, stderr=output, env=env(home))
            active.append(worker)
            deadline = time.monotonic() + 300
            while True:
                line = log.read_text(encoding="utf-8")
                if line.startswith("Mesh worker ") and "\n" in line:
                    break
                if worker.poll() is not None or time.monotonic() >= deadline:
                    raise RuntimeError("worker failed to start: " + line[:400])
                time.sleep(.1)
            run(controller, "pair", name, line.split()[2], worker_pin)
            pins.append(worker_pin)
        generate = ["generate", "--model", model, "--tokens", args.tokens, *common]
        if args.require_split:
            run(controller, *generate, fail=True)
        reply = json.loads(run(controller, *generate, "--split", "studio,lab", "--pins", ",".join(pins)))
        print(json.dumps(reply, ensure_ascii=False))
        assert reply["worker"] == "local+studio+lab" and reply["text"]
        if args.expected is not None:
            assert reply["text"] == args.expected
    finally:
        for worker in active:
            worker.stdin.close()
        for worker in active:
            try:
                worker.wait(timeout=12)
            except subprocess.TimeoutExpired:
                worker.kill()
                worker.wait()
                raise


with tempfile.TemporaryDirectory() as tmp:
    check(Path(tmp).resolve())
