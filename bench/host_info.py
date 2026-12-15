"""Record the Linux settings relevant to fresh offline network namespaces."""
import os
import platform
from pathlib import Path


TUNNEL_KEY = "fb_tunnels_only_for_init_net"


def tunnel_policy(host):
    """Show the recorded kernel policy, independent of which drivers are loaded."""
    if TUNNEL_KEY not in host:
        return ""
    value = host[TUNNEL_KEY]
    if value is None:
        return "Fallback tunnel setting unavailable"
    if type(value) is not int or value not in (0, 1, 2):
        raise ValueError("invalid fallback tunnel setting")
    scope = ("every network namespace", "initial network namespace only", "disabled")[value]
    return f"Fallback tunnels · {scope} ({value})"


def host_info(sysctls=Path("/proc/sys")):
    host = {"kernel": platform.release(), "arch": platform.machine(),
            "cpus": os.cpu_count(), "python": platform.python_version()}
    # Read only this public integer. A VM's full command line can contain secrets.
    try:
        setting = (sysctls / "net" / "core" / TUNNEL_KEY).read_text(encoding="ascii").strip()
    except (OSError, UnicodeError):
        setting = None
    host[TUNNEL_KEY] = int(setting) if setting in ("0", "1", "2") else None
    return host
