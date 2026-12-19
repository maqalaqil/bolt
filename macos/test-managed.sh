#!/usr/bin/env bash
# Requires an Apple Silicon Mac with hardware virtualization. No existing data,
# external kernels, downloads or Lima installations are used by this test.
set -euo pipefail
app=${1:?"Pass an absolute path to a complete Bolt.app"}
# engine.sh alone fills Contents without the app's metadata.
if [[ -e $app/Contents/Info.plist ]]; then codesign --verify --deep --strict "$app"; fi
export BOLT_VERSION
BOLT_VERSION=$(awk -F'"' '/^version =/ {print $2; exit}' "$(dirname "$0")/../Cargo.toml")
env -u BOLT_KERNEL -u BOLT_LIMACTL python3 - "$app" <<'PY'
from contextlib import contextmanager
import hashlib
import io
import json
import os
from pathlib import Path
import select
import subprocess
import sys
import tarfile
import tempfile
import time

contents = Path(sys.argv[1]).resolve() / "Contents"
helper = contents / "MacOS/BoltGuest"
version = os.environ["BOLT_VERSION"]
script = ["--network", "none", "--read-only", "--entrypoint", "/bin/sh", "alpine:demo", "-ec"]

@contextmanager
def boot(directory):
    owner = subprocess.Popen([helper, "managed", directory, "1", "1"], stdout=subprocess.PIPE)
    try:
        assert select.select([owner.stdout], [], [], 36)[0] and owner.stdout.readline() == b"READY\n"
        yield owner
    finally:
        if owner.poll() is None:
            owner.terminate()
            assert owner.wait(6) == 0
            assert not (directory / "control.sock").exists()

def call(*args, expected=0):
    result = subprocess.run([helper, "request-stdin", state], input=json.dumps(args).encode(),
                            capture_output=True, timeout=12)
    assert result.returncode == expected, (result.returncode, result.stdout[:400], result.stderr[:400])
    return result.stdout

def upload(path, name, expected):
    with path.open("rb") as source:
        result = subprocess.run([helper, "import", state, name], stdin=source, capture_output=True, timeout=30)
    assert result.returncode == expected, (result.stdout[:200], result.stderr[:200])

with tempfile.TemporaryDirectory(prefix="bolt-managed-") as folder:
    root = Path(folder)
    # A typical Application Support path can exceed Darwin's sun_path limit.
    state = root / ("User data " * 12)
    state.mkdir(mode=0o700)
    with boot(state):
        assert call("--version") == f"bolt {version}\n".encode()
        assert b"alpine:demo sha256:36091efacd083c1cf5a8c837272530bff4fc72db1fbfdef559f52de0d890bca4" in call("images")
        size = (state / "images.ext4").stat().st_size
        assert size == 64 << 30, size
        # A second engine must never open the same disk.
        second = subprocess.run([helper, "managed", state, "--detached"], capture_output=True, timeout=20)
        assert second.returncode == 125 and b"busy" in second.stderr
        # A second app shares the running engine and leaves it running.
        with subprocess.Popen([helper, "managed", state], stdout=subprocess.PIPE) as guest:
            assert select.select([guest.stdout], [], [], 20)[0] and guest.stdout.readline() == b"READY\n"
            guest.terminate()
            guest.wait(5)
        assert call("--version") == f"bolt {version}\n".encode()
        starter = json.loads(call("image", "inspect", "alpine:demo"))
        assert starter["Id"].encode() in call("images") and starter["RepoTags"] == ["alpine:demo"]
        assert not starter["Config"].get("Entrypoint") and not starter["Config"].get("Cmd")
        call("run", "-d", "--name", "invalid", "--network", "host", "alpine:demo", expected=125)
        call("run", "-d", "--name", "invalid", "--network", "none", "--privileged", expected=125)
        assert json.loads(call("ps", "--json")) == []
        call("run", "-d", "--name", "invalid", "--network", "none", "--volume", "/store:/tmp",
             "alpine:demo", expected=125)
        call("run", "-d", "--name", "prefs", "--network", "loopback", "--read-only", "--restart", "on-failure:2",
             "--hostname", "bolt-test", "--env", "CHECK=literal value", "--workdir", "/mnt",
             "--volume", "settings:/mnt", "--security-opt", "no-new-privileges",
             "--health-cmd", "true", "--health-interval", "1s", "--health-retries", "2",
             "--entrypoint", "/bin/sh", "alpine:demo", "-ec", 'echo "$CHECK"; exec sleep 60')
        raw = call("ps", "--json")
        assert b"literal value" not in raw
        before, = json.loads(raw)
        assert before["restart_policy"] == "on-failure:2" and before["network"] == "loopback"
        assert before["mount_count"] == 1 and before["env_count"] >= 1
        call("update", "--id", "0"*32, "--restart", "always", "prefs", expected=125)
        call("update", "--id", before["id"], "--restart", "always", "prefs")
        after, = json.loads(call("ps", "--json"))
        assert after["restart_policy"] == "always" and after["pid"] == before["pid"] and after["id"] == before["id"]
        assert b"literal value" in call("logs", "--id", before["id"], "prefs")
        call("stop", "--id", before["id"], "prefs")
        call("api", expected=125)
        call("logs", "unguarded", expected=125)
        call("run", "--rm", *script, "bad\0argument", expected=125)
        assert call("run", "--rm", *script,
                    "test $$ = 1; test -z \"$(ip route)\"; /usr/bin/timeout -k 2s 5s /bin/true; "
                    "echo 'first line'; printf '\\000last'; exit 37", expected=37) == b"first line\n\x00last"
        assert len(call("run", "--rm", *script, "head -c 300000 /dev/zero")) == 262145
        call("run", "-d", "--name", "clock", *script,
             'echo "Hello from Bolt!"\nwhile true; do date -u; sleep 5; done')
        service, = json.loads(call("ps", "--json"))
        assert service["name"] == "clock"
        with subprocess.Popen([helper, "request-stdin", state], stdin=subprocess.PIPE, stdout=subprocess.PIPE) as job:
            job.stdin.write(json.dumps(["run", "--rm", *script, "echo live; sleep 45"]).encode())
            job.stdin.close()
            assert select.select([job.stdout], [], [], 6)[0] and job.stdout.readline() == b"live\n"
            assert b"Hello from Bolt!" in call("logs", "--id", service["id"], "clock")
            call("stop", "--id", "0"*32, "clock", expected=125)
            call("stop", "--id", service["id"], "clock")
            job.terminate()
            job.wait(3)
        assert json.loads(call("ps", "--json")) == []
        image = root / "my archive.tar"
        with tarfile.open(image, "w") as archive:
            for name in ("bin", "dev", "proc", "tmp"):
                directory = tarfile.TarInfo(name)
                directory.type = tarfile.DIRTYPE
                directory.mode = 0o755
                archive.addfile(directory)
            item = tarfile.TarInfo("hello")
            item.size = 4 << 20
            archive.addfile(item, io.BytesIO(os.urandom(item.size)))
        upload(image, "trial:v1", 0)
        upload(image, "trial:v1", 125)
        snapshot = call("images")
        assert ("trial:v1 sha256:" + hashlib.sha256(image.read_bytes()).hexdigest()).encode() in snapshot
    with boot(state) as disposable:
        assert call("images") == snapshot
        assert json.loads(call("ps", "--json")) == []
        # Simulate abrupt VM loss immediately after the guest acknowledged
        # a new import. Only kill the VM created for this temporary store.
        upload(image, "trial:crash", 0)
        disposable.kill()
        assert disposable.wait(6) == -9
    with boot(state):
        restored = call("images")
        assert b"trial:crash sha256:" in restored and b"trial:v1 sha256:" in restored
        assert call("run", "--rm", *script, "echo recovered") == b"recovered\n"
    sentinel = root / "untouched"
    sentinel.write_bytes(b"keep me")
    other = root / "other"
    other.mkdir(mode=0o700)
    (other / "images.ext4").symlink_to(sentinel)
    rejected = subprocess.run([helper, "managed", other], capture_output=True, timeout=5)
    assert rejected.returncode == 125 and sentinel.read_bytes() == b"keep me"
    print("Managed VM passed first boot, foreground jobs, live logs, cancellation, identity checks, "
          "archive transfer, crash recovery, restart, lock contention and data safety.")
PY
