#!/usr/bin/env python3
"""Exercise PostgreSQL upgrade and rollback on disposable Mac engine disks."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import secrets
import shutil
import subprocess
import tempfile
import time

# Official postgres:16 for Linux arm64. Keep the fixture independent of tag updates.
IMAGE = "postgres@sha256:ecbbbb0453093dc78b6b392958709fe7a7c631c1e860f0123ef4938c2c5246ea"


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def test(previous, candidate):
    for role, app in (("previous", previous), ("candidate", candidate)):
        subprocess.run(["codesign", "--verify", "--deep", "--strict", app], check=True)
        guest = app / "Contents/Resources/guest.img"
        print(role, "guest.img SHA-256", hashlib.sha256(guest.read_bytes()).hexdigest(), flush=True)

    root = Path(tempfile.mkdtemp(prefix="bolt-postgres.", dir="/private/tmp"))
    upgraded = root / "engine"
    store = upgraded
    backup = root / "backup"
    restored = root / "rollback"
    config = root / "docker"
    config.mkdir()
    env = dict(os.environ, DOCKER_CONFIG=str(config))
    env.pop("DOCKER_CONTEXT", None)
    env.pop("DOCKER_HOST", None)
    env.pop("DOCKER_API_VERSION", None)

    # Never infer the engine endpoint from a Docker context.
    def endpoint():
        return "unix://" + str(store / "docker.sock")

    def engine(*args):
        return subprocess.check_output([app / "Contents/Resources/bin/bolt", "engine", *args],
                                       env=dict(env, BOLT_ENGINE_DIR=str(store)), timeout=90, text=True)

    def status():
        result = json.loads(engine("status", "--json"))
        require(result["dockerHost"] == endpoint(), "Unexpected engine socket")
        return result

    def start(action="start"):
        engine(action)
        state = status()
        require(state["state"] == "running" and not state["apiSocketAllowed"], "Unexpected VM state")
        return state["pid"]

    def stop():
        engine("stop")
        require(status()["state"] == "stopped", "Cannot confirm the VM stopped")

    def docker(*args, timeout=60):
        return subprocess.check_output(["docker", "--host", endpoint(), *args], env=env,
                                       text=True, timeout=timeout, stderr=subprocess.PIPE).strip()

    def sql(statement):
        return docker("exec", cid, "psql", "-X", "-Atq", "-U", "postgres", "-v", "ON_ERROR_STOP=1",
                      "-c", statement, timeout=15)

    def ready():
        # PostgreSQL runs a temporary server while it initializes. Wait for
        # the final postmaster to replace the entrypoint before making writes.
        until = time.monotonic() + 120
        while True:
            try:
                if docker("exec", cid, "cat", "/proc/1/comm") == "postgres" and sql("SELECT 1") == "1":
                    break
            except subprocess.CalledProcessError:
                pass
            if time.monotonic() >= until:
                raise RuntimeError("PostgreSQL did not become ready")
            time.sleep(1)
        obj = json.loads(docker("inspect", cid))[0]
        require(obj["Id"] == cid and obj["State"]["Running"], "Container identity changed")
        require(obj["Image"] == image_id and
                docker("image", "inspect", "--format", "{{.Id}}", IMAGE) == image_id,
                "PostgreSQL image changed")
        host = obj["HostConfig"]
        require(host["NetworkMode"] == "none" and host["RestartPolicy"]["Name"] == "unless-stopped",
                "Database network or restart policy changed")
        uid = docker("exec", cid, "id", "-u", "postgres")
        ids = docker("exec", cid, "awk", '/^Uid:/ {print $2, $3}', "/proc/1/status").split()
        require(int(uid) > 0 and ids == [uid, uid], "Postmaster must run as the postgres user")
        require(any(m["Name"] == "pgdata" and m["Destination"] == "/var/lib/postgresql/data"
                    for m in obj["Mounts"] if m["Type"] == "volume"), "Data volume changed")

    def verify(stage, expected):
        ready()
        actual = sql("SELECT value FROM proof ORDER BY seq")
        require(actual.splitlines() == expected, f"Committed records differ after {stage}")
        print("PASS", stage, flush=True)

    env["POSTGRES_PASSWORD"] = secrets.token_hex(24)
    before, after = secrets.token_hex(16), secrets.token_hex(16)
    app = previous
    try:
        engine("set", "--cpus", "2", "--memory", "2", "--disk", "4")
        start()
        require(not docker("ps", "-aq"), "Expected a clean VM")
        print("Pulling", IMAGE, flush=True)
        docker("pull", IMAGE, timeout=600)
        image_id = docker("image", "inspect", "--format", "{{.Id}}", IMAGE)
        require(re.fullmatch(r"sha256:[0-9a-f]{64}", image_id), "Missing PostgreSQL image ID")
        print("PostgreSQL image", image_id, flush=True)
        cid = docker("run", "-d", "--pull", "never", "--name", "db", "--restart", "unless-stopped",
                     "--network", "none", "-e", "POSTGRES_PASSWORD",
                     "-v", "pgdata:/var/lib/postgresql/data", IMAGE)
        ready()
        sql(f"CREATE TABLE proof(seq integer PRIMARY KEY, value text); INSERT INTO proof VALUES (1,'{before}')")
        verify("initial committed write", [before])
        stop()
        # Clone only a stopped disk. Never expose the backup itself to the candidate.
        subprocess.run(["/bin/cp", "-cR", store, backup], check=True)
        app = candidate
        pid = start()
        verify("upgrade from previous app", [before])
        sql(f"INSERT INTO proof VALUES (2,'{after}')")
        docker("kill", "--signal", "KILL", cid)
        require(not json.loads(docker("inspect", cid))[0]["State"]["Running"], "Kill did not stop Postgres")
        docker("start", cid)
        verify("PostgreSQL SIGKILL recovery", [before, after])
        require(start("restart") != pid, "VM was reused on restart")
        verify("candidate VM restart", [before, after])
        stop()
        subprocess.run(["/bin/cp", "-cR", backup, restored], check=True)
        app, store = previous, restored
        start()
        verify("rollback to pre-upgrade backup", [before])
        marker = secrets.token_hex(16)
        sql(f"INSERT INTO proof VALUES (3,'{marker}')")
        verify("write to restored copy", [before, marker])
        stop()
        app, store = candidate, upgraded
        start()
        verify("upgraded store intact after rollback", [before, after])
    except subprocess.CalledProcessError as exc:
        if exc.stderr:
            print(exc.stderr.replace(env["POSTGRES_PASSWORD"], "[redacted]"), flush=True)
        raise
    finally:
        # If shutdown cannot be confirmed, do not remove the disk.
        stop()
        shutil.rmtree(root)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("previous", type=Path)
    parser.add_argument("candidate", type=Path)
    args = parser.parse_args()
    test(args.previous.resolve(strict=True), args.candidate.resolve(strict=True))
