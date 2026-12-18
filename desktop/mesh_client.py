"""Private, asynchronous native Mesh helper. No shell or public controller socket."""
from __future__ import annotations

import json
import re
import sys

from PySide6.QtCore import QObject, QProcess, QProcessEnvironment, QTimer, Signal

import engine


def helper():
    return engine.APP_DIR / ("bolt-mesh.exe" if sys.platform == "win32" else "engine/bolt-mesh")


def targets(peers, split=False):
    if not 1 <= len(peers) <= (7 if split else 32):
        raise ValueError("Select one to seven workers for splitting or up to 32 for routing.")
    names = [p["name"] for p in peers]
    pins = [p["fingerprint"] for p in peers]
    if (len(set(names)) != len(names) or len(set(pins)) != len(pins)
            or not all(re.fullmatch(r"[a-zA-Z0-9][a-zA-Z0-9_-]{0,62}", n) and n != "local" for n in names)
            or not all(re.fullmatch("[a-f0-9]{64}", pin) for pin in pins)):
        raise ValueError("Review the device names and fingerprints.")
    return ["--split" if split else "--on", ",".join(names), "--pins", ",".join(pins)]


class MeshClient(QObject):
    failure = Signal(str)
    sharing = Signal(str)
    busy = Signal(bool)
    api_changed = Signal(str)

    def __init__(self, parent=None):
        super().__init__(parent)
        self.request = self.worker = self.api = None
        self.api_key = ""
        self.api_stopping = False
        self.closing = False

    def _process(self):
        path = helper()
        if not path.is_file() or path.is_symlink() or path.parent.is_symlink():
            self.failure.emit("The bundled Mesh helper is missing. Reinstall Bolt Desktop.")
            return None
        child = QProcess(self)
        child.setProgram(str(path))
        child.setWorkingDirectory(str(path.parent))
        env = QProcessEnvironment.systemEnvironment()
        # PyInstaller sets a private library path for Qt. Use the host GPU driver.
        if sys.platform.startswith("linux") and getattr(sys, "frozen", False):
            env.remove("LD_LIBRARY_PATH")
            if env.contains("LD_LIBRARY_PATH_ORIG"):
                env.insert("LD_LIBRARY_PATH", env.value("LD_LIBRARY_PATH_ORIG"))
        child.setProcessEnvironment(env)
        return child

    def run(self, args, callback, data=b"", *, raw=False):
        if self.closing or self.request:
            return
        proc = self._process()
        if not proc:
            return
        self.request = proc
        self.busy.emit(True)
        proc.setArguments(args)
        timer = QTimer(proc)
        timer.setSingleShot(True)
        timer.timeout.connect(self.cancel)
        timeout = {"download": 7300, "import": 1800, "models": 1800, "pull": 1800, "generate": 960}
        timer.start(1000 * timeout.get(args[0], 160))

        def started():
            if data:
                proc.write(data)
            proc.closeWriteChannel()

        def done(code, *_):
            if self.request is not proc:
                return
            timer.stop()
            self.request = None
            self.busy.emit(False)
            text = bytes(proc.readAllStandardOutput()).decode("utf-8", "replace").strip()
            err = bytes(proc.readAllStandardError()).decode("utf-8", "replace").strip()
            proc.deleteLater()
            if self.closing:
                return
            if code and not (args[0] == "run" and text):
                self.failure.emit(err[:400] or "Mesh request stopped. Check the worker before retrying jobs.")
                return
            try:
                callback(text if raw or not text else json.loads(text))
            except (TypeError, KeyError, ValueError, IndexError):
                self.failure.emit("Unexpected Mesh response. Refresh your device list.")

        proc.started.connect(started)
        proc.finished.connect(done)
        proc.errorOccurred.connect(lambda e: done(-1) if e == QProcess.FailedToStart else None)
        proc.start()

    def start_worker(self, args):
        if self.worker or self.closing:
            return
        proc = self._process()
        if not proc:
            return
        self.worker = proc
        proc.setArguments(["serve", "--parent-stdin", *args])
        self.sharing.emit("Starting…")
        error = bytearray()
        ready = False

        def read():
            nonlocal ready
            part = bytes(proc.readAllStandardError())
            if ready:
                return
            error.extend(part[:max(0, 1024 - len(error))])
            for line in error.decode("utf-8", "replace").splitlines():
                if line.startswith("Mesh worker ") and " pin " in line:
                    ready = True
                    self.sharing.emit("Sharing on " + line.split()[2])
                    break

        def ended(code, *_):
            if self.worker is not proc:
                return
            read()
            self.worker = None
            proc.deleteLater()
            self.sharing.emit("")
            if code and not self.closing:
                self.failure.emit("Mesh sharing stopped." if ready else
                                  error.decode("utf-8", "replace")[:400] or "Could not start the worker.")

        proc.readyReadStandardError.connect(read)
        proc.finished.connect(ended)
        proc.errorOccurred.connect(lambda e: ended(-1) if e == QProcess.FailedToStart else None)
        proc.start()

    def stop_worker(self):
        proc = self.worker
        if proc:
            proc.closeWriteChannel()
            QTimer.singleShot(6500, lambda: proc.kill() if self.worker is proc else None)

    def start_api(self, args):
        if self.api or self.closing:
            return
        proc = self._process()
        if not proc:
            return
        self.api = proc
        self.api_stopping = False
        proc.setArguments(["api", "--parent-stdin", *args])
        # Neither channel participates in the general request/logging path.
        proc.setStandardErrorFile(QProcess.nullDevice())
        self.api_changed.emit("Starting…")
        pending = bytearray()
        startup = QTimer(proc)
        startup.setSingleShot(True)
        startup.timeout.connect(proc.kill)

        def read():
            part = bytes(proc.readAllStandardOutput())
            if self.api is not proc or self.api_stopping:
                return
            pending.extend(part)
            if len(pending) < 65:
                return
            if self.api_key or not re.fullmatch(rb"[0-9a-f]{64}\n", pending):
                pending.clear()
                proc.kill()
                return
            startup.stop()
            self.api_key = pending[:-1].decode("ascii")
            pending.clear()
            self.api_changed.emit("Ready")

        def ended(*_):
            if self.api is not proc:
                return
            unexpected = not self.closing and not self.api_stopping
            startup.stop()
            pending.clear()
            self.api_key = ""
            self.api = None
            proc.deleteLater()
            self.api_changed.emit("")
            if unexpected:
                self.failure.emit("Local API stopped. Check port 9401, GPU settings and paired devices.")

        proc.readyReadStandardOutput.connect(read)
        proc.finished.connect(ended)
        proc.errorOccurred.connect(lambda e: ended() if e == QProcess.FailedToStart else None)
        startup.start(30000)
        proc.start()

    def stop_api(self):
        proc = self.api
        if proc and not self.api_stopping:
            self.api_stopping = True
            self.api_key = ""
            self.api_changed.emit("Stopping…")
            proc.closeWriteChannel()
            QTimer.singleShot(6500, lambda: proc.kill() if self.api is proc else None)

    def cancel(self):
        if self.request:
            self.request.kill()

    def shutdown(self):
        self.closing = True
        self.cancel()
        self.stop_worker()
        self.stop_api()
        for proc in (self.request, self.worker, self.api):
            if proc is not None and not proc.waitForFinished(750):
                proc.kill()
                proc.waitForFinished(1000)
