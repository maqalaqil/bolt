"""Convert the launch form to individual Bolt arguments, never host shell text."""
from dataclasses import dataclass
import re

POLICIES = ("no", "on-failure", "always", "unless-stopped")
NETWORKS = ("none", "loopback", "bridge", "slirp")


def policy(value):
    if value not in POLICIES and not (re.fullmatch(r"on-failure:[1-9][0-9]{0,9}", value)
                                     and int(value.split(":")[1]) <= 4294967295):
        raise ValueError("Choose a restart policy or enter on-failure:N with a positive retry limit.")
    return value


@dataclass
class LaunchSettings:
    restart: str = "no"
    network: str = "none"
    ports: str = ""
    env: str = ""
    mounts: str = ""
    user: str = ""
    hostname: str = ""
    cwd: str = ""
    scratch: str = ""
    memory: str = ""
    cpus: str = ""
    pids: str = ""
    health: str = ""
    interval: str = ""
    retries: str = ""
    no_new_privileges: bool = False

    def arguments(self, read_only):
        if self.network not in NETWORKS:
            raise ValueError("Choose a supported network.")
        if any(isinstance(s, str) and "\0" in s for s in vars(self).values()):
            raise ValueError("Settings cannot contain a null character.")
        args = ["--network", self.network]
        if read_only:
            args.append("--read-only")
        if policy(self.restart) != "no":
            args.extend(["--restart", self.restart])
        if self.user and not re.fullmatch(r"[a-zA-Z0-9_.-]+(?::[a-zA-Z0-9_.-]+)?", self.user):
            raise ValueError("Enter a user or user:group from the image.")
        if self.hostname and not re.fullmatch(r"[a-zA-Z0-9][a-zA-Z0-9.-]{0,63}", self.hostname):
            raise ValueError("Use a hostname of up to 64 letters, digits, dots or hyphens.")
        if self.cwd and not self.cwd.startswith("/"):
            raise ValueError("Working directory must start with /.")
        for flag, value in (("--hostname", self.hostname), ("--user", self.user), ("--workdir", self.cwd)):
            if value:
                args.extend([flag, value])
        keys = set()
        for entry in self.env.splitlines():
            if not entry.strip():
                continue
            name, sep, _ = entry.partition("=")
            if not sep or not re.fullmatch("[A-Za-z_][A-Za-z_0-9]*", name) or name in keys:
                raise ValueError("Use one unique NAME=value per line in Environment.")
            keys.add(name)
            args.extend(["--env", entry])
        for item in self.mounts.splitlines():
            if not item.strip():
                continue
            parts = item.split(":")
            if (len(parts) not in (2, 3) or (len(parts) == 3 and parts[2] not in ("ro", "rw"))
                    or not (parts[0].startswith("/") or re.fullmatch(r"[a-zA-Z0-9][a-zA-Z0-9_.-]{0,127}", parts[0]))
                    or not parts[1].startswith("/") or any(
                        path.split("/")[1] in ("proc", "sys", "dev") or
                        any(piece in ("", ".", "..") for piece in path.split("/")[1:])
                        for path in parts[:2] if path.startswith("/"))):
                raise ValueError("Use one volume:/path or /linux/folder:/path per line, optionally ending in :ro.")
            args.extend(["--volume", item])
        for entry in self.ports.splitlines():
            if not entry.strip():
                continue
            parts = entry.strip().split(":")
            if self.network == "none":
                raise ValueError("Select Loopback or another network to publish ports.")
            if len(parts) > 2 or any(not re.fullmatch("[0-9]{1,5}", s) or not 1 <= int(s) <= 65535 for s in parts):
                raise ValueError("Use container port or host:container, one TCP mapping per line.")
            args.extend(["--publish", entry.strip()])
        if self.cpus:
            if not re.fullmatch(r"[0-9]+(?:\.[0-9]+)?", self.cpus) or not 0.01 <= float(self.cpus) <= 100000:
                raise ValueError("CPU limit must be between 0.01 and 100000.")
            args.extend(["--cpus", self.cpus])
        if self.health:
            args.extend(["--health-cmd", self.health])
        elif self.interval or self.retries:
            raise ValueError("Enter a health command before setting its interval or retries.")
        numbers = [("memory-mb", self.memory, 2**43-1), ("pids-limit", self.pids, 2**31-1),
                   ("health-interval", self.interval, 86400), ("health-retries", self.retries, 255)]
        if not read_only:
            numbers.append(("scratch-mb", self.scratch, 65536))
        for name, value, maximum in numbers:
            if value:
                if not re.fullmatch("[0-9]{1,13}", value) or not 1 <= int(value) <= maximum:
                    raise ValueError(f"Enter a whole number from 1 to {maximum} for {name}.")
                args.extend(["--"+name, value + ("s" if name == "health-interval" else "")])
        if self.no_new_privileges:
            args.extend(["--security-opt", "no-new-privileges"])
        if sum(len(v.encode())+1 for v in args) > 12000:
            raise ValueError("Reduce the combined settings to 12 KB or less.")
        return args
