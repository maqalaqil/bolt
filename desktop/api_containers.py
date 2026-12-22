"""Manual snapshots of the selected runtime's Bolt Docker API server."""
from __future__ import annotations

from dataclasses import dataclass
from datetime import datetime
import ipaddress
import json
import re

from PySide6.QtCore import QSignalBlocker, Qt
from PySide6.QtWidgets import (
    QApplication, QAbstractItemView, QDialog, QHeaderView, QLineEdit,
    QTableWidget, QTableWidgetItem, QVBoxLayout,
)

import engine
from style import Selector, button, editor, label, row
from tasks import Task

STATES = ("running", "paused", "restarting", "created", "exited")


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


class ApiContainers(QDialog):
    def __init__(self, parent, runtime):
        super().__init__(parent)
        self.runtime = runtime
        self.worker = self.rows = self.selected = None
        self.visible = []
        self.closing = False
        self.updated = ""
        self.setWindowTitle("Docker API containers")
        self.setMinimumSize(740, 560)
        self.resize(810, 610)
        layout = QVBoxLayout(self)
        layout.setContentsMargins(22, 18, 22, 18)
        layout.setSpacing(10)
        header = row(layout)
        header.addWidget(label("Docker API containers", "dialogTitle"), 1)
        self.load = button("Load containers", self.refresh, "refresh", "primary", "#ffffff")
        header.addWidget(self.load)
        socket = "/mnt/wsl/bolt/docker.sock" if runtime.managed_wsl else "$BOLT_HOME/run/bolt.sock"
        layout.addWidget(label(f"{runtime.label}  ·  {socket}", "strong", True))
        layout.addWidget(label("Read-only snapshot, including stopped containers. "
                               "This window never starts a server or changes your Docker context.", "caption", True))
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
        self.table = QTableWidget(0, 4)
        self.table.setAccessibleName("Docker API containers")
        self.table.setHorizontalHeaderLabels(["Container", "Project", "Image", "State"])
        self.table.horizontalHeader().setSectionResizeMode(QHeaderView.Stretch)
        self.table.horizontalHeader().setDefaultAlignment(Qt.AlignLeft | Qt.AlignVCenter)
        self.table.setSelectionBehavior(QAbstractItemView.SelectRows)
        self.table.setSelectionMode(QAbstractItemView.SingleSelection)
        self.table.setEditTriggers(QAbstractItemView.NoEditTriggers)
        self.table.setShowGrid(False)
        self.table.setWordWrap(False)
        self.table.verticalHeader().hide()
        self.table.verticalHeader().setDefaultSectionSize(38)
        self.table.currentCellChanged.connect(self.select)
        layout.addWidget(self.table, 1)
        self.notice = label("Choose Load containers to read this server once.", "caption", True)
        layout.addWidget(self.notice)
        self.details = editor("API container details", output=True)
        self.details.setFixedHeight(136)
        self.details.setPlaceholderText("Select a container to see its full ID, status and port bindings.")
        layout.addWidget(self.details)
        footer = row(layout)
        self.copy = button("Copy ID", self.copy_id, "copy")
        self.copy.setEnabled(False)
        footer.addWidget(self.copy)
        footer.addStretch()
        footer.addWidget(button("Close", self.reject))
        for item in (self.state, self.search):
            item.setEnabled(False)

    def refresh(self):
        if self.worker or self.closing:
            return
        self.load.setEnabled(False)
        self.rows = None
        self.render()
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
        if task.error:
            self.notice.setText(task.error)
            return
        self.rows = task.result
        self.updated = datetime.now().strftime("%H:%M:%S")
        self.render()

    def render(self):
        for item in (self.state, self.search):
            item.setEnabled(self.rows is not None)
        query, state = self.search.text().strip().casefold(), self.state.currentData()
        self.visible = [item for item in self.rows or [] if item.matches(query, state)]
        previous = self.selected
        with QSignalBlocker(self.table):
            self.table.setRowCount(len(self.visible))
            self.table.setCurrentCell(-1, -1)
            for i, entry in enumerate(self.visible):
                for j, value in enumerate((entry.name, entry.project or "—", entry.image, entry.state.capitalize())):
                    cell = QTableWidgetItem(value)
                    cell.setToolTip(value)
                    self.table.setItem(i, j, cell)
                if previous and entry.id == previous.id:
                    self.table.setCurrentCell(i, 0)
        self.select(self.table.currentRow())
        if self.rows is not None:
            summary = (f"{len(self.visible)} of {len(self.rows)} containers" if self.visible
                       else "No matching containers" if self.rows else "No containers on this server")
            self.notice.setText(f"{summary}  ·  Updated {self.updated}")

    def select(self, index):
        self.selected = self.visible[index] if 0 <= index < len(self.visible) else None
        self.copy.setEnabled(self.selected is not None)
        self.details.setPlainText(self.selected.details() if self.selected else "")

    def copy_id(self):
        if self.selected:
            QApplication.clipboard().setText(self.selected.id)

    def done(self, result):
        self.closing = True
        if self.worker:
            self.worker.runner.cancel()
            self.worker.wait()
        super().done(result)
