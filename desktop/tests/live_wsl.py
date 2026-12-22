"""Hosted Windows acceptance. The real packaged app provisions its own WSL guest."""
import faulthandler
import hashlib
import json
import os
from pathlib import Path
import struct
import subprocess
import sys
import tempfile
import threading
import time
import tomllib
from unittest.mock import patch
import zipfile

DESKTOP = Path(__file__).resolve().parents[1]


def workspace(package: Path, name: str):
    sys.path.insert(0, str(DESKTOP))
    import app
    import engine
    from live_containers import check_containers

    gui = app.application()
    errors = []

    def dialog(parent, title, body, confirm=""):
        errors.append(f"{title} {body}")
        return False

    def settle():
        deadline = time.monotonic() + 120
        gui.processEvents()
        while window.task and time.monotonic() < deadline:
            gui.processEvents()
            time.sleep(0.01)
        if window.task or errors:
            raise RuntimeError("\n".join(errors) or f"Desktop timed out during {window.progress}")

    # Exercise the same default selection as a bundled app. Do not inject a
    # distro, create an account, install packages or replace the runtime bridge.
    with patch.object(engine, "APP_DIR", package), patch.object(engine, "BUNDLED", package / "engine/bolt"), \
            patch.object(sys, "frozen", True, create=True), patch.object(app, "dialog", dialog):
        print("Connecting the desktop to the installed guest", flush=True)
        window = app.Window()
        window.show()
        settle()
        if window.pages.currentIndex() != app.CONTAINERS:
            raise RuntimeError(f"Unexpected first page. {window.connection_info.text()}")
        client = window.engine
        if not client or name not in client.prefix:
            raise RuntimeError(f"Did not reconnect to the first launch guest. {window.connection_info.text()}")
        if window.images != {"alpine:demo": "sha256:" + engine.ALPINE["x86_64"]}:
            raise RuntimeError(f"Unexpected starter image: {window.images}")
        runner = engine.Runner()
        uid = runner.run([*client.prefix, "/usr/bin/id", "-u"]).checked().strip()
        if uid != "1000":
            raise RuntimeError(f"Expected a regular Linux account, got UID {uid}.")
        # Verify real DrvFS access for future upgrades and user image imports.
        archive = engine.mapped_path(runner, client.prefix, package / "engine/alpine.tar.gz")
        digest = runner.run([*client.prefix, "/usr/bin/sha256sum", archive]).checked().split()[0]
        if digest != engine.ALPINE["x86_64"]:
            raise RuntimeError("The mapped package path did not match the running image.")
        for index, (output, code) in enumerate([
            ("Hello from Bolt!", 0), ("Temporary data", 0),
            ("Clean filesystem confirmed", 0), ("Example error", 37),
        ]):
            print(f"Running desktop example {index}", flush=True)
            window.example(index)
            window.run_button.click()
            settle()
            text = window.output.toPlainText()
            if len(window.history) != index + 1 or window.history[0][5] != f"Exit {code}" or output not in text:
                raise RuntimeError(f"Starter {index} failed. {window.outcome.text()} {text}")
        check_containers(gui, window)
        window.dirty = False
        window.close()
        return client


def check_api_snapshot(client, identity):
    """The installed guest CLI must see the same container as the Windows pipe."""
    import api_containers as api
    import engine

    if not client or not client.managed_wsl:
        raise RuntimeError("Expected the managed desktop runtime.")
    runner = engine.Runner()
    rows = [entry for entry in api.snapshot(client, runner) if entry.name == "pipe"]
    if len(rows) != 1 or rows[0].id != identity or rows[0].state != "running":
        raise RuntimeError("Desktop and the Docker CLI disagree about the running container.")
    if api.status_snapshot(client, runner, identity).split()[:2] != ["State", "running"]:
        raise RuntimeError("Desktop could not inspect the running container.")
    if api.log_snapshot(client, runner, identity) != ("started\n", False):
        raise RuntimeError("Desktop could not read the expected container log.")
    print("Managed WSL desktop list, status and logs matched the Windows pipe.", flush=True)


def other_distribution(folder: Path):
    """Reach the engine from a second, unrelated WSL distribution."""
    name = f"Bolt-test-{os.getpid()}"
    with tempfile.TemporaryDirectory(prefix="Bolt other ") as disk:
        subprocess.run(["wsl.exe", "--import", name, disk, folder / "alpine.tar.gz", "--version", "2"],
                       check=True, timeout=120)
        try:
            # One client of the relay protocol that asks for the engine's ping.
            request = b"GET /_ping HTTP/1.1\r\nHost: bolt\r\nConnection: close\r\n\r\n"
            frame = lambda kind, body=b"": struct.pack(">IB", 1, kind) + len(body).to_bytes(3, "big") + body
            script = ("cp \"$(wslpath \"$1\")\" /tmp/bolt && chmod 755 /tmp/bolt && ls -ln /mnt/wsl/bolt >&2 && "
                      "exec /tmp/bolt relay /mnt/wsl/bolt/docker.sock")
            client = subprocess.Popen(["wsl.exe", "--distribution", name, "--user", "root", "--exec", "/bin/sh",
                                       "-c", script, "sh", folder / "bolt"],
                                      stdin=subprocess.PIPE, stdout=subprocess.PIPE)
            watchdog = threading.Timer(60, client.kill)
            watchdog.start()
            client.stdin.write(frame(1) + frame(2, request) + frame(3))
            client.stdin.flush()
            answer = b""
            while b"\r\n\r\nOK" not in answer:
                block = client.stdout.read1(4096)
                if not block:
                    raise RuntimeError(f"No answer in a second WSL distribution: {answer!r}")
                answer += block
            client.stdin.close()
            client.wait(30)
            watchdog.cancel()
        finally:
            subprocess.run(["wsl.exe", "--unregister", name], check=True, timeout=60)
    print("A second WSL distribution reached the engine.", flush=True)


def docker_endpoint(tool: Path, *, recovered=False, client=None):
    """Use the engine through its named pipe with the real Docker CLI."""
    def engine(*args):
        return subprocess.run([tool, *args], check=True, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                              text=True, timeout=150).stdout

    log = Path(os.environ["LOCALAPPDATA"]) / "Bolt/Runtime/engine.log"
    with tempfile.TemporaryDirectory(prefix="Bolt docker ") as config:
        env = {k: v for k, v in os.environ.items() if k not in ("DOCKER_HOST", "DOCKER_CONTEXT")}
        env["DOCKER_CONFIG"] = config
        os.environ.update(DOCKER_CONFIG=config)

        def docker(*args, context="bolt", **options):
            return subprocess.run(["docker", "--context", context, *args], env=env, stdout=subprocess.PIPE,
                                  stderr=subprocess.PIPE, timeout=60, **options)

        def expect(wanted, *args, **options):
            result = docker(*args, **options)
            if result.returncode or result.stdout.strip() != wanted:
                raise RuntimeError(f"docker {args}: {result.returncode} {result.stdout[:300]} {result.stderr[:600]}"
                                   f"\nEngine log:\n{log.read_text()[-3000:]}")

        if json.loads(engine("status", "--json")) != {"state": "stopped"}:
            raise RuntimeError("The engine ran before anybody started it.")
        start = time.monotonic()
        engine("start")
        print(f"Docker endpoint ready after {time.monotonic() - start:.2f} s", flush=True)
        engine("start")
        engine("context", "create")
        current = subprocess.run(["docker", "context", "show"], env=env, check=True, stdout=subprocess.PIPE)
        if current.stdout.strip() != b"default":
            raise RuntimeError("Creating the context selected it.")
        run = ["run", "--rm", "--pull", "never", "--network", "none"]
        mounted = [*run, "-v", "upgrade-check:/state", "alpine:demo"]
        if recovered:
            expect(b"retained", *mounted, "cat", "/state/marker")
            expect(b"upgrade-check", "volume", "rm", "upgrade-check")
            engine("context", "rm")
            engine("stop")
            print("Recovered the original volume through the reinstalled endpoint.", flush=True)
            return
        expect(b"x86_64", *run, "alpine:demo", "uname", "-m")
        print(log.read_text(), flush=True)
        expect(b"1234", *run, "--user", "1234", "alpine:demo", "id", "-u")
        # 150 MB fit into the first limit and not into the second.
        big = ["alpine:demo", "sh", "-c", "head -c 150000000 /dev/zero | tail | wc -c"]
        expect(b"150000000", *run, "--memory", "400m", *big)
        if docker(*run, "--memory", "64m", *big).stdout.strip() == b"150000000":
            raise RuntimeError("The memory limit had no effect.")
        if docker(*run, "alpine:demo", "sh", "-c", "exit 37").returncode != 37:
            raise RuntimeError("The pipe lost the exit code.")
        # The container answers only after the end of its input has arrived.
        data = os.urandom(3_000_000)
        expect(hashlib.sha256(data).hexdigest().encode() + b"  -", *run, "-i", "alpine:demo", "sha256sum", input=data)
        created = docker("run", "-d", "--pull", "never", "--network", "none", "--name", "pipe",
                         "alpine:demo", "sh", "-c", "echo started; exec sleep 300", check=True)
        expect(b"inside", "exec", "pipe", "echo", "inside")
        # Open streams must not hold up other calls.
        followers = [subprocess.Popen(["docker", "--context", "bolt", "logs", "-f", "pipe"], env=env,
                                      stdout=subprocess.DEVNULL) for _ in range(12)]
        time.sleep(2)
        expect(b"pipe", "ps", "--format", "{{.Names}}")
        for follower in followers:
            follower.kill()
            follower.wait(10)
        from live_containers import check_api_actions
        identity = created.stdout.strip().decode("ascii")
        check_api_snapshot(client, identity)
        check_api_actions(client, identity, lambda: json.loads(docker("inspect", identity, check=True).stdout)[0])
        expect(b"pipe", "rm", "-f", "pipe")
        other_distribution(tool.parent / "engine")
        state = json.loads(engine("status", "--json"))
        if state["state"] != "running" or state["connections"] > 2:
            raise RuntimeError(f"Connections were left behind: {state}")
        expect(b"upgrade-check", "volume", "create", "upgrade-check")
        expect(b"", *mounted, "sh", "-ec", "echo retained > /state/marker")
        engine("restart")
        if state["pid"] == json.loads(engine("status", "--json"))["pid"]:
            raise RuntimeError("Restart did not replace the named pipe server.")
        expect(b"retained", *mounted, "cat", "/state/marker")
        engine("context", "rm")
        engine("stop")
        if json.loads(engine("status", "--json")) != {"state": "stopped"}:
            raise RuntimeError("The engine did not stop.")
        os.environ.pop("DOCKER_CONFIG")
    print("Docker CLI passed through the named pipe.", flush=True)


def main():
    if (sys.platform != "win32" or os.getenv("GITHUB_ACTIONS") != "true"
            or os.getenv("RUNNER_ENVIRONMENT") != "github-hosted" or os.getenv("RUNNER_ARCH") != "X64"):
        raise SystemExit("Requires a GitHub-hosted Windows x64 runner.")
    package = Path(sys.argv[1]).resolve(strict=True)
    with zipfile.ZipFile(DESKTOP.parent / "target/desktop/Bolt-windows-x86_64.zip") as archive:
        for item in ("Bolt.exe", "bolt-mcp.exe", "MCP-NOTICES.txt", "remote.md", "bolt-engine.exe", "bolt-idmap", "engine/bolt", "engine/alpine.tar.gz", "engine/SHA256SUMS"):
            if (package / item).read_bytes() != archive.read("Bolt/" + item):
                raise RuntimeError(f"Installer changed the package contents at {item}.")
    runtime = Path(os.environ["LOCALAPPDATA"]) / "Bolt/Runtime"
    record = runtime / "runtime.json"
    recovered = sys.argv[2:] == ["--verify-reinstall"]
    if not recovered and (record.exists() or (runtime / "distro").exists()):
        raise SystemExit("The live test requires a clean, disposable runner.")
    with tempfile.TemporaryDirectory(prefix="Bolt check ") as work:
        report = Path(work) / "result.txt"
        print("Checking the installed executable and WSL guest", flush=True)
        first = subprocess.run([package / "Bolt.exe", "--check-install", report],
                               stdin=subprocess.DEVNULL, timeout=150)
        status = report.read_text(encoding="utf-8").strip() if report.is_file() else ""
        print(f"Installed app exited with {first.returncode}. {status}", flush=True)
        with (DESKTOP.parent / "Cargo.toml").open("rb") as cargo:
            version = tomllib.load(cargo)["package"]["version"]
        if first.returncode or status != f"bolt {version}\nalpine:demo OK":
            raise RuntimeError("The actual installed application could not initialize WSL 2 and run a job.")
    if recovered:
        docker_endpoint(package / "bolt-engine.exe", recovered=True)
        return
    subprocess.run([sys.executable, DESKTOP.parent / "mcp/smoke.py", package / "bolt-mcp.exe", "--lifecycle"],
                   check=True, timeout=90)
    before = json.loads(record.read_text(encoding="ascii"))
    if before["ready"] is not True:
        raise RuntimeError("The first launch did not finish setup.")
    faulthandler.dump_traceback_later(90, repeat=True)
    try:
        client = workspace(package, before["name"])
    finally:
        faulthandler.cancel_dump_traceback_later()
    docker_endpoint(package / "bolt-engine.exe", client=client)
    if json.loads(record.read_text(encoding="ascii")) != before:
        raise RuntimeError("Reconnecting replaced the managed guest.")
    # Only on the freshly provisioned disposable guest. Leave a stale engine
    # and a completed import whose client never marked it ready. The next
    # installed app must repair both without losing the data or re-importing.
    subprocess.run(["wsl.exe", "--distribution", before["name"], "--user", "bolt", "--cd", "/home/bolt",
                    "--exec", "/bin/sh", "-ec",
                    "cd .bolt-desktop && cp /bin/busybox stale && mv -f stale bolt"],
                   check=True, timeout=30)
    record.write_text(json.dumps(dict(before, ready=False)), encoding="ascii")
    print("Verified first use, offline starter, reconnect and all four Windows examples.", flush=True)


if __name__ == "__main__":
    main()
