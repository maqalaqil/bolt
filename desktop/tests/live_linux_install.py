"""Real frozen X11 application, invoked only by check_linux_install.sh in a fresh home."""
import json
import os
from pathlib import Path
import subprocess
import time


def main():
    home = Path.home()
    if os.geteuid() == 0 or (home / ".local").exists() or not os.environ.get("DISPLAY"):
        raise SystemExit("Expected an empty non-root home inside Xvfb.")
    # A user PATH candidate must never shadow the installed engine by default.
    shadow = home / ".local/bin/bolt"
    shadow.parent.mkdir(parents=True)
    shadow.write_text('#!/bin/sh\ntouch "$HOME/shadow-called"\nexit 99\n')
    shadow.chmod(0o755)
    engine = "/usr/lib/bolt-desktop/engine/bolt"

    def cli(*args):
        return subprocess.check_output([engine, *args], cwd=home, timeout=15, text=True)

    mesh_home = home / "mesh-test"
    env = dict(os.environ, BOLT_MESH_HOME=str(mesh_home))
    with subprocess.Popen(["/usr/bin/bolt-desktop"], cwd=home, env=env) as app:
        try:
            deadline = time.monotonic() + 45
            while True:
                if app.poll() is not None or (home / "shadow-called").exists():
                    raise RuntimeError(f"Installed app exited ({app.returncode}) or called an unrelated engine")
                if (home / ".local/share/bolt").exists() and "alpine:demo " in cli("images").replace("\t", " "):
                    if subprocess.run(["xdotool", "search", "--onlyvisible", "--name", "Bolt"],
                                      stdout=subprocess.DEVNULL).returncode == 0:
                        break
                if time.monotonic() >= deadline:
                    raise TimeoutError("No visible Bolt window and imported Alpine image after first launch")
                time.sleep(0.15)
            # Opening Mesh in the installed Desktop should initialize the private
            # identity via its bundled helper without a second launcher.
            if mesh_home.exists():
                raise RuntimeError("Mesh initialized before the user opened its page")
            identity = mesh_home / "trust-v1/device.json"
            deadline = time.monotonic() + 12
            while not identity.is_file():
                if time.monotonic() >= deadline or app.poll() is not None:
                    raise RuntimeError("The installed Mesh page did not initialize")
                subprocess.run(["xdotool", "search", "--onlyvisible", "--name", "^Bolt$",
                                "windowfocus", "--sync"], timeout=4, check=True)
                subprocess.run(["xdotool", "key", "--clearmodifiers", "ctrl+6"], timeout=4, check=True)
                time.sleep(0.25)
            if identity.stat().st_mode & 0o077 or (identity.parent / "peers.json").exists():
                raise RuntimeError("Unexpected identity mode or preconfigured Mesh peers")
            mesh = Path(engine).with_name("bolt-mesh")
            text = subprocess.check_output([mesh, "generate", "--tokens", "32"], cwd=home,
                                           input="Once upon a time", env=env, text=True, timeout=15)
            reply = json.loads(text)
            if reply["worker"] != "local" or "Lily" not in reply["text"]:
                raise RuntimeError("The installed offline Mesh sample failed")
            script = 'test "$$" = 1; test -z "$(ip route)"; echo "offline $(uname -m)"'
            output = cli("run", "--rm", "--network", "none", "--read-only", "--entrypoint", "/bin/sh",
                         "alpine:demo", "-ec", script)
            if output != f"offline {os.uname().machine}\n":
                raise RuntimeError(f"Unexpected rootless job response: {output!r}")
        finally:
            if app.poll() is None:
                app.terminate()
                try:
                    app.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    app.kill()


if __name__ == "__main__":
    main()
