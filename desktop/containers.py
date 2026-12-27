"""A bounded, read-only poller for the visible Containers page."""
from __future__ import annotations

from datetime import datetime
import re

from PySide6.QtCore import QSignalBlocker, Qt, QTimer, Signal
from PySide6.QtWidgets import (
    QApplication, QLineEdit, QPushButton, QSizePolicy,
    QSplitter, QVBoxLayout, QWidget,
)

import engine
from api_containers import ApiContainers
from container_ui import container_row, container_table, detail_tabs
from style import Selector, box, button, container_art, editor, icon, label, line, row
from tasks import Task


def port_label(mapping):
    # The native supervisor prints "80/tcp -> 127.0.0.1:31234". Keep the
    # complete binding in Inspect and the tooltip, including IPv6 addresses.
    match = re.fullmatch(r"(\d+)/(tcp|udp) -> .+:(\d+)", mapping)
    if not match:
        return mapping
    target, protocol, host = match.groups()
    return f"{host}:{target}" + ("/udp" if protocol == "udp" else "")


def matching_port(entry, query):
    if query:
        for mapping in entry.ports:
            if query in mapping.casefold() or query in port_label(mapping).casefold():
                return mapping
    return None


def matches(entry, query, state):
    if state and getattr(entry, state[0]) != state[1]:
        return False
    if not query:
        return True
    if query in f"{entry.name} {entry.image} {entry.pid or ''}".casefold():
        return True
    if entry.id and entry.id.startswith(query):
        return True
    if entry.status.casefold().startswith(query) or (entry.health or "").startswith(query) or query == entry.state.casefold():
        return True
    return matching_port(entry, query) is not None


def native_network(entry):
    if not entry.id:
        return "Network details unavailable with this supervisor."
    mode = {"none": "Offline", "loopback": "Container loopback",
            "bridge": "Bridge", "slirp": "Outbound (slirp)"}.get(entry.network, "Not reported")
    bindings = "\n              ".join(entry.ports) or "No published ports"
    return f"Network       {mode}\nBindings      {bindings}"


def native_storage(entry):
    if not entry.id:
        return "Storage details unavailable with this supervisor."
    info = dict(entry.resources)
    mode = "Read only" if entry.read_only else "Temporary writes"
    rows = [f"Root          {mode}"]
    if not entry.read_only and "Scratch MiB" in info:
        rows.append(f"Write limit   {info['Scratch MiB']} MiB")
    rows.append(f"Mounts        {info.get('Mounts', 'Not reported')}")
    return "\n".join(rows)


class ContainerPage(QWidget):
    open_runtime = Signal()
    open_images = Signal()
    launch = Signal()
    stop = Signal(object)
    settings = Signal(object)

    def __init__(self):
        super().__init__()
        self.engine = self.worker = self.selected = None
        self.rows = []
        self.has_images = False
        self.starting = False
        self.active = self.again = self.loaded = False
        self.pane = "Logs"
        self.pending_name = self.log_key = None
        self.updated = self.notice = ""
        self.raw_logs = self.log_error = self.list_error = ""
        self.default_follow = True
        self.line_limit = 0
        self.poll = QTimer(self)
        self.poll.setInterval(3000)
        self.poll.timeout.connect(lambda: self.refresh(False))
        layout = QVBoxLayout(self)
        layout.setContentsMargins(0, 0, 0, 0)
        layout.setSpacing(10)
        self.actions, actions = box(horizontal=True, spacing=8)
        self.reload = button("Refresh", self.refresh, "refresh")
        self.start = button("  Run container…", self.launch.emit, "plus", "runContainer", "#ffffff")
        self.api = button("Docker API…", self.open_api, "server")
        self.api.setToolTip("Inspect and manage containers on the local Bolt API server")
        actions.addWidget(self.api)
        actions.addWidget(self.reload)
        actions.addWidget(self.start)
        self.filters, bar = box(horizontal=True, spacing=14)
        layout.addWidget(self.filters)
        self.find = QLineEdit()
        self.find.setPlaceholderText("Search names, images, IDs or ports")
        self.find.setAccessibleName("Filter containers")
        self.find.setClearButtonEnabled(True)
        self.find.textChanged.connect(self.render_table)
        bar.addWidget(self.find, 1)
        self.state = Selector()
        self.state.setAccessibleName("Filter by container status or health")
        self.state.addItem("All states")
        for status in ("running", "pending", "starting", "restarting", "stopping", "exited"):
            self.state.addItem(status.capitalize(), ("status", status))
        self.state.insertSeparator(self.state.count())
        for health, text in (("healthy", "Healthy"), ("unhealthy", "Unhealthy"),
                             ("starting", "Health starting"), (None, "No health data")):
            self.state.addItem(text, ("health", health))
        self.state.currentIndexChanged.connect(self.render_table)
        bar.addWidget(self.state)
        self.summary = label("", "caption")
        bar.addWidget(self.summary)
        self.banner = label("", "notice", True)
        layout.addWidget(self.banner)
        self.banner.hide()

        self.split = split = QSplitter(Qt.Vertical)
        self.positioned = False
        split.setHandleWidth(12)
        split.setChildrenCollapsible(False)
        layout.addWidget(split, 1)
        panel, contents = box("card", 10, 3)
        split.addWidget(panel)
        self.table = container_table("Active containers", "PID")
        self.table.horizontalHeaderItem(3).setToolTip("Host port : container port. Hover for all bindings.")
        self.table.setMinimumHeight(86)
        self.table.currentCellChanged.connect(self.select)
        contents.addWidget(self.table)
        self.empty, empty = box(margin=(20, 14, 20, 20), spacing=11)
        empty.addStretch()
        self.mark = label("")
        self.mark.setPixmap(container_art())
        empty.addWidget(self.mark, 0, Qt.AlignCenter)
        self.empty_title = label("", "emptyTitle")
        empty.addWidget(self.empty_title, 0, Qt.AlignCenter)
        self.hint = label("", "caption", True)
        self.hint.setAlignment(Qt.AlignCenter)
        empty.addWidget(self.hint)
        empty.addSpacing(6)
        self.action = button("", self.next_step, kind="primary")
        empty.addWidget(self.action, 0, Qt.AlignCenter)
        self.browse = button("Browse images", self.open_images.emit, "layers", "small")
        empty.addWidget(self.browse, 0, Qt.AlignCenter)
        empty.addStretch()
        contents.addWidget(self.empty, 1)

        self.panel, body = box("containerConsole", (16, 10, 16, 11), 4)
        split.addWidget(self.panel)
        header = row(body, 4)
        self.name = label("", "screenTitle")
        self.name.setSizePolicy(QSizePolicy.Fixed, QSizePolicy.Preferred)
        header.addWidget(self.name)
        self.identity = label("", "screenHint")
        header.addSpacing(6)
        header.addWidget(self.identity)
        header.addStretch()
        self.configure_button = button("Settings", self.open_settings, "settings", "screen", "#d2d4db")
        header.addWidget(self.configure_button)
        self.copy = button("Copy", self.copy_visible, "copy", "screen", "#d2d4db")
        self.copy.setToolTip("Copy the visible log lines or inspection details")
        header.addWidget(self.copy)
        self.stop_button = button("Stop…", self.confirm_stop, "stop", "danger", "#ffb6a9")
        header.addSpacing(10)
        header.addWidget(self.stop_button)
        self.tabs = detail_tabs(body, self.tab)
        self.show_logs, self.inspect = self.tabs["Logs"], self.tabs["Inspect"]
        self.network, self.storage = self.tabs["Network"], self.tabs["Storage"]
        line(body, True)
        self.tools, tools = box(spacing=9, horizontal=True)
        body.addWidget(self.tools)
        self.search = QLineEdit()
        self.search.setObjectName("logSearch")
        self.search.setAccessibleName("Filter log lines")
        self.search.setPlaceholderText("Search log lines")
        self.search.setClearButtonEnabled(True)
        self.search.textChanged.connect(self.render_output)
        tools.addWidget(self.search, 1)
        self.follow = QPushButton(" Follow")
        self.follow.setObjectName("follow")
        self.follow.setAccessibleName("Follow")
        self.follow.setCursor(Qt.PointingHandCursor)
        self.follow.setCheckable(True)
        self.follow.setIcon(icon("check", "#a6f5d7"))
        self.follow.setToolTip("Refresh the log snapshot and scroll to the latest line every 3 seconds")
        self.follow.setChecked(True)
        self.follow.toggled.connect(self.follow_changed)
        tools.addWidget(self.follow)
        self.logs = editor("Container output", output=True)
        self.logs.setMinimumHeight(78)
        self.logs.setUndoRedoEnabled(False)
        self.logs.verticalScrollBar().rangeChanged.connect(self.follow_tail)
        body.addWidget(self.logs, 1)
        self.foot = label("", "screenHint", True)
        body.addWidget(self.foot)
        self.lifetime = label("Stop discards logs and temporary files. Named volumes and bind mounts keep their data.",
                              "small", True)
        layout.addWidget(self.lifetime)
        self.lifetime.hide()
        split.setStretchFactor(0, 0)
        split.setStretchFactor(1, 1)
        split.setSizes([225, 295])
        self.panel.hide()

    def configure(self, current, active, images, starting=False):
        self.has_images = images
        self.starting = starting
        self.start.setEnabled(bool(current and images))
        self.reload.setEnabled(current is not None)
        self.api.setEnabled(current is not None)
        if self.engine != current:
            self.reset()
            self.engine = current
        if self.active != active:
            self.active = active
            if active and current:
                self.poll.start()
                self.refresh()
            else:
                self.pause()
        if (active or starting) and not self.rows:
            self.render_table()

    def pause(self):
        self.poll.stop()
        self.again = False
        if self.worker:
            self.worker.runner.cancel()

    def shutdown(self):
        self.active = False
        self.pause()
        if self.worker:
            # The reader owns one bounded subprocess. Reap it before Qt exits.
            self.worker.wait()

    def reset(self):
        self.pause()
        self.active = self.loaded = False
        self.engine = self.selected = self.pending_name = self.log_key = None
        self.rows = []
        self.raw_logs = self.log_error = self.list_error = ""
        self.updated = self.notice = ""
        self.table.setRowCount(0)
        self.logs.clear()
        self.find.clear()
        self.state.setCurrentIndex(0)
        self.search.clear()

    def clear_filters(self):
        with QSignalBlocker(self.find), QSignalBlocker(self.state):
            self.find.clear()
            self.state.setCurrentIndex(0)
        self.render_table()

    def prefer(self, name):
        self.search.clear()
        if name:
            self.clear_filters()
            self.pane = "Logs"
            self.logs.setAccessibleName("Container logs")
            self.show_logs.setChecked(True)
            self.tools.show()
            self.follow.setChecked(self.default_follow)
        # Only consume this preference when a fresh listing has arrived.
        self.pending_name = name
        self.notice = ""
        if self.worker:
            self.worker.runner.cancel()
        self.refresh()

    def refresh(self, manual=True):
        if not self.active or not self.engine:
            return
        if self.worker:
            self.again |= manual
            return
        current, selected = self.engine, self.selected
        read_logs = bool(selected and selected.id and self.pane == "Logs" and
                         (manual or self.follow.isChecked() or self.log_key != selected.key))

        def operation(runner):
            rows = current.list_containers(runner)
            if not read_logs or not any(entry.key == selected.key for entry in rows):
                return rows, None
            try:
                command = current.service("logs", selected.name, selected.id)
                return rows, (selected.key, runner.run(command).checked(), "")
            except (OSError, RuntimeError, ValueError) as error:
                return rows, (selected.key, "", str(error))

        self.worker = Task(operation, None)
        self.worker.finished.connect(self.refreshed)
        self.worker.start()

    def refreshed(self):
        task, self.worker = self.worker, None
        task.deleteLater()
        if not self.active:
            return
        again, self.again = self.again, False
        if not task.runner.cancelled:
            self.loaded = True
            self.list_error = task.error
            rows, logs = ([], None) if task.error else task.result
            self.rows = rows
            if not task.error:
                self.updated = datetime.now().strftime("%H:%M:%S")
                if self.pending_name and not any(entry.name == self.pending_name for entry in rows):
                    name = self.fontMetrics().elidedText(self.pending_name, Qt.ElideMiddle, 210)
                    self.notice = f"{name} is no longer running. Use Scripts to capture short commands."
            self.render_table(fresh=not task.error)
            if logs and self.selected and logs[0] == self.selected.key:
                self.log_key, self.raw_logs, self.log_error = logs
                self.render_output()
        if again and not self.worker:
            self.refresh()

    def render_table(self, *_args, fresh=False):
        query = self.find.text().strip().casefold()
        state = self.state.currentData()
        rows = [entry for entry in self.rows if matches(entry, query, state)]
        self.visible = rows
        self.table.setVisible(bool(rows))
        self.empty.setVisible(not rows)
        self.find.setEnabled(bool(self.rows))
        self.filters.setVisible(bool(self.rows))
        self.start.setVisible(bool(self.rows and self.has_images))
        self.reload.setVisible(bool(self.engine))
        count = f"{len(rows)} of {len(self.rows)}" if query or state else str(len(self.rows))
        running = sum(entry.status == "running" for entry in rows)
        self.summary.setText(f"{count} shown   ·   {running} running")
        self.banner.setText(self.notice)
        self.banner.setVisible(bool(self.rows and self.notice))
        self.summary.setToolTip(f"Updated {self.updated}. Refreshes every {self.poll.interval() // 1000} s.")
        preferred = self.pending_name if fresh else None
        if fresh:
            self.pending_name = None
        if not rows:
            with QSignalBlocker(self.table):
                self.table.setRowCount(0)
            self.clear_selection()
            if self.starting:
                title, hint, action = "Preparing your containers", "Checking the local engine and images…", ""
            elif not self.engine:
                title, hint, action = "Engine disconnected", "Connect to view and run containers.", "Open Runtime"
            elif self.list_error:
                title, hint, action = "Could not refresh containers", self.list_error[:210], "Try again"
            elif not self.loaded:
                title, hint, action = "Loading containers…", "", ""
            elif self.rows:
                title, hint, action = "No matching containers", "Try another search or state.", "Clear filters"
            elif not self.has_images:
                title, hint, action = "No native services running", "Add a local image to run your first container.", "Open Images"
            else:
                title, hint, action = ("No native services running", self.notice or
                                       "Run a local image to follow its logs, inspect it and stop it here.", "Run container…")
            can_run = bool(self.engine and not self.rows and self.has_images and self.loaded and not self.list_error)
            self.mark.setVisible(not self.rows and not self.list_error)
            self.browse.setVisible(can_run)
            self.empty_title.setText(title)
            self.hint.setText(hint)
            self.action.setText(action)
            self.action.setAccessibleName(action)
            self.action.setVisible(bool(action))
            return
        previous = self.selected.key if self.selected else None
        index = next((i for i, entry in enumerate(rows) if entry.name == preferred), None)
        if index is None and not self.notice:
            index = next((i for i, entry in enumerate(rows) if entry.key == previous), 0)
        with QSignalBlocker(self.table):
            self.table.setRowCount(len(rows))
            for i, entry in enumerate(rows):
                ports = port_label(matching_port(entry, query) or entry.ports[0]) if entry.ports else "—"
                if len(entry.ports) > 1:
                    ports += f" +{len(entry.ports) - 1}"
                good = entry.status == "running" and entry.health in (None, "healthy")
                container_row(self.table, i, entry, "Native CLI", entry.state, good, ports, str(entry.pid or "—"))
            if index is None:
                # An immediately exited job must not expose another
                # container's live output or Stop action as its result.
                self.table.clearSelection()
                self.table.setCurrentCell(-1, -1)
                self.clear_selection()
                return
            if self.table.currentRow() != index:
                self.table.setCurrentCell(index, 0)
        self.select(index)

    def clear_selection(self):
        self.selected = None
        self.panel.hide()
        self.lifetime.hide()
        self.stop_button.setEnabled(False)
        self.configure_button.setEnabled(False)
        self.copy.setEnabled(False)
        self.log_key = None
        self.raw_logs = self.log_error = ""
        self.logs.clear()

    def next_step(self):
        if not self.engine:
            self.open_runtime.emit()
        elif self.list_error:
            self.refresh()
        elif self.rows:
            self.clear_filters()
        elif not self.has_images:
            self.open_images.emit()
        else:
            self.launch.emit()

    def select(self, index):
        if index < 0 or index >= len(self.visible):
            return
        self.notice = ""
        self.banner.hide()
        entry = self.visible[index]
        changed = not self.selected or self.selected.key != entry.key
        self.selected = entry
        self.panel.show()
        self.lifetime.show()
        if not self.positioned:
            self.positioned = True
            available = max(420, self.split.height() - self.split.handleWidth())
            top = min(available // 2, max(156, len(self.visible) * self.table.verticalHeader().defaultSectionSize() + 60))
            self.split.setSizes([top, available - top])
        self.name.setText(self.name.fontMetrics().elidedText(entry.name, Qt.ElideMiddle, 175))
        self.name.setToolTip(entry.name)
        self.identity.setText(entry.id[:12] if entry.id else "")
        self.identity.setToolTip(entry.id or "")
        self.configure_button.setEnabled(bool(entry.id))
        self.stop_button.setEnabled(bool(entry.id) and entry.status not in ("stopping", "exited"))
        self.stop_button.setToolTip("Stop this container" if entry.id else "Update Bolt for identity-checked stop")
        if changed:
            with QSignalBlocker(self.follow):
                self.follow.setChecked(self.default_follow)
            self.set_follow_icon(self.default_follow)
            self.raw_logs = self.log_error = ""
            self.log_key = None
            self.search.clear()
            self.logs.verticalScrollBar().setValue(0)
            if entry.id and self.pane == "Logs":
                self.refresh()
        self.render_output()

    def open_api(self):
        if self.active and self.engine:
            dialog = ApiContainers(self, self.engine)
            dialog.exec()
            dialog.deleteLater()

    def open_settings(self):
        if self.selected and self.selected.id:
            self.settings.emit(self.selected)

    def confirm_stop(self):
        if self.selected and self.selected.id:
            self.stop.emit(self.selected)

    def tab(self, pane):
        if self.pane != pane:
            self.logs.verticalScrollBar().setValue(0)
        self.pane = pane
        self.tabs[pane].setChecked(True)
        self.logs.setAccessibleName(f"Container {pane.lower()}")
        self.tools.setVisible(pane == "Logs")
        self.render_output()
        if pane == "Logs":
            self.refresh()

    def set_follow_icon(self, enabled):
        self.follow.setIcon(icon("check" if enabled else "pause", "#a6f5d7" if enabled else "#d2d4db"))

    def follow_changed(self, enabled):
        self.set_follow_icon(enabled)
        if enabled:
            self.follow_tail()
            self.refresh()
        elif self.worker and self.log_key is not None:
            self.again = False
            self.worker.runner.cancel()

    def follow_tail(self):
        if self.follow.isChecked() and self.pane == "Logs":
            bar = self.logs.verticalScrollBar()
            bar.setValue(bar.maximum())

    def render_output(self):
        entry = self.selected
        if not entry or not self.engine:
            return
        if not entry.id and self.pane == "Logs":
            text, hint = "", "The current engine cannot verify which container owns these logs."
        elif self.pane == "Inspect":
            text, hint = entry.inspect(self.engine.label), ""
        elif self.pane == "Network":
            text, hint = native_network(entry), ""
        elif self.pane == "Storage":
            text, hint = native_storage(entry), ""
        else:
            data = "".join(self.raw_logs.splitlines(keepends=True)[-self.line_limit:]) if self.line_limit else self.raw_logs
            text = engine.matching_lines(data, self.search.text())
            hint = self.log_error or ("Reading logs…" if self.log_key != entry.key else
                                       "No matching lines." if self.raw_logs else "Waiting for the first log line.")
        if self.logs.toPlainText() != text:
            bar = self.logs.verticalScrollBar()
            position = bar.value()
            self.logs.setPlainText(text)
            bar.setValue(bar.maximum() if self.follow.isChecked() and self.pane == "Logs" else position)
        self.logs.setPlaceholderText(hint[:270])
        self.copy.setEnabled(bool(text))
        if not entry.id:
            status = "Older engine · Update Bolt and recreate old containers for logs and safe stop."
        elif self.pane != "Logs":
            status = f"{self.engine.label}   ·   Updated {self.updated}"
        elif self.search.text():
            status = f"{len(text.splitlines())} matching lines"
        else:
            status = "Following latest output" if self.follow.isChecked() else "Paused · Refresh to read the latest output"
        self.foot.setText(status)

    def copy_visible(self):
        QApplication.clipboard().setText(self.logs.toPlainText())
        self.copy.setText("Copied")
        QTimer.singleShot(1300, lambda: self.copy.setText("Copy"))
