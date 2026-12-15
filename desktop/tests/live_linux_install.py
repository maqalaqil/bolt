"""Real frozen X11 application, invoked only by check_linux_install.sh in a fresh home."""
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

    with subprocess.Popen(["/usr/bin/bolt-desktop"], cwd=home) as app:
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
