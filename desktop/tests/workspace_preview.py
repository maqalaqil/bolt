"""Render the actual container views using only synthetic, offline engine responses."""
import argparse
import json
import os
from pathlib import Path
import sys
import time
from unittest.mock import patch

os.environ["QT_QPA_PLATFORM"] = "offscreen"
sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

import api_containers
import app
import engine
from PySide6.QtCore import Qt
from PySide6.QtGui import QRawFont
from test_api_containers import sample, status
from test_engine import listing


def respond(_runner, argv, seconds=15):
    if "container" in argv:
        identity = "af7248ea137db611" * 4
        action = argv[argv.index("container") + 1]
        if action == "ls":
            data = [sample(id=identity, status="Up 5 minutes"),
                    sample(id="b" * 64, name="demo-tasks", image="worker:dev", service="tasks",
                           state="exited", status="Exited (0)", ports=[])]
        elif action == "status":
            data = status(id=identity, health="healthy", failures=0, network_mode="bridge", mount_count=2)
        elif action == "logs":
            data = dict(id=identity, text="Ready for connections", truncated=False)
        else:
            raise AssertionError("Unexpected container command")
        return engine.Result(0, json.dumps(data))
    if "ps" in argv:
        rows = [
            listing("gateway", id="a23ce6a02b772342ee2bc4ade144bfcb", image="gateway:dev",
                    network="bridge", restart_policy="on-failure:3", mount_count=1, read_only=False, scratch_mb=128, ports=["80/tcp -> 127.0.0.1:8080"]),
            listing("worker", "b", image="worker:dev", pid=48, network="bridge", ports=[]),
            listing("cache", "c", image="valkey:8", pid=63, network="bridge", ports=[]),
        ]
        return engine.Result(0, json.dumps(rows))
    if "logs" in argv:
        return engine.Result(0, "Listening on port 80\nGET /health  200 OK\nGET /  200 OK")
    raise AssertionError("Unexpected engine request in offline preview")


def render(directory):
    directory.mkdir(parents=True, exist_ok=True)
    # The Windows offscreen plugin can draw only placeholder boxes. Select
    # the native font backend after the unit-test fixtures set up their env.
    if sys.platform == "win32":
        os.environ["QT_QPA_PLATFORM"] = "windows"
    gui = app.application()
    window = app.Window(smoke=True)
    page = window.containers

    def settle(view=page):
        end = time.monotonic() + 10
        gui.processEvents()
        while view.worker or window.task:
            if time.monotonic() > end:
                raise RuntimeError("Container preview timed out")
            gui.processEvents()
            time.sleep(.01)
        gui.processEvents()

    def capture(frame, view, output, buttons, sizes, prefix=""):
        for widget in (view.table, output, *buttons):
            font = QRawFont.fromFont(widget.font())
            if not font.isValid() or not all(font.supportsCharacter(c) for c in "Bolt123"):
                raise RuntimeError(f"Missing text glyphs for {widget.font().family()}")
        for width, height in sizes:
            frame.resize(width, height)
            settle(view)
            for tab in buttons:
                tab.click()
                settle(view)
                if (not tab.isVisible() or not tab.isChecked() or not output.toPlainText()
                        or view.table.horizontalScrollBar().maximum() or frame.width() > width
                        or view.table.viewport().height() < view.table.rowHeight(0)):
                    raise RuntimeError(f"Check {prefix}{tab.text()} at {width} x {height}")
                path = directory / f"{prefix}{width}-{tab.text().strip().lower()}.png"
                if not frame.grab().save(str(path)):
                    raise RuntimeError(f"Could not save {path}")

    try:
        window.setAttribute(Qt.WA_DontShowOnScreen)
        window.show()
        runtime = engine.Engine("/bin/bolt", label="Bolt WSL" if engine.WINDOWS else "Local Linux",
                                managed_wsl=engine.WINDOWS)
        window.connected((runtime, "bolt test", {"gateway:dev": "sha256:" + "a" * 64}))
        window.go(app.CONTAINERS)
        settle()
        page.poll.stop()
        if not page.selected or page.selected.name != "gateway" or page.table.rowCount() != 3:
            raise RuntimeError("Missing container rows")
        capture(window, page, page.logs, (page.show_logs, page.inspect, page.network, page.storage),
                ((1130, 760), (910, 635)))
        dialog = api_containers.ApiContainers(window, runtime)
        try:
            dialog.setAttribute(Qt.WA_DontShowOnScreen)
            dialog.show()
            dialog.load.click()
            settle(dialog)
            dialog.table.setCurrentCell(0, 0)
            capture(dialog, dialog, dialog.details, (dialog.logs, dialog.inspect, dialog.network, dialog.storage),
                    ((874, 680), (740, 560)), "api-")
        finally:
            dialog.reject()
    finally:
        window.close()
        gui.processEvents()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    with patch.object(engine.Runner, "run", respond):
        render(parser.parse_args().directory)
