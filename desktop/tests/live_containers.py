"""Run only in the live tests' dedicated Linux store or temporary WSL guest."""
import json
import time
from unittest.mock import patch

from PySide6.QtCore import QTimer

import app


def check_containers(gui, window, configured=None):
    errors = []
    page = window.containers

    def confirm(parent, title, body, action=""):
        if action == "Stop container":
            return True
        errors.append(f"{title} {body}")
        return False

    def wait_for(predicate, operation):
        deadline = time.monotonic() + 30
        while time.monotonic() < deadline:
            gui.processEvents()
            if errors or page.list_error or page.log_error:
                raise RuntimeError("\n".join(errors) or page.list_error or page.log_error)
            if not window.task and not page.worker and predicate():
                print(f"Verified {operation}", flush=True)
                return
            time.sleep(.02)
        raise RuntimeError(f"Timed out during {operation}. {page.summary.text()}")

    def launch(button, name, command=None, image="alpine:demo", argv=None):
        """Drive the production modal, including its real asynchronous image lookup."""
        execute = app.RunDialog.exec
        opened = False

        def fill(sheet):
            expected = "Image command" if argv else "Keep running"
            if (sheet.image.currentText() != image or not sheet.read_only.isChecked()
                    or sheet.mode.currentText() != expected or not sheet.run.isEnabled()):
                errors.append(f"Could not review {image}. {sheet.feedback.text()}")
                sheet.reject()
                return
            if argv and (sheet.preview.toPlainText() != json.dumps(argv, ensure_ascii=False)
                         or sheet.script() is not None):
                errors.append("The preview did not preserve image argument boundaries.")
                sheet.reject()
                return
            sheet.name.setText(name)
            if command:
                sheet.mode.setCurrentText("Custom command")
                sheet.command.setPlainText(command)
            if not sheet.run.isEnabled():
                errors.append(f"Unexpected command validation. {sheet.feedback.text()}")
                sheet.reject()
                return
            sheet.run.click()

        def review(sheet):
            # Bind to the actual review dialog. Platform focus can still be
            # on the main window when the nested Qt event loop starts.
            nonlocal opened
            opened = True
            poll = QTimer(sheet)
            timeout = QTimer(sheet)
            timeout.setSingleShot(True)

            def drive():
                if sheet.worker or not sheet.isVisible():
                    return
                poll.stop()
                try:
                    fill(sheet)
                except Exception as exc:
                    # A Python exception in a timer slot does not unwind exec().
                    errors.append(f"Could not review {name}. {exc!r}")
                    sheet.reject()

            def expired():
                errors.append(f"Timed out reviewing {name}. {sheet.feedback.text()}")
                sheet.reject()

            poll.timeout.connect(drive)
            timeout.timeout.connect(expired)
            timeout.start(25_000)
            poll.start(25)
            try:
                return execute(sheet)
            finally:
                poll.stop()
                timeout.stop()

        print(f"Launching {name} from {image}", flush=True)
        with patch.object(app.RunDialog, "exec", review):
            button.click()
        if not opened:
            errors.append(f"Run container review did not open for {name}.")
        if errors:
            raise RuntimeError("\n".join(errors))

    with patch.object(app, "dialog", confirm):
        window.go(app.CONTAINERS)
        wait_for(lambda: page.loaded and not page.rows and page.action.isVisible(), "empty container list")
        launch(page.action, "desktop-default")
        wait_for(lambda: page.selected and page.selected.name == "desktop-default" and "Hello from Bolt!" in page.raw_logs,
                 "first container using Keep running")
        original = page.selected
        def change_policy(sheet):
            sheet.restart.setCurrentText("on-failure:2")
            return sheet.DialogCode.Accepted

        with patch.object(app.ContainerSettings, "exec", change_policy):
            page.configure_button.click()
        wait_for(lambda: page.selected and page.selected.restart_policy == "on-failure:2"
                 and page.selected.pid == original.pid and page.selected.id == original.id,
                 "live restart policy edit without replacing the process")
        page.stop_button.click()
        wait_for(lambda: not page.rows and page.selected is None, "stop first container")
        window.go(app.IMAGES)
        script = "echo 'container ready'\nsleep 1\necho 'still running'\nexec sleep 45"
        launch(window.image_list.cellWidget(window.image_list.currentRow(), 2), "desktop-clock", script)
        wait_for(lambda: page.selected and page.selected.name == "desktop-clock" and "still running" in page.raw_logs,
                 "image-row launch and log follow")
        identity = page.selected.id
        if not identity or "container ready" not in page.logs.toPlainText():
            raise RuntimeError("Missing container ID or initial log line")
        page.search.setText("READY")
        if page.logs.toPlainText() != "container ready":
            raise RuntimeError("Unexpected log search result")
        page.inspect.click()
        if identity not in page.logs.toPlainText() or "alpine:demo" not in page.logs.toPlainText():
            raise RuntimeError("Container inspection did not match the launched job")
        page.network.click()
        if "Offline" not in page.logs.toPlainText() or "No published ports" not in page.logs.toPlainText():
            raise RuntimeError("Unexpected native network details")
        page.storage.click()
        if "Read only" not in page.logs.toPlainText() or page.logs.toPlainText().split()[-1] != "0":
            raise RuntimeError("Unexpected native storage details")
        page.stop_button.click()
        wait_for(lambda: not page.rows and page.selected is None, "identity-checked stop")
        if configured:
            tag, argv = configured
            window.go(app.IMAGES)
            index = list(window.images).index(tag)
            launch(window.image_list.cellWidget(index, 2), "desktop-configured", image=tag, argv=argv)
            wait_for(lambda: page.selected and page.selected.name == "desktop-configured"
                     and page.raw_logs.splitlines()[:4] == ["<two words>", "<$HOME>", "<>", "<a*b>"],
                     "literal image arguments")
            page.stop_button.click()
            wait_for(lambda: not page.rows and page.selected is None, "stop configured container")
            print("Verified the configured image command and literal arguments.", flush=True)
        print("Verified direct and image-row launches, log follow, search, inspection and guarded stop.", flush=True)


def check_api_actions(client, identity, inspect):
    """Drive the real dialog. Independently check every transition on the fixture server."""
    import api_containers as api

    gui = app.application()
    dialog = api.ApiContainers(None, client)

    def settle():
        deadline = time.monotonic() + 40
        while dialog.worker and time.monotonic() < deadline:
            gui.processEvents()
            time.sleep(.01)
        if dialog.worker:
            raise RuntimeError("Desktop did not finish the API request.")

    def approve(parent, title, message, action):
        return parent is dialog and identity in message and client.label in message

    with patch.object(api, "confirm", side_effect=approve):
        try:
            dialog.show()
            dialog.load.click()
            settle()
            index = next(i for i, entry in enumerate(dialog.visible) if entry.id == identity)
            dialog.table.setCurrentCell(index, 0)
            info = inspect()
            before = info["State"]["StartedAt"]
            dialog.network.click()
            settle()
            if "Offline" not in dialog.details.toPlainText() or info["HostConfig"]["NetworkMode"] != "none":
                raise RuntimeError("Unexpected API network details")
            dialog.storage.click()
            settle()
            storage = dialog.details.toPlainText()
            if ([mount["Destination"] for mount in info["Mounts"]] != ["/state"]
                    or "Retained across restarts" not in storage
                    or not any(line.split() == ["Mounts", "1"] for line in storage.splitlines())):
                raise RuntimeError("API storage details differ from inspect")
            print("Verified Desktop API network mode and mount count.", flush=True)
            for action, expected in (("stop", "exited"), ("start", "running"), ("restart", "running")):
                dialog.controls[action].click()
                settle()
                data = inspect()
                if (not dialog.selected or dialog.selected.id != identity or dialog.selected.state != expected
                        or data["Id"] != identity or data["State"]["Status"] != expected
                        or "Request accepted" not in dialog.notice.text()):
                    raise RuntimeError(f"Unexpected {action} result. {dialog.notice.text()}")
                if expected == "running":
                    if data["State"]["StartedAt"] == before:
                        raise RuntimeError(f"No new process after {action}")
                    before = data["State"]["StartedAt"]
                print(f"Verified Desktop API {action} by full ID.", flush=True)
        finally:
            dialog.reject()
