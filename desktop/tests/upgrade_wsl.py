"""Upgrade the last published installation on a disposable, dedicated WSL 2 runner."""
import hashlib
import json
import os
from pathlib import Path
import re
import secrets
import subprocess
import sys
import tempfile
import time
import tomllib
from wsl_payload import check_payload

ROOT = Path(__file__).resolve().parents[2]
INSTALLER = "Bolt-windows-x86_64-Setup.exe"
PREVIOUS = "0.3.0-dev.33"
PREVIOUS_SHA = "2f5acabd95b53e8b3ebf9f01d5d62da339c00bd84d3ebbc3f051153a5396adf8"
IMAGE = "postgres@sha256:ecbbbb0453093dc78b6b392958709fe7a7c631c1e860f0123ef4938c2c5246ea"
PIPE = "npipe:////./pipe/bolt_engine"
SILENT = ["/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART"]


def require(ok, reason):
    if not ok:
        raise RuntimeError(reason)


def digest(path):
    with path.open("rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest()


def run(*args, timeout=60, **options):
    return subprocess.run(args, check=True, stdin=subprocess.DEVNULL, timeout=timeout, **options)


def check_install(exe, report, expected, stage):
    completed = subprocess.run([exe, "--check-install", report], stdin=subprocess.DEVNULL, timeout=180)
    text = report.read_text(encoding="utf-8", errors="replace").strip() if report.is_file() else ""
    if completed.returncode == 0 and text == f"bolt {expected}\nalpine:demo OK":
        return
    # Errors can contain arbitrary guest output. Only print known diagnostics.
    diagnostics = (
        ("An image tag may also contain a colon", "desktop rejected an image reference"),
        ("Could not read the image list", "invalid image listing"),
        ("Duplicate image tag", "duplicate image tag"),
        ("Could not verify Bolt's dedicated", "guest identity verification failed"),
        ("The pinned starter", "starter image checksum mismatch"),
        ("WSL could not open this path", "package path mapping failed"),
        ("Permission denied", "permission denied"),
        ("The engine took too long", "engine timeout"),
        ("alpine:demo OK", "unexpected version or exit code"),
    )
    reason = next((message for marker, message in diagnostics if marker in text),
                  "unrecognized report" if text else "missing or empty report")
    raise RuntimeError(f"{stage} --check-install exited {completed.returncode} ({reason})")


def docker(*args, timeout=60, quiet=False, **options):
    completed = run("docker", "--host", PIPE, *args, timeout=timeout, stdout=subprocess.PIPE,
                    stderr=subprocess.DEVNULL if quiet else None, **options)
    return completed.stdout.decode("utf-8").strip()


def sql(query, quiet=False):
    return docker("exec", "db", "psql", "-X", "-Atq", "-U", "postgres", "-v", "ON_ERROR_STOP=1",
                  "-c", query, quiet=quiet)


def ready(stage):
    deadline = time.monotonic() + 90
    while True:
        try:
            # PostgreSQL uses a temporary initialization server before exec.
            if (docker("exec", "db", "cat", "/proc/1/comm", quiet=True) == "postgres"
                    and sql("SELECT 1", quiet=True) == "1"):
                break
        except subprocess.CalledProcessError:
            pass
        if time.monotonic() > deadline:
            raise RuntimeError(f"PostgreSQL did not become ready during {stage}")
        time.sleep(1)


def check(cid, expected, stage):
    ready(stage)
    info = json.loads(docker("inspect", "db"))[0]
    require(info["Id"] == cid, f"Container replaced during {stage}")
    volumes = [m["Name"] for m in info["Mounts"]
               if m["Type"] == "volume" and m["Destination"] == "/var/lib/postgresql/data"]
    require(volumes == ["pgdata"], f"Wrong volume during {stage}")
    status = docker("exec", "db", "cat", "/proc/1/status")
    ids = next(line.split()[1:3] for line in status.splitlines() if line.startswith("Uid:"))
    require(len(ids) == 2 and all(int(uid) > 0 for uid in ids), "Expected non-root PostgreSQL")
    require(sql("SELECT value FROM proof ORDER BY seq").splitlines() == expected, f"Wrong data during {stage}")
    print(f"PASS {stage}")


def exercise(work, runtime):
    old = work / INSTALLER
    candidate = ROOT / "target/desktop" / INSTALLER
    version = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))["package"]["version"]
    url = f"https://github.com/maqalaqil/bolt/releases/download/v{PREVIOUS}/{INSTALLER}"
    run("curl.exe", "-q", "-fsSL", "--proto", "=https", "--retry", "2", "--max-time", "120",
        "-o", old, url, timeout=180)
    require(digest(old) == PREVIOUS_SHA, "Unexpected previous installer digest")
    checksum = candidate.with_suffix(".exe.sha256").read_text(encoding="ascii").strip()
    require(checksum == f"{digest(candidate)}  {INSTALLER}", "Unexpected candidate installer digest")
    package = work / "Bolt upgrade"
    tool = package / "bolt-engine.exe"
    record = runtime / "runtime.json"
    wsl = Path(os.environ["SystemRoot"]) / "System32/wsl.exe"

    def guest(*args, timeout=60):
        return run(wsl, "--distribution", identity["name"], "--user", "bolt", "--cd", "/home/bolt",
                   "--exec", *args, timeout=timeout, stdout=subprocess.PIPE).stdout.strip()

    def install(setup, expected, stage):
        print(f"Installing {stage}")
        run(setup, *SILENT, "/SP-", f"/DIR={package}", timeout=120)
        if setup == candidate:
            check_payload(package, candidate.parent / "Bolt-windows-x86_64.zip")
        check_install(package / "Bolt.exe", work / f"{stage}.txt", expected, stage)
        current = json.loads(record.read_text(encoding="ascii"))
        require(current.get("ready") is True and re.fullmatch("Bolt-[a-f0-9]{24}", current["name"]),
                "Invalid guest registration")
        return current

    def status():
        return json.loads(run(tool, "status", "--json", stdout=subprocess.PIPE).stdout)

    def start():
        # The working tree may still use the published version. Check actual bytes.
        for name in ("bolt", "alpine.tar.gz"):
            installed = digest(package / "engine" / name)
            require(guest("/usr/bin/sha256sum", f".bolt-desktop/{name}").split()[0].decode() == installed,
                    f"WSL retained a different {name}")
            print(f"Guest {name} SHA256 {installed}")
        run(tool, "start", timeout=150)
        require(status()["dockerHost"] == PIPE, "Unexpected Docker endpoint")

    def stop():
        docker("stop", "db")
        run(tool, "stop")
        require(status() == {"state": "stopped"}, "Windows pipe still active")
        guest("/bin/sync")
        run(wsl, "--terminate", identity["name"], stdout=subprocess.DEVNULL)

    # All guest changes, including the two private backup directories, live
    # only on the fresh runner. Never register or remove other distributions.
    try:
        identity = install(old, PREVIOUS, "previous")
        previous = {name: digest(package / name) for name in (
            "Bolt.exe", "engine/bolt", "engine/alpine.tar.gz", "bolt-engine.exe", "bolt-idmap",
            "bolt-mcp.exe", "bolt-mesh.exe",
        )}
        start()
        require(not docker("ps", "-aq"), "Expected an empty WSL engine")
        docker("pull", IMAGE, timeout=420)
        image_id = docker("image", "inspect", "--format", "{{.Id}}", IMAGE)
        require(re.fullmatch(r"sha256:[0-9a-f]{64}", image_id), "Missing PostgreSQL image identity")
        cid = docker("run", "-d", "--name", "db", "--pull", "never", "--network", "none",
                     "--restart", "unless-stopped", "-e", "POSTGRES_PASSWORD",
                     "-v", "pgdata:/var/lib/postgresql/data", IMAGE,
                     env=dict(os.environ, POSTGRES_PASSWORD=secrets.token_hex(24)))
        ready("initial launch")
        sql("CREATE TABLE proof(seq integer PRIMARY KEY, value text); INSERT INTO proof VALUES(1,'before')")
        check(cid, ["before"], f"{PREVIOUS} committed write")
        stop()
        # Copy with the engine's UID mapping, including the database owner.
        copy = ["/home/bolt/.bolt-desktop/bolt", "unshare", "/bin/cp", "-a"]
        guest(*copy, ".local/share/bolt", "before-upgrade", timeout=180)
        guest("/bin/cp", "-a", ".bolt-desktop", "before-engine")

        require(install(candidate, version, "candidate") == identity, "Upgrade replaced the guest")
        start()
        docker("start", "db")
        check(cid, ["before"], "upgrade in place")
        sql("INSERT INTO proof VALUES(2,'after')")
        docker("kill", "--signal", "KILL", "db")
        require(not json.loads(docker("inspect", "db"))[0]["State"]["Running"], "Expected process exit")
        docker("start", "db")
        check(cid, ["before", "after"], "PostgreSQL SIGKILL recovery")
        pid = status()["pid"]
        run(tool, "restart", timeout=190)
        require(status()["pid"] != pid, "Engine restart reused the Windows process")
        check(cid, ["before", "after"], "engine restart")
        stop()

        # Restore a separate copy. Preserve both the original backup and
        # upgraded store. Only the previous engine opens the restored copy.
        guest(*copy, "before-upgrade", "restored", timeout=180)
        guest("/bin/cp", "-a", "before-engine", "restored-engine")
        guest("/bin/mv", ".local/share/bolt", "after-upgrade")
        guest("/bin/mv", "restored", ".local/share/bolt")
        guest("/bin/mv", ".bolt-desktop", "after-engine")
        guest("/bin/mv", "restored-engine", ".bolt-desktop")
        require(install(old, PREVIOUS, "rollback") == identity, "Rollback replaced the guest")
        require(all(digest(package / name) == value for name, value in previous.items()),
                "Rollback did not restore the old engine")
        start()
        require(docker("image", "inspect", "--format", "{{.Id}}", IMAGE) == image_id,
                "Rollback changed the digest-pinned image")
        docker("start", "db")
        check(cid, ["before"], f"{PREVIOUS} rollback from separate backup")
        sql("INSERT INTO proof VALUES(2,'rollback')")
        check(cid, ["before", "rollback"], "restored database accepts writes")
        stop()

        # Reopen the preserved candidate with the candidate itself. A write
        # through the previous release must not have reached its data.
        guest("/bin/mv", ".local/share/bolt", "after-rollback")
        guest("/bin/mv", "after-upgrade", ".local/share/bolt")
        guest("/bin/mv", ".bolt-desktop", "rollback-engine")
        guest("/bin/mv", "after-engine", ".bolt-desktop")
        require(install(candidate, version, "reopen") == identity, "Reopening replaced the guest")
        start()
        docker("start", "db")
        check(cid, ["before", "after"], "upgraded database intact after rollback")
        stop()
    finally:
        if tool.is_file():
            run(tool, "stop")
        uninstaller = package / "unins000.exe"
        if uninstaller.is_file():
            run(uninstaller, *SILENT)
            for _ in range(60):
                if not uninstaller.exists():
                    break
                time.sleep(0.5)
            require(not uninstaller.exists() and not tool.exists(), "Uninstall failed")


def main():
    if (sys.platform != "win32" or os.getenv("GITHUB_ACTIONS") != "true"
            or os.getenv("RUNNER_ENVIRONMENT") != "github-hosted" or os.getenv("RUNNER_ARCH") != "X64"):
        raise SystemExit("Requires a GitHub-hosted Windows x64 runner.")
    runtime = Path(os.environ["LOCALAPPDATA"]) / "Bolt/Runtime"
    require(not runtime.exists(), "Expected a fresh runner with no Bolt guest")
    with tempfile.TemporaryDirectory(dir=os.environ["RUNNER_TEMP"]) as directory:
        work = Path(directory)
        (work / "docker").mkdir()
        for key in ("DOCKER_HOST", "DOCKER_CONTEXT", "DOCKER_TLS_VERIFY", "DOCKER_CERT_PATH"):
            os.environ.pop(key, None)
        os.environ.update(DOCKER_CONFIG=str(work / "docker"), QT_QPA_PLATFORM="offscreen")
        # Bound WSL resources on the disposable runner as in live_wsl.ps1.
        (Path.home() / ".wslconfig").write_text("[wsl2]\nprocessors=2\nmemory=4GB\nswap=0\n", encoding="ascii")
        exercise(work, runtime)


if __name__ == "__main__":
    main()
