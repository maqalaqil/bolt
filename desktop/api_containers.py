"""Snapshots and confirmed lifecycle actions on the selected runtime's Bolt Docker API server."""
from __future__ import annotations

from dataclasses import dataclass
from datetime import datetime
import ipaddress
import json
import re

from PySide6.QtCore import QSignalBlocker, Qt
from PySide6.QtWidgets import (
    QApplication, QDialog, QLineEdit, QMessageBox, QSizePolicy, QVBoxLayout,
)

import engine
from container_ui import container_row, container_table, detail_tabs
from style import Selector, box, button, container_art, editor, label, line, row
from tasks import Task

STATES = ("running", "paused", "restarting", "created", "exited")
NETWORKS = {
    "none": "Offline", "host": "Host", "bridge": "Bridge", "bolt-loopback": "Bolt loopback",
    "shared": "Shared with another container", "custom": "Custom network", None: "Not reported",
}



def binding(port):
    target, protocol = port["target"], port["protocol"]
    if type(target) is not int or not 1 <= target <= 65535 or protocol not in ("tcp", "udp"):
        raise ValueError
    destination = f"{target}/{protocol}"
    address, published = port["address"], port["published"]
    if address is None and published is None:
        return destination + " (exposed only)"
    if (type(published) is not int or not 1 <= published <= 65535
            or not isinstance(address, str) or "%" in address):
        raise ValueError
    ip = ipaddress.ip_address(address)
    host = f"[{ip}]" if ip.version == 6 else str(ip)
    return f"{host}:{published} → {destination}"


# These are API records. Never pass them to native service actions.
@dataclass(frozen=True)
class Record:
    id: str
    name: str
    image: str
    state: str
    status: str
    project: str
    service: str
    ports: tuple[str, ...]

    def details(self):
        return (f"Name     {self.name}\nImage    {self.image}\nStatus   {self.status}\n"
                f"Project  {self.project or '—'}    Service  {self.service or '—'}\n"
                "Ports    " + ("\n         ".join(self.ports) or "None") + f"\nID       {self.id}")

    def port_label(self, query):
        # Only binding() can construct these strings. Exposed-only entries
        # have no host mapping and must not appear as published ports.
        ports = [port for port in self.ports if " → " in port]
        if not ports:
            return "—"
        match = next((p for p in ports if query in p.casefold()), ports[0])
        host, target = match.split(" → ")
        text = f"{host.rsplit(':', 1)[-1]}:{target.removesuffix('/tcp')}"
        return text + (f" +{len(ports) - 1}" if len(ports) > 1 else "")

    def matches(self, query, state):
        return (not state or state == self.state) and (not query or any(
            query in value.casefold() for value in (
                self.name, self.image, self.id, self.status, self.state, self.project, self.service, *self.ports
            )
        ))


def records(text):
    try:
        rows = json.loads(text)
        if not isinstance(rows, list):
            raise ValueError
        found, ids = [], set()
        for item in rows:
            identity, state, status = item["id"], item["state"], item["status"]
            if (not re.fullmatch("[a-f0-9]{64}", identity) or identity in ids or state not in STATES
                    or not re.fullmatch("[A-Za-z0-9 ().:_-]{1,128}", status)
                    or not isinstance(item["ports"], list)
                    or not all(re.fullmatch(r"[A-Za-z0-9_.-]{0,128}", item[key])
                               for key in ("project", "service"))):
                raise ValueError
            ids.add(identity)
            found.append(Record(identity, engine.valid_name(item["name"]),
                                engine.stored_image(item["image"], api_original=True),
                                state, status, item["project"], item["service"],
                                tuple(binding(port) for port in item["ports"])))
        return found
    except (KeyError, TypeError, ValueError, RecursionError):
        raise ValueError("Could not verify the API list. Check your Bolt version and refresh.") from None


def snapshot(runtime, runner):
    mode = ["--wsl"] if runtime.managed_wsl else []
    result = runner.run(runtime.arguments("container", "ls", "--all", "--json", *mode, timeout=12), 15)
    if result.cancelled or result.timed_out:
        result.checked()
    if result.code:
        # Keep raw errors from the API, WSL or a custom CLI out of the UI.
        hint = ("Run bolt-engine start in PowerShell and check the shared WSL socket."
                if runtime.managed_wsl else "Check that bolt serve is running on the store socket.")
        raise RuntimeError(f"Could not read the Bolt API. {hint} Update older CLIs before retrying.")
    if result.text.endswith("… Output capped at 256 KiB."):
        command = "bolt container ls -a --json" + (" --wsl" if runtime.managed_wsl else "")
        raise ValueError(f"The API list exceeds 256 KiB. Run {command} in this Linux runtime.")
    return records(result.text)


def read_status(runtime, runner, identity):
    """Display only checked fields, even when a custom CLI returns extra data."""
    if not isinstance(identity, str) or not re.fullmatch("[a-f0-9]{64}", identity):
        raise ValueError("Refresh and choose a Docker API container.")
    mode = ["--wsl"] if runtime.managed_wsl else []
    args = runtime.arguments("container", "status", *mode, identity, timeout=12)
    result = runner.run(args, 15)
    if result.timed_out or result.cancelled:
        result.checked()
    if result.code:
        raise RuntimeError("Could not inspect this container. Check the server and CLI version, then refresh.")
    try:
        if len(result.text) > 2048:
            raise ValueError
        data = json.loads(result.text)
        numbers = ("failures", "restarts", "max_retries", "memory_bytes", "pids", "nano_cpus", "cpu_quota", "cpu_period")
        flags = ("oom_killed", "privileged", "auto_remove", "read_only")
        state, code, policy = data["state"], data["exit_code"], data["restart"]
        if (data["id"] != identity or state not in STATES
                or data["health"] not in ("none", "starting", "healthy", "unhealthy")
                or policy not in ("no", "on-failure", "always", "unless-stopped")
                or any(type(data[k]) is not bool for k in flags)
                or any(type(data[k]) is not int or not 0 <= data[k] < 2**64 for k in numbers)
                or (code is not None and type(code) is not int)
                or (state in ("exited", "restarting")) != (code is not None)):
            raise ValueError
        if data["cpu_quota"] and not data["cpu_period"]:
            raise ValueError
        # Fields added after dev.33. A missing count is not a zero.
        mounts = data.get("mount_count")
        if (data.get("network_mode") not in NETWORKS
                or mounts is not None and (type(mounts) is not int or not 0 <= mounts < 2**64)):
            raise ValueError
        return data
    except (KeyError, TypeError, ValueError, RecursionError):
        raise ValueError("Invalid status snapshot. Refresh the list and try again.") from None


def connection_snapshot(runtime, runner, target, pane):
    data = read_status(runtime, runner, target.id)
    if pane == "Network":
        mode = NETWORKS[data.get("network_mode")]
        ports = "\n              ".join(target.ports) or "No published ports"
        return (f"Network       {mode}\nList bindings {ports}\n\n"
                "Refresh the container list to update bindings after a restart.")
    mounts = data.get("mount_count")
    root = "Read only" if data["read_only"] else "Writable"
    lifespan = ("Removed on exit, including temporary files and logs." if data["auto_remove"] else
                "Retained across restarts. Removing the container deletes its files and logs.")
    return (f"Root          {root}\nMounts        {mounts if mounts is not None else 'Not reported'}\n"
            f"Container     {lifespan}\n\nNamed volumes and bind mounts keep their data.")


def status_snapshot(runtime, runner, identity):
    data = read_status(runtime, runner, identity)
    state, code, policy = data["state"], data["exit_code"], data["restart"]
    if policy == "on-failure" and data["max_retries"]:
        policy += f':{data["max_retries"]}'
    cpu = "unset"
    if data["nano_cpus"]:
        whole, fraction = divmod(data["nano_cpus"], 1_000_000_000)
        cpu = f"{whole}.{fraction:09d}".rstrip("0").rstrip(".") + " CPUs"
    elif data["cpu_quota"]:
        cpu = f'{data["cpu_quota"]}/{data["cpu_period"]} µs'
    memory = data["memory_bytes"]
    ram = f"{memory // 2**20} MiB" if memory % 2**20 == 0 else f"{memory} bytes"
    yes = {True: "yes", False: "no"}
    exit_info = f'    Exit {code}' if code is not None else ""
    return (f'State     {state}{exit_info}    OOM killed  {yes[data["oom_killed"]]}\n'
            f'Health    {data["health"]}    Consecutive failures  {data["failures"]}\n'
            f'Restart   {policy}    Restarts  {data["restarts"]}\n'
            f'Limits    CPU quota  {cpu}    Memory  {ram if memory else "unset"}    Tasks  {data["pids"] or "unset"}\n'
            f'Root FS   {"read only" if data["read_only"] else "writable"}    '
            f'Privileged  {yes[data["privileged"]]}    Auto-remove  {yes[data["auto_remove"]]}')


def log_snapshot(runtime, runner, identity):
    if not isinstance(identity, str) or not re.fullmatch("[a-f0-9]{64}", identity):
        raise ValueError("Refresh and choose a Docker API container.")
    mode = ["--wsl"] if runtime.managed_wsl else []
    args = runtime.arguments("container", "logs", "--json", *mode, identity, timeout=12)
    result = runner.run(args, 15)
    if result.timed_out or result.cancelled:
        result.checked()
    if result.code:
        if result.text.strip() == "bolt: log reply exceeds 512 KiB":
            raise RuntimeError("The log reply exceeds 512 KiB. Use a Docker client for larger logs.")
        raise RuntimeError("Could not read logs. Check the server and CLI version, then refresh the list.")
    try:
        data = json.loads(result.text)
        text, truncated = data["text"], data["truncated"]
        if (data["id"] != identity or type(truncated) is not bool or not isinstance(text, str)
                or len(text.encode()) > 32 * 1024
                # Match the CLI and Docker tail: only LF ends a record.
                or text.removesuffix("\n").count("\n") >= 100):
            raise ValueError
        return text, truncated
    except (KeyError, TypeError, ValueError, RecursionError):
        raise ValueError("Incomplete or invalid log snapshot. Refresh the list and try again.") from None


ACTIONS = {"start": ("created", "exited"), "stop": ("running", "restarting"), "restart": ("running",)}
OUTCOMES = {
    "accepted": "Request accepted.",
    "already": "Already in the requested state.",
    "changed": "State or auto-removal changed. No action sent.",
    "unavailable": "Could not verify this container. No action sent.",
    "gone": "Container removed.",
    "conflict": "Engine refused the change. Check the container state.",
    "failed": "Action failed. Check the engine and current state.",
    "unknown": "Outcome unknown. Check the state before retrying.",
}


def perform_action(runtime, runner, target, action, auto_remove):
    """Issue exactly one ID-bound request. Never retry an uncertain write."""
    if (not re.fullmatch("[a-f0-9]{64}", target.id) or target.state not in ACTIONS.get(action, ())
            or type(auto_remove) is not bool or (action == "restart" and auto_remove)):
        raise ValueError("Refresh and choose an eligible container.")
    mode = ["--wsl"] if runtime.managed_wsl else []
    consent = ["--auto-remove"] if auto_remove else []
    # Include the configured stop grace (up to 600 s) and launch overhead.
    args = runtime.arguments("container", "action", *mode, *consent, "--state", target.state,
                             action, target.id, timeout=650)
    reply = runner.run(args, 655)
    if reply.cancelled or reply.timed_out or len(reply.text) > 512:
        return "unknown"
    try:
        data = json.loads(reply.text)
        outcome = data["result"]
        expected = 0 if outcome in ("accepted", "already") else 1
        if (reply.code == expected and data["id"] == target.id and data["action"] == action
                and outcome in OUTCOMES):
            return outcome
    except (ValueError, TypeError, KeyError, RecursionError):
        pass
    return "unknown"


def confirm(parent, title, message, action):
    alert = QMessageBox(parent)
    alert.setWindowTitle("Docker API containers")
    alert.setTextFormat(Qt.PlainText)
    alert.setText(title)
    alert.setInformativeText(message)
    accept = alert.addButton(action, QMessageBox.AcceptRole)
    cancel = alert.addButton(QMessageBox.Cancel)
    alert.setDefaultButton(cancel)
    alert.exec()
    return alert.clickedButton() == accept


class ApiContainers(QDialog):
    def __init__(self, parent, runtime):
        super().__init__(parent)
        self.runtime = runtime
        self.worker = self.rows = self.selected = None
        self.visible = []
        self.closing = self.writing = False
        self.after_action = None
        self.selection_version = 0
        self.updated = ""
        self.detail_id = None
        self.setWindowTitle("Docker API containers")
        self.setMinimumSize(740, 560)
        self.resize(874, 680)
        layout = QVBoxLayout(self)
        layout.setContentsMargins(22, 18, 22, 18)
        layout.setSpacing(10)
        header = row(layout)
        header.addWidget(label("Docker API containers", "dialogTitle"), 1)
        self.load = button("Load containers", self.refresh, "refresh", "runContainer", "#ffffff")
        header.addWidget(self.load)
        socket = "/mnt/wsl/bolt/docker.sock" if runtime.managed_wsl else "$BOLT_HOME/run/bolt.sock"
        self.endpoint = f"{runtime.label}  ·  {socket}"
        layout.addWidget(label(self.endpoint, "strong", True))
        bar = row(layout)
        self.search = QLineEdit()
        self.search.setAccessibleName("Search API containers")
        self.search.setPlaceholderText("Search names, images, IDs, projects, services or ports")
        self.search.setClearButtonEnabled(True)
        self.search.textChanged.connect(self.render)
        bar.addWidget(self.search, 1)
        self.state = Selector()
        self.state.setAccessibleName("Filter API containers by state")
        self.state.addItem("All states")
        for state in STATES:
            self.state.addItem(state.capitalize(), state)
        self.state.currentIndexChanged.connect(self.render)
        bar.addWidget(self.state)
        panel, card = box("card", 10, 3)
        layout.addWidget(panel, 1)
        self.table = container_table("Docker API containers", "Project")
        # Leave room for a full row, including the image under the name.
        self.table.setMinimumHeight(96)
        self.table.horizontalHeaderItem(3).setToolTip("Host port : container port. Hover for all bindings.")
        self.table.currentCellChanged.connect(self.select)
        card.addWidget(self.table)
        self.table.hide()
        self.empty, empty = box(spacing=6)
        card.addWidget(self.empty, 1)
        empty.addStretch()
        art = label("")
        art.setPixmap(container_art())
        empty.addWidget(art, 0, Qt.AlignCenter)
        self.empty_title = label("Load containers from this server", "emptyTitle")
        empty.addWidget(self.empty_title, 0, Qt.AlignCenter)
        self.hint = label("Loading a snapshot keeps your Docker context unchanged. "
                          "Logs are read only when you ask.", "caption", True)
        self.hint.setAlignment(Qt.AlignCenter)
        empty.addWidget(self.hint)
        empty.addStretch()

        self.panel, body = box("containerConsole", (16, 10, 16, 11), 6)
        layout.addWidget(self.panel)
        self.panel.hide()
        controls = row(body, 6)
        self.name = label("", "screenTitle")
        self.name.setSizePolicy(QSizePolicy.Fixed, QSizePolicy.Preferred)
        controls.addWidget(self.name)
        self.identity = label("", "screenHint")
        controls.addWidget(self.identity)
        controls.addStretch()
        self.copy = button("Copy ID", self.copy_id, "copy", "screen", "#d2d4db")
        self.copy.setAutoDefault(False)
        self.copy.setEnabled(False)
        controls.addWidget(self.copy)
        self.controls = {}
        for action, icon in (("start", "play"), ("restart", "refresh"), ("stop", "stop")):
            danger = action == "stop"
            control = button(action.capitalize() + "…", lambda name=action: self.prepare(name), icon,
                             "danger" if danger else "screen", "#ffb6a9" if danger else "#d2d4db")
            control.setEnabled(False)
            control.setAutoDefault(False)
            controls.addWidget(control)
            self.controls[action] = control
        self.tabs = detail_tabs(body, self.read_details, summary=True)
        self.back, self.logs, self.inspect = self.tabs["Details"], self.tabs["Logs"], self.tabs["Inspect"]
        self.network, self.storage = self.tabs["Network"], self.tabs["Storage"]
        self.inspect.setToolTip("Read health, restarts and configured resource limits once")
        self.logs.setToolTip("Read up to 100 lines once. Output may contain secrets.")
        self.network.setToolTip("Read network mode and show bindings from the last list refresh")
        self.storage.setToolTip("Read filesystem mode, mount count and automatic removal")
        self.update_controls()
        line(body, True)
        self.details = editor("API container details", output=True)
        self.details.setUndoRedoEnabled(False)
        self.details.setMaximumHeight(143)
        body.addWidget(self.details)
        self.warning = label("Changes require confirmation. Check Storage for automatic removal.", "screenHint", True)
        body.addWidget(self.warning)
        footer = row(layout)
        self.notice = label("Choose Load containers to read this server once.", "caption", True)
        footer.addWidget(self.notice, 1)
        footer.addWidget(button("Close", self.reject))
        for item in (self.state, self.search):
            item.setEnabled(False)

    def refresh(self):
        if self.worker or self.closing:
            return
        self.load.setEnabled(False)
        self.rows = None
        self.render()
        self.empty_title.setText("Reading the local Bolt API…")
        self.hint.setText("Waiting for a verified list of containers.")
        self.notice.setText("Reading the local Bolt API…")
        self.worker = Task(lambda run: snapshot(self.runtime, run), None)
        self.worker.finished.connect(self.loaded)
        self.worker.start()

    def loaded(self):
        task, self.worker = self.worker, None
        task.deleteLater()
        if self.closing:
            return
        self.load.setEnabled(True)
        self.load.setText("Refresh")
        self.load.setAccessibleName("Refresh")
        feedback, self.after_action = self.after_action, None
        if task.error:
            self.empty_title.setText("Could not load containers")
            self.hint.setText("Check the server and choose Refresh to try again.")
            self.notice.setText(feedback[1] + " Refresh failed." if feedback else task.error)
            return
        self.rows = task.result
        self.updated = datetime.now().strftime("%H:%M:%S")
        self.render()
        if feedback:
            identity, message = feedback
            for index, entry in enumerate(self.visible):
                if entry.id == identity:
                    self.table.setCurrentCell(index, 0)
                    break
            self.notice.setText(message)

    def render(self):
        for item in (self.state, self.search):
            item.setEnabled(self.rows is not None)
        query, state = self.search.text().strip().casefold(), self.state.currentData()
        self.visible = [item for item in self.rows or [] if item.matches(query, state)]
        self.table.setVisible(bool(self.visible))
        self.empty.setVisible(not self.visible)
        if not self.visible:
            self.empty_title.setText("No matching containers" if self.rows else "No containers on this server")
            self.hint.setText("Try another search or state." if self.rows else
                              "Start a container with a Docker client, then refresh this list.")
        previous = self.selected
        with QSignalBlocker(self.table):
            self.table.setRowCount(len(self.visible))
            self.table.setCurrentCell(-1, -1)
            for i, entry in enumerate(self.visible):
                container_row(self.table, i, entry, "Bolt API", entry.state.capitalize(),
                              entry.state == "running", entry.port_label(query), entry.project or "—")
                if previous and entry.id == previous.id:
                    self.table.setCurrentCell(i, 0)
        self.select(self.table.currentRow())

    def show_count(self):
        summary = (f"{len(self.visible)} of {len(self.rows)} containers" if self.visible
                   else "No matching containers" if self.rows else "No containers on this server")
        self.notice.setText(f"{summary}  ·  Updated {self.updated}")

    def select(self, index):
        selected = self.visible[index] if 0 <= index < len(self.visible) else None
        if self.selected is not selected:
            self.selection_version += 1
        self.selected = selected
        self.panel.setVisible(selected is not None)
        self.name.setText(self.fontMetrics().elidedText(selected.name, Qt.ElideMiddle, 160) if selected else "")
        self.name.setToolTip(selected.name if selected else "")
        self.identity.setText(selected.id[:12] if selected else "")
        self.identity.setToolTip(selected.id if selected else "")
        self.copy.setEnabled(self.selected is not None)
        self.update_controls()
        self.show_details()

    def update_controls(self):
        ready = self.selected is not None and self.worker is None
        for item in self.tabs.values():
            item.setEnabled(ready)
        if self.detail_id:
            self.back.setEnabled(True)
        for name, control in self.controls.items():
            eligible = self.selected is not None and self.selected.state in ACTIONS[name]
            control.setVisible(eligible)
            control.setEnabled(ready and eligible)

    def prepare(self, action):
        target = self.selected
        if self.closing or self.worker or not target or target.state not in ACTIONS[action]:
            return
        self.show_details()
        self.notice.setText(f"Checking {target.name}…")
        for widget in (self.search, self.state, self.table, self.load):
            widget.setEnabled(False)
        self.worker = Task(lambda run: read_status(self.runtime, run, target.id), None)
        self.pending = target, action, self.selection_version
        self.worker.finished.connect(self.checked)
        self.update_controls()
        self.worker.start()

    def checked(self):
        target, action, version = self.pending
        task = self.worker
        if self.closing:
            return
        label_text = action.capitalize()
        warning = {
            "start": "Run the configured command with this container’s existing mounts and permissions.",
            "stop": "Interrupt the service and cancel pending automatic retries.",
            "restart": "Interrupt the service and launch it again. Published ports may change.",
        }[action]
        error = ""
        if task.error or task.runner.cancelled or task.result["state"] != target.state:
            error = "Container unavailable or state changed. Refresh before retrying."
        elif task.result["auto_remove"]:
            if action == "restart":
                error = "An auto-remove container cannot restart."
            else:
                warning += "\n\nAuto-remove is enabled. On exit Bolt deletes the container and its writable files."
        if not error and self.selection_version == version:
            message = f"{self.endpoint}\n{target.image}\n{target.id}\n\n{warning}"
            if (confirm(self, f"{label_text} {target.name}?", message, label_text)
                    and not self.closing and self.selection_version == version):
                auto = task.result["auto_remove"]
                task.deleteLater()
                self.writing = True
                self.notice.setText(f"{label_text} requested  ·  {target.id[:12]}")
                self.worker = Task(lambda run: perform_action(self.runtime, run, target, action, auto), None)
                self.worker.finished.connect(self.action_finished)
                self.worker.start()
                return
        self.release_action()
        if error:
            self.notice.setText(error)
        else:
            self.show_count()

    def release_action(self):
        self.worker.deleteLater()
        self.worker = None
        self.writing = False
        for widget in (self.search, self.state, self.table, self.load):
            widget.setEnabled(True)
        self.update_controls()

    def action_finished(self):
        target, action, _ = self.pending
        if self.closing:
            return
        result = OUTCOMES.get(self.worker.result, OUTCOMES["unknown"])
        self.after_action = (target.id, f"{action.capitalize()}  ·  {target.id[:12]}  ·  {result}")
        self.release_action()
        self.refresh()

    def show_details(self):
        if self.detail_id and self.worker:
            self.worker.runner.cancel()
        self.detail_id = None
        self.back.setChecked(True)
        self.warning.setText("Changes require confirmation. Check Storage for automatic removal.")
        self.details.setAccessibleName("API container details")
        self.details.setPlainText(self.selected.details() if self.selected else "")
        self.details.setPlaceholderText("Select a container to see its full ID, status and port bindings.")
        if self.rows is not None:
            self.show_count()

    def read_details(self, pane):
        if self.closing or not self.selected:
            return
        if pane == "Details":
            self.show_details()
            return
        if self.worker:
            return
        target = self.selected
        self.detail_id = target.id
        self.detail_pane = pane
        self.load.setEnabled(False)
        self.details.clear()
        is_logs = pane == "Logs"
        self.details.setPlaceholderText("Reading the last 100 lines…" if is_logs else "Reading container status…")
        self.details.setAccessibleName(f"Docker API container {pane.lower()}")
        self.warning.setText("Logs may contain secrets." if is_logs else
                             "This is a snapshot. Choose the tab again to read fresh data.")
        self.notice.setText(("Reading logs" if is_logs else "Inspecting") + f"  ·  {target.id[:12]}")

        def read(run):
            if pane in ("Network", "Storage"):
                return connection_snapshot(self.runtime, run, target, pane)
            operation = log_snapshot if is_logs else status_snapshot
            return operation(self.runtime, run, target.id)

        self.worker = Task(read, None)
        self.worker.finished.connect(self.details_loaded)
        self.update_controls()
        self.worker.start()

    def details_loaded(self):
        task, self.worker = self.worker, None
        result, task.result = task.result, None
        task.exception = None
        task.deleteLater()
        if self.closing:
            return
        self.update_controls()
        self.load.setEnabled(True)
        if task.runner.cancelled or not self.selected or self.selected.id != self.detail_id:
            return
        if task.error:
            kind = self.detail_pane
            self.notice.setText(f"{kind} unavailable  ·  {self.detail_id[:12]}")
            self.details.setPlaceholderText(task.error[:200])
            return
        if self.detail_pane != "Logs":
            kind = "Status" if self.detail_pane == "Inspect" else self.detail_pane
            self.notice.setText(f"{kind}  ·  {self.detail_id[:12]}  ·  Read at {datetime.now():%H:%M:%S}")
            self.details.setPlainText(result)
            self.details.verticalScrollBar().setValue(0)
            return
        text, truncated = result
        note = "  ·  Older output omitted" if truncated else ""
        self.notice.setText(f"Logs  ·  {self.detail_id[:12]}  ·  Up to 100 lines{note}")
        self.details.setPlaceholderText("No retained output.")
        self.details.setPlainText(text)
        bar = self.details.verticalScrollBar()
        bar.setValue(bar.maximum())

    def copy_id(self):
        if self.selected:
            QApplication.clipboard().setText(self.selected.id)

    def done(self, result):
        if self.writing and not confirm(self, "Stop waiting for the engine?",
                                        "The request can still complete. Refresh before retrying.", "Stop waiting"):
            return
        self.closing = True
        if self.worker:
            self.worker.runner.cancel()
            self.worker.wait()
            self.worker.result = self.worker.exception = None
        self.details.clear()
        super().done(result)
