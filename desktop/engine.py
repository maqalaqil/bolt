"""Local Bolt commands. The only user-supplied shell text runs inside a job."""
from __future__ import annotations

from launch_settings import LaunchSettings, policy

import hashlib
import ipaddress
import json
import os
import platform
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import time
import urllib.request
from dataclasses import dataclass
from datetime import datetime
from pathlib import Path, PureWindowsPath

MAX_SCRIPT = 16 * 1024
MAX_OUTPUT = 256 * 1024
APP_DIR = Path(sys.executable if getattr(sys, "frozen", False) else __file__).resolve().parent
BUNDLED = APP_DIR / "engine" / "bolt"
WINDOWS = sys.platform == "win32"
ALPINE = {
    "x86_64": "2d7f46af9b7e86ad64ebeba3fe9b75b62dd5b259e708afb2ab21268f627696e5",
    "aarch64": "36091efacd083c1cf5a8c837272530bff4fc72db1fbfdef559f52de0d890bca4",
}


def valid_name(value: str, *, image: bool = False) -> str:
    extra = ":" if image else ""
    if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_." + extra + r"-]{0,127}", value):
        raise ValueError("Use 1–128 letters, digits, dots, underscores or hyphens. Start with a letter or digit."
                         + (" An image tag may also contain a colon." if image else ""))
    return value


def stored_image(value: str, *, api_original: bool = False) -> str:
    """Read local references accepted by src/image/name.rs, including Docker imports."""
    invalid = "Invalid local image reference."
    # The API preserves the spelling used at create. Store and launch
    # commands still require a local name that fits a single filename.
    limit = 510 if api_original else 255
    if not isinstance(value, str) or len(value) > limit or not value.isascii():
        raise ValueError(invalid)
    if "/" not in value and "@" not in value and len(value) <= 128:
        return valid_name(value, image=True)
    tagged, at, digest = value.partition("@")
    if at and not re.fullmatch(r"sha256:[0-9a-fA-F]{64}", digest):
        raise ValueError(invalid)
    parts = tagged.split("/")
    first = parts[0]
    if len(parts) > 1 and (first == "localhost" or "." in first or ":" in first or first.lower() != first):
        registry = parts.pop(0)
        if registry.startswith("["):
            ipv6 = re.fullmatch(r"\[([0-9A-Fa-f:.]+)\](?::([0-9]+))?", registry)
            if not ipv6:
                raise ValueError(invalid)
            ipaddress.IPv6Address(ipv6[1])
            port = ipv6[2]
        else:
            host, colon, port = registry.partition(":")
            label = r"[A-Za-z0-9](?:[A-Za-z0-9-]*[A-Za-z0-9])?"
            if (colon and not port) or not all(re.fullmatch(label, part) for part in host.split(".")):
                raise ValueError(invalid)
        if port and (not port.isdecimal() or int(port) > 65535):
            raise ValueError(invalid)
    parts[-1], colon, tag = parts[-1].partition(":")
    if colon and not re.fullmatch(r"[A-Za-z0-9_][A-Za-z0-9_.-]{0,127}", tag):
        raise ValueError(invalid)
    if not all(re.fullmatch(r"[a-z0-9]+(?:(?:[.]|__?|-+)[a-z0-9]+)*", part) for part in parts):
        raise ValueError(invalid)
    if len(value) > 255:
        # Mirror image::name::canonical for the length check only. A
        # digest replaces the tag, and Docker Hub prefixes are optional.
        compact = tagged.rsplit(":", 1)[0] if at and colon else tagged
        if compact.startswith(("docker.io/", "index.docker.io/")):
            compact = compact.split("/", 1)[1]
        if compact.startswith("library/") and compact.count("/") == 1:
            compact = compact.removeprefix("library/")
        if len(compact + at + digest) > 255:
            raise ValueError(invalid)
    return value


def check_script(script: str) -> None:
    if not script.strip() or "\0" in script or len(script.encode()) > MAX_SCRIPT:
        raise ValueError("Enter a nonempty shell script up to 16 KiB without null characters.")


def images(text: str) -> dict[str, str]:
    result = {}
    for line in text.splitlines():
        fields = line.split()
        if len(fields) != 2 or not re.fullmatch(r"sha256:[a-fA-F0-9]{64}", fields[1]):
            raise ValueError("Could not read the image list. Check your Bolt installation.")
        name = stored_image(fields[0])
        if name in result:
            raise ValueError("Duplicate image tag.")
        result[name] = fields[1]
    return result


def services(text: str) -> dict[str, tuple[str, str]]:
    rows = text.splitlines()
    if not rows or rows[0] != "NAME\tPID\tSTATUS":
        raise ValueError("Could not read the service list. Update the Bolt CLI and retry.")
    found = {}
    for row in rows[1:]:
        name, pid, status = row.split("\t")
        if name in found or not status or not (pid == "-" or re.fullmatch("[1-9][0-9]*", pid)):
            raise ValueError("Unexpected service details.")
        found[valid_name(name)] = (pid, status)
    return found


def checked_id(value: str) -> str:
    if not isinstance(value, str) or not re.fullmatch(r"[0-9a-f]{32}", value):
        raise ValueError("Invalid container identity. Refresh the container list.")
    return value


@dataclass(frozen=True)
class Container:
    name: str
    pid: int | None
    status: str
    id: str | None = None
    image: str = ""
    health: str | None = None
    network: str = ""
    read_only: bool = True
    started_at: int = 0
    restarts: int = 0
    ports: tuple[str, ...] = ()
    exit_code: int | None = None
    restart_policy: str | None = None
    resources: tuple = ()

    @property
    def key(self):
        return self.id or (self.name, self.pid)

    @property
    def state(self):
        return self.status.capitalize() + (f" · {self.health}" if self.health else "")

    def inspect(self, label: str) -> str:
        fields = [("Container", self.name), ("Runtime", label), ("Status", self.state),
                  ("Linux PID", self.pid or "—")]
        if self.id:
            fields += [("ID", self.id), ("Image", self.image),
                       ("Started", datetime.fromtimestamp(self.started_at).astimezone().strftime("%Y-%m-%d %H:%M:%S %Z")),
                       ("Restarts", self.restarts), ("Network", self.network),
                       ("Root", "Read only" if self.read_only else "Temporary writes"),
                       ("Ports", "\n" + "\n".join(self.ports) if self.ports else "None")]
            if self.restart_policy is not None:
                fields.append(("Restart", self.restart_policy))
                fields.extend(self.resources)
            if self.exit_code is not None:
                fields.append(("Last exit", self.exit_code))
        return "\n".join(f"{key:<13}{value}" for key, value in fields)


def containers(text: str) -> list[Container]:
    """Only validated names and supervisor identities may be used for actions."""
    items = []
    names, ids = set(), set()
    try:
        rows = json.loads(text)
        if not isinstance(rows, list):
            raise ValueError
        for entry in rows:
            name, guard = valid_name(entry["name"]), checked_id(entry["id"])
            image = stored_image(entry["image"])
            status, pid, health = entry["status"], entry["pid"], entry["health"]
            network, read_only, ports = entry["network"], entry["read_only"], entry["ports"]
            start, restarts, code = entry["started_at"], entry["restarts"], entry["exit_code"]
            if (guard in ids or name in names or type(read_only) is not bool
                    or status not in ("pending", "starting", "running", "restarting", "stopping", "exited")
                    or network not in ("none", "loopback", "bridge", "slirp")
                    or health not in (None, "starting", "healthy", "unhealthy")
                    or (pid is not None and (type(pid) is not int or not 0 < pid < 2**31))
                    or type(start) is not int or not 0 <= start <= 32_503_680_000
                    or type(restarts) is not int or restarts < 0
                    or (code is not None and type(code) is not int)
                    or not isinstance(ports, list)
                    or any(not isinstance(p, str) or not p.isprintable() or len(p) > 128 for p in ports)):
                raise ValueError
            names.add(name)
            ids.add(guard)
            restart = entry.get("restart_policy")
            if restart is not None:
                policy(restart)
            values = tuple((title, entry[k]) for k, title in (
                ("scratch_mb", "Scratch MiB"), ("cpus", "CPU quota"), ("memory_mb", "Memory MiB"),
                ("pids_limit", "Task limit"), ("mount_count", "Mounts"), ("env_count", "Env entries"))
                if type(entry.get(k)) in (int, float) and not (read_only and k == "scratch_mb"))
            items.append(Container(name, pid, status, guard, image, health, network, read_only,
                                   start, restarts, tuple(ports), code, restart, values))
    except (TypeError, ValueError, KeyError, RecursionError):
        raise ValueError("Could not verify the container list. Check the Bolt version and refresh.") from None
    return items


def matching_lines(text: str, query: str) -> str:
    if not query:
        return text
    needle = query.casefold()
    return "\n".join(line for line in text.splitlines() if needle in line.casefold())


@dataclass(frozen=True)
class Result:
    code: int
    text: str
    cancelled: bool = False
    timed_out: bool = False

    def checked(self) -> str:
        if self.cancelled:
            raise RuntimeError("Request cancelled.")
        if self.timed_out:
            raise RuntimeError("The engine took too long to respond.")
        if self.code:
            raise RuntimeError(self.text.strip()[:800] or f"Bolt exited with status {self.code}.")
        return self.text


class Runner:
    """One operation at a time. Drain even discarded output to protect writers."""

    def __init__(self):
        self._lock = threading.Lock()
        self._process = None
        self._cancel = threading.Event()

    def cancel(self):
        self._cancel.set()
        with self._lock:
            if self._process is not None:
                self._kill(self._process)

    @property
    def cancelled(self):
        return self._cancel.is_set()

    @staticmethod
    def _kill(process):
        if process.poll() is not None:
            return
        try:
            if WINDOWS:
                process.kill()
            else:
                os.killpg(process.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass

    def run(self, argv: list[str], seconds: float = 15) -> Result:
        env = child_environment(argv[0])
        with self._lock:
            if self._cancel.is_set():
                return Result(-1, "", cancelled=True)
            if self._process is not None:
                raise RuntimeError("Another command is running.")
            process = subprocess.Popen(
                argv, env=env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                start_new_session=not WINDOWS, creationflags=subprocess.CREATE_NO_WINDOW if WINDOWS else 0,
            )
            self._process = process
        data = bytearray()

        def drain():
            with process.stdout as output:
                while chunk := output.read1(16384):
                    if len(data) <= MAX_OUTPUT:
                        data.extend(chunk[:MAX_OUTPUT + 1 - len(data)])

        reader = threading.Thread(target=drain, daemon=True)
        reader.start()
        expired = False
        try:
            try:
                process.wait(timeout=seconds)
            except subprocess.TimeoutExpired:
                expired = True
                self._kill(process)
                process.wait()
            reader.join(timeout=1)
        finally:
            with self._lock:
                self._process = None
        # WSL's own diagnostics may be UTF-16. Linux command output is UTF-8.
        raw = bytes(data[:MAX_OUTPUT])
        encoding = "utf-16-le" if WINDOWS and raw[1:16:2].count(0) >= 4 else "utf-8"
        text = raw.decode(encoding, errors="replace").lstrip("\ufeff")
        if len(data) > MAX_OUTPUT:
            text += "\n… Output capped at 256 KiB."
        return Result(process.returncode, text, self._cancel.is_set(), expired)


def child_environment(program: str) -> dict[str, str]:
    env = os.environ.copy()
    if WINDOWS and Path(program).name.casefold() == "wsl.exe":
        # WSL diagnostics default to UTF-16 and startup warnings on stderr can
        # corrupt machine-readable UTF-8 output. Only configure this client.
        env.update(WSL_UTF8="1", WSL_DISABLE_WARNINGS="1")
    elif getattr(sys, "frozen", False) and not WINDOWS:
        # Undo PyInstaller's library search path before launching host tools.
        if "LD_LIBRARY_PATH_ORIG" in env:
            env["LD_LIBRARY_PATH"] = env["LD_LIBRARY_PATH_ORIG"]
        else:
            env.pop("LD_LIBRARY_PATH", None)
    return env


def executable(candidate: Path) -> bool:
    return candidate.is_absolute() and candidate.is_file() and os.access(candidate, os.X_OK)


def local_cli(override: str = "", bundled: Path = BUNDLED) -> Path:
    if override:
        if not executable(Path(override)):
            raise ValueError("Choose an executable Bolt CLI using an absolute path.")
        return Path(override)
    candidates = [Path.home() / ".local/bin/bolt", Path("/usr/local/bin/bolt"), Path("/usr/bin/bolt")]
    path = shutil.which("bolt")
    if path:
        candidates.append(Path(path))
    for candidate in [bundled, *candidates]:
        if executable(candidate):
            return candidate
    raise RuntimeError("Install the Linux Bolt CLI or choose its location in Runtime.")


def wsl_prefix(distro: str) -> list[str]:
    if distro and not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_. -]{0,127}", distro):
        raise ValueError("Check the WSL distribution name with wsl --list --verbose.")
    system = Path(os.environ.get("SystemRoot", r"C:\Windows")) / "System32" / "wsl.exe"
    return [str(system)] + (["--distribution", distro] if distro else []) + ["--cd", "~", "--exec"]


def mapped_path(run: Runner, prefix: tuple[str, ...], path: Path) -> str:
    if not prefix:
        return str(path)
    # WSL injects /bin/wslpath. Alpine keeps /bin separate from /usr/bin.
    # The private guest uses WSL's default /mnt/<drive> automount root. Fall
    # back only for absolute local drive paths there, never in a custom distro.
    managed = "--user" in prefix
    tool = "/bin/wslpath" if managed else "/usr/bin/wslpath"
    response = run.run([*prefix, tool, "-a", "-u", str(path)])
    if managed and response.code and not response.timed_out and not response.cancelled:
        source = PureWindowsPath(path)
        if (source.is_absolute() and re.fullmatch(r"[a-zA-Z]:", source.drive)
                and ".." not in source.parts and len(source.parts) > 1):
            result = "/mnt/" + source.drive[0].lower() + "/" + "/".join(source.parts[1:])
        else:
            response.checked()
    else:
        result = response.checked().rstrip("\r\n")
    if not result.startswith("/") or "\n" in result or "\r" in result:
        raise RuntimeError("WSL could not open this path. Try a local drive mounted inside WSL.")
    return result


@dataclass(frozen=True)
class Engine:
    cli: str
    prefix: tuple[str, ...] = ()
    label: str = "Local Linux"
    arch: str = "x86_64"
    managed_wsl: bool = False

    def arguments(self, *args: str, timeout: int = 60) -> list[str]:
        # A guest-side deadline still applies if a Windows client disconnects.
        return [*self.prefix, "/usr/bin/timeout", "-k", "2s", f"{timeout}s", self.cli, *args]

    def image_command(self, run: Runner, image: str, digest: str) -> tuple[str, ...]:
        """Preview the engine's argument vector, never a host shell command."""
        stored_image(image)
        # An inspect of a pending tag can materialize a lazy pull. Only ask
        # about a tag still present in the current local image listing.
        if self.load_images(run).get(image) != digest:
            raise RuntimeError("The image changed. Refresh Images and try again.")
        text = run.run(self.arguments("image", "inspect", image)).checked()
        try:
            details = json.loads(text)
            if details["Id"] != digest or details["RepoTags"] != [image]:
                raise RuntimeError("The image changed. Refresh Images and try again.")
            config = details["Config"]
            parts = (config["Entrypoint"], config["Cmd"])
            if any(not isinstance(part, list) or len(part) > 4096 or
                   any(not isinstance(arg, str) or "\0" in arg for arg in part) for part in parts):
                raise ValueError
            argv = tuple(parts[0] + parts[1])
            if argv and not argv[0]:
                raise ValueError
            return argv
        except (TypeError, KeyError, ValueError, RecursionError):
            raise ValueError("Could not read the image command. Check the image and refresh.") from None

    def job(self, image: str, script: str | None, read_only: bool, name: str | None = None,
            settings: LaunchSettings | None = None) -> list[str]:
        stored_image(image)
        mode = ["--rm"] if name is None else ["-d", "--name", valid_name(name)]
        if "/" in image or "@" in image or len(image) > 128:
            # The picker only offers local images. A removed reference must
            # never become a registry request between preview and launch.
            mode += ["--pull", "never"]
        if settings is not None and name is None:
            raise ValueError("Container settings require a detached job.")
        args = self.arguments("run", *mode, *(settings or LaunchSettings()).arguments(read_only))
        if script is None:
            if name is None:
                raise ValueError("Choose a container name to run the image command.")
            return [*args, image]
        check_script(script)
        return [*args, "--entrypoint", "/bin/sh", image, "-ec", script]

    def update_restart(self, target: Container, value: str) -> list[str]:
        if not target.id or target.status != "running" or target.restart_policy is None:
            raise ValueError("Refresh and select a running container with policy support.")
        return self.arguments("update", "--id", checked_id(target.id), "--restart", policy(value),
                              valid_name(target.name))

    def service(self, action: str, name: str, guard: str | None = None) -> list[str]:
        if action not in ("logs", "stop"):
            raise ValueError("Unknown service action.")
        if guard is None:
            raise ValueError("Update Bolt for identity-checked container controls.")
        return self.arguments(action, "--id", checked_id(guard), valid_name(name))

    def list_containers(self, run: Runner) -> list[Container]:
        result = run.run(self.arguments("ps", "--json"))
        legacy_errors = {"bolt: usage: bolt ps", "bolt: unknown or pending service"}
        if (result.code and not result.cancelled and not result.timed_out
                and result.text.strip() in legacy_errors):
            # Older clients and supervisors only expose name-based snapshots.
            legacy = services(run.run(self.arguments("ps")).checked())
            return [Container(name, None if pid == "-" else int(pid), state)
                    for name, (pid, state) in legacy.items()]
        return containers(result.checked())

    def load_images(self, run: Runner):
        return images(run.run(self.arguments("images")).checked())

    def import_image(self, run: Runner, path: Path, tag: str):
        valid_name(tag, image=True)
        if not path.is_absolute() or not path.is_file():
            raise ValueError("Choose a local root filesystem archive.")
        if tag in self.load_images(run):
            raise ValueError("That tag already exists. Choose a new tag.")
        archive = mapped_path(run, self.prefix, path)
        run.run(self.arguments("import", tag, archive, timeout=180), 185).checked()
        return self.load_images(run)

    def starter(self, run: Runner):
        """Explicit opt-in only. Verify a fixed upstream artifact before import."""
        if self.arch not in ALPINE:
            raise ValueError("The Alpine starter supports x86_64 and aarch64.")
        url = alpine_url(self.arch)
        with tempfile.TemporaryDirectory(prefix="bolt-image-") as work:
            path = Path(work) / "alpine.tar.gz"
            digest = hashlib.sha256()
            deadline = time.monotonic() + 120
            with urllib.request.urlopen(url, timeout=15) as response, path.open("xb") as output:
                if not response.geturl().startswith("https://"):
                    raise RuntimeError("Alpine download requires HTTPS.")
                while chunk := response.read(64 * 1024):
                    if run.cancelled:
                        raise RuntimeError("Download cancelled.")
                    if time.monotonic() > deadline or output.tell() + len(chunk) > 16 * 1024 * 1024:
                        raise RuntimeError("Alpine download exceeded the time or size limit.")
                    digest.update(chunk)
                    output.write(chunk)
            if digest.hexdigest() != ALPINE[self.arch]:
                raise RuntimeError("Alpine checksum mismatch. The downloaded file was discarded.")
            return self.import_image(run, path, "alpine:demo")


# No desktop input is interpolated into the fixed WSL discovery script.
PROBE = r'''set -eu
test "$(id -u)" != 0 || { echo "Choose a non-root WSL user."; exit 1; }
test -x /usr/bin/timeout || { echo "Install GNU coreutils in this distribution."; exit 1; }
printf '%s\n' "$WSL_DISTRO_NAME" "$(uname -r)" "$(uname -m)"
for engine in "$HOME/.local/bin/bolt" /usr/local/bin/bolt /usr/bin/bolt; do
    if test -x "$engine" && test -f "$engine"; then printf '%s\n' "$engine"; break; fi
done'''


def alpine_url(arch: str) -> str:
    return (f"https://dl-cdn.alpinelinux.org/alpine/v3.22/releases/{arch}/"
            f"alpine-minirootfs-3.22.8-{arch}.tar.gz")


def bundle_checksums(folder: Path, arch: str) -> bytes:
    with (folder / "bolt").open("rb") as binary:
        digest = hashlib.file_digest(binary, "sha256").hexdigest()
    return f"{digest}  bolt\n{ALPINE[arch]}  alpine.tar.gz\n".encode("ascii")


def verified_starter(binary: Path, arch: str) -> Path:
    folder = binary.parent
    image = folder / "alpine.tar.gz"
    if arch not in ALPINE or not executable(binary) or not (folder / "SHA256SUMS").is_file() or not image.is_file():
        raise RuntimeError("The bundled Linux runtime is incomplete. Reinstall the full Bolt package.")
    with image.open("rb") as stream:
        if ((folder / "SHA256SUMS").read_bytes() != bundle_checksums(folder, arch)
                or hashlib.file_digest(stream, "sha256").hexdigest() != ALPINE[arch]):
            raise RuntimeError("The bundled Linux engine or starter failed verification. Reinstall Bolt.")
    return image


def connect(run: Runner, target: str = "", use_bundled: bool = False, *, managed: bool | None = None):
    if managed is None:
        managed = getattr(sys, "frozen", False) and not target.strip() and not use_bundled
    starter = None
    if WINDOWS:
        if managed:
            import windows_runtime
            return windows_runtime.connect(run, APP_DIR)
        prefix = tuple(wsl_prefix(target.strip()))
        if not Path(prefix[0]).is_file():
            raise RuntimeError("Install WSL 2 and a Linux distribution, then connect again.")
        details = run.run([*prefix, "/bin/sh", "-c", PROBE], 30).checked().splitlines()
        if len(details) not in (3, 4) or not details[0] or "wsl2" not in details[1].lower():
            raise RuntimeError("Select a WSL 2 distribution with a standard WSL 2 kernel.")
        # Pin the selected distribution even if Windows changes its default.
        prefix = tuple(wsl_prefix(details[0]))
        if use_bundled:
            if details[2] != "x86_64" or not BUNDLED.is_file():
                raise RuntimeError("The bundled engine needs an x86_64 distribution and the full package.")
            cli = mapped_path(run, prefix, BUNDLED)
        elif len(details) == 4 and details[3].startswith("/"):
            cli = details[3]
        else:
            raise RuntimeError("Install Bolt in ~/.local/bin inside WSL, or select Use bundled engine.")
        engine = Engine(cli, prefix, f"WSL · {details[0]}", details[2])
    elif sys.platform.startswith("linux"):
        if os.geteuid() == 0:
            raise RuntimeError("Run Bolt as a regular Linux user.")
        if not executable(Path("/usr/bin/timeout")):
            raise RuntimeError("Install GNU coreutils for /usr/bin/timeout.")
        cli = BUNDLED if managed else local_cli(target, BUNDLED)
        if managed:
            starter = verified_starter(cli, platform.machine())
        engine = Engine(str(cli), label="Bolt Linux" if cli == BUNDLED else "Local Linux",
                        arch=platform.machine())
    else:
        raise RuntimeError("Use the native Bolt app on macOS, or run this client on Linux or Windows.")
    version = run.run(engine.arguments("--version")).checked().strip()
    if not re.fullmatch(r"bolt [0-9][0-9A-Za-z._+-]*", version):
        raise RuntimeError("This executable did not report a Bolt version.")
    items = engine.load_images(run)
    if starter is not None and "alpine:demo" not in items:
        run.run(engine.arguments("import", "--if-absent", "alpine:demo", str(starter), timeout=180), 185).checked()
        items = engine.load_images(run)
    return engine, version, items
