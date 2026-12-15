"""Run this example twice using a disposable store and verify persistence."""
import json
import os
import socket
import subprocess
import tempfile
import time
from http.client import HTTPConnection
from pathlib import Path

ADDRESS = ("127.0.0.1", 18080)


def read_counter():
    # --wait should make the first host request succeed without retries.
    connection = HTTPConnection(*ADDRESS, timeout=2)
    try:
        connection.request("GET", "/")
        response = connection.getresponse()
        if response.status != 200:
            raise RuntimeError(f"Unexpected HTTP status {response.status}")
        return json.load(response)["ticks"]
    finally:
        connection.close()


def check(store):
    def compose(*args, capture=False):
        return subprocess.run(
            ["bolt", "compose", *args],
            env=dict(os.environ, BOLT_HOME=store),
            cwd=Path(__file__).resolve().parent,
            stdout=subprocess.PIPE if capture else None,
            check=True,
        )

    def stop():
        compose("down")
        try:
            with socket.create_connection(ADDRESS, timeout=2):
                raise RuntimeError("The published port is still open")
        except ConnectionRefusedError:
            pass

    def verify_ready():
        status = compose("ps", capture=True).stdout.decode()
        print(status, end="")
        for name in ("worker", "web"):
            if not any(line.startswith(name + "\t") and "running (healthy)" in line
                       for line in status.splitlines()):
                raise RuntimeError(f"{name} is not healthy")

    compose("up", "--build", "--wait", "--wait-timeout", "20")
    try:
        verify_ready()
        first = read_counter()
        time.sleep(2)
        second = read_counter()
        if second <= first:
            raise RuntimeError("The worker did not update the counter")
        # Read the same volume from a command inside the running worker.
        probe = compose(
            "exec", "-T", "-w", "/data", "worker", "python3", "-c",
            "import sqlite3\n"
            "db = sqlite3.connect('file:counter.db?mode=ro', uri=True)\n"
            "print(db.execute('SELECT ticks FROM counter WHERE id = 1').fetchone()[0])",
            capture=True,
        )
        stored = int(probe.stdout)
        if stored < second:
            raise RuntimeError("Worker database trails the HTTP response")
        print(f"Live worker reported {stored} ticks from SQLite.")
        compose("logs")
    finally:
        stop()

    compose("up", "--wait", "--wait-timeout", "20")
    try:
        verify_ready()
        resumed = read_counter()
        if resumed < stored:
            raise RuntimeError("The counter did not survive shutdown")
    finally:
        stop()
    print(f"Counter increased from {first} to {second} and resumed at {resumed}.")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="bolt-stack-") as temporary_store:
        check(temporary_store)
