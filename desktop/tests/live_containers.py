"""Run only in the live tests' dedicated Linux store or temporary WSL guest."""
import time
from unittest.mock import patch

import app


def check_containers(gui, window):
    errors = []
    page = window.containers
    name = "desktop-clock"

    def confirm(parent, title, body, action=""):
        if action in ("Start container", "Stop container"):
            return True
        errors.append(f"{title} {body}")
        return False

    def wait_for(predicate, operation):
        deadline = time.monotonic() + 24
        while time.monotonic() < deadline:
            gui.processEvents()
            if errors or page.list_error or page.log_error:
                raise RuntimeError("\n".join(errors) or page.list_error or page.log_error)
            if not window.task and not page.worker and predicate():
                return
            time.sleep(.02)
        raise RuntimeError(f"Timed out during {operation}. {page.summary.text()}")

    script = "echo 'container ready'\nsleep 1\necho 'still running'\nexec sleep 45"
    with patch.object(app, "dialog", confirm), \
            patch.object(app.QInputDialog, "getText", return_value=(name, True)):
        window.replace("desktop-clock.sh", script)
        window.background.click()
        wait_for(lambda: page.selected and page.selected.name == name and "still running" in page.raw_logs,
                 "container startup and log follow")
        identity = page.selected.id
        if not identity or "container ready" not in page.logs.toPlainText():
            raise RuntimeError("Missing container ID or initial log line")
        page.search.setText("READY")
        if page.logs.toPlainText() != "container ready":
            raise RuntimeError("Unexpected log search result")
        page.inspect.click()
        if identity not in page.logs.toPlainText() or "alpine:demo" not in page.logs.toPlainText():
            raise RuntimeError("Container inspection did not match the launched job")
        page.stop_button.click()
        wait_for(lambda: not page.rows and page.selected is None, "identity-checked stop")
        print("Verified container start, follow, search, inspection and guarded stop.", flush=True)
