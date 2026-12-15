"""A bounded, read-only poller for the visible Containers page."""
from __future__ import annotations

from datetime import datetime

from PySide6.QtCore import QSignalBlocker, Qt, QTimer, Signal
from PySide6.QtGui import QColor
from PySide6.QtWidgets import (
    QApplication, QAbstractItemView, QCheckBox, QHeaderView, QLineEdit, QSizePolicy,
    QSplitter, QTableWidget, QTableWidgetItem, QVBoxLayout, QWidget,
)

import engine
from style import box, button, editor, icon, label, line, row
from tasks import Task


class ContainerPage(QWidget):
    navigate = Signal(int)
    launch = Signal()
    stop = Signal(object)
    example = Signal()

    def __init__(self):
        super().__init__()
        self.engine = self.worker = self.selected = None
        self.rows = []
        self.active = self.again = self.loaded = self.inspecting = False
        self.pending_name = self.log_key = None
        self.updated = self.notice = ""
        self.raw_logs = self.log_error = self.list_error = ""
        self.poll = QTimer(self)
        self.poll.setInterval(3000)
        self.poll.timeout.connect(lambda: self.refresh(False))
        layout = QVBoxLayout(self)
        layout.setContentsMargins(0, 0, 0, 0)
        layout.setSpacing(10)
        bar = row(layout, 8)
        self.find = QLineEdit()
        self.find.setPlaceholderText("Find a container, image or status")
        self.find.setAccessibleName("Filter containers")
        self.find.setClearButtonEnabled(True)
        self.find.textChanged.connect(self.render_table)
        bar.addWidget(self.find, 1)
        self.reload = button("Refresh", self.refresh, "refresh")
        self.start = button("Start container…", self.launch.emit, "plus", "primary", "#ffffff")
        bar.addWidget(self.reload)
        bar.addWidget(self.start)
        self.summary = label("", "caption", True)
        layout.addWidget(self.summary)

        split = QSplitter(Qt.Vertical)
        split.setHandleWidth(12)
        split.setChildrenCollapsible(False)
        layout.addWidget(split, 1)
        panel, contents = box("card", 10, 3)
        split.addWidget(panel)
        self.table = QTableWidget(0, 4)
        self.table.setAccessibleName("Active containers")
        self.table.setHorizontalHeaderLabels(["Container", "Image", "Status", "PID"])
        self.table.setSelectionBehavior(QAbstractItemView.SelectRows)
        self.table.setSelectionMode(QAbstractItemView.SingleSelection)
        self.table.setEditTriggers(QAbstractItemView.NoEditTriggers)
        self.table.setShowGrid(False)
        self.table.setWordWrap(False)
        self.table.verticalHeader().hide()
        self.table.verticalHeader().setDefaultSectionSize(39)
        header = self.table.horizontalHeader()
        header.setSectionResizeMode(QHeaderView.Stretch)
        header.setSectionResizeMode(3, QHeaderView.ResizeToContents)
        header.setDefaultAlignment(Qt.AlignLeft | Qt.AlignVCenter)
        header.setMinimumSectionSize(72)
        self.table.setMinimumHeight(86)
        self.table.currentCellChanged.connect(self.select)
        contents.addWidget(self.table)
        self.empty, empty = box(spacing=10)
        empty.addStretch()
        mark = label("")
        mark.setPixmap(icon("server", "#14815f").pixmap(44, 44))
        empty.addWidget(mark, 0, Qt.AlignCenter)
        self.empty_title = label("", "strong")
        empty.addWidget(self.empty_title, 0, Qt.AlignCenter)
        self.hint = label("", "caption", True)
        self.hint.setAlignment(Qt.AlignCenter)
        empty.addWidget(self.hint)
        self.action = button("", self.next_step, kind="surface")
        empty.addWidget(self.action, 0, Qt.AlignCenter)
        empty.addStretch()
        contents.addWidget(self.empty, 1)

        self.panel, body = box("terminal", (16, 9, 16, 11), 7)
        split.addWidget(self.panel)
        header = row(body, 4)
        self.name = label("", "screenTitle")
        self.name.setSizePolicy(QSizePolicy.Ignored, QSizePolicy.Preferred)
        header.addWidget(self.name, 1)
        self.show_logs = button("Logs", lambda: self.tab(False), "terminal", "screen", "#c9ebde")
        self.inspect = button("Inspect", lambda: self.tab(True), "chip", "screen", "#c9ebde")
        for item in (self.show_logs, self.inspect):
            item.setCheckable(True)
            header.addWidget(item)
        self.show_logs.setChecked(True)
        self.copy = button("Copy", self.copy_visible, "copy", "screen", "#bfd5cb")
        self.copy.setToolTip("Copy the visible log lines or inspection details")
        header.addWidget(self.copy)
        self.stop_button = button("Stop…", self.confirm_stop, "stop", "danger", "#ffb6a9")
        header.addSpacing(10)
        header.addWidget(self.stop_button)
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
        self.follow = QCheckBox("Follow")
        self.follow.setObjectName("follow")
        self.follow.setToolTip("Refresh the log snapshot and scroll to the latest line every 3 seconds")
        self.follow.setChecked(True)
        self.follow.toggled.connect(self.follow_changed)
        tools.addWidget(self.follow)
        self.logs = editor("Container output", output=True)
        self.logs.verticalScrollBar().rangeChanged.connect(self.follow_tail)
        body.addWidget(self.logs, 1)
        self.foot = label("", "screenHint", True)
        body.addWidget(self.foot)
        split.setSizes([225, 295])
        self.panel.hide()

    def configure(self, current, active, images, valid):
        self.has_images = images
        self.valid = valid
        self.start.setEnabled(bool(current and images and valid))
        self.reload.setEnabled(current is not None)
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
        if active and not self.rows:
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
        self.search.clear()

    def prefer(self, name):
        self.find.clear()
        self.search.clear()
        if name:
            self.inspecting = False
            self.show_logs.setChecked(True)
            self.inspect.setChecked(False)
            self.tools.show()
            self.follow.setChecked(True)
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
        read_logs = bool(selected and selected.id and not self.inspecting and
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
                    self.notice = f"{self.pending_name} already exited. Use Run script to capture short commands."
            self.render_table(fresh=not task.error)
            if logs and self.selected and logs[0] == self.selected.key:
                self.log_key, self.raw_logs, self.log_error = logs
                self.render_output()
        if again and not self.worker:
            self.refresh()

    def render_table(self, *_args, fresh=False):
        query = self.find.text().strip().casefold()
        rows = [entry for entry in self.rows
                if query in f"{entry.name} {entry.image} {entry.state} {entry.pid or ''}".casefold()]
        self.visible = rows
        self.table.setVisible(bool(rows))
        self.empty.setVisible(not rows)
        self.find.setEnabled(bool(self.rows))
        self.summary.setText(self.notice or ("Active detached containers   ·   Refreshes every 3 seconds" if not self.rows else
                             f"{len(rows)} of {len(self.rows)} active   ·   Updated {self.updated}   ·   Every 3 seconds"))
        preferred = self.pending_name if fresh else None
        if fresh:
            self.pending_name = None
        if not rows:
            self.selected = None
            self.panel.hide()
            self.log_key = None
            self.raw_logs = self.log_error = ""
            self.logs.clear()
            if not self.engine:
                title, hint, action = "Connect a Linux engine", "Choose a runtime to see its active containers.", "Set up runtime"
            elif self.list_error:
                title, hint, action = "Could not refresh containers", self.list_error[:210], "Try again"
            elif not self.loaded:
                title, hint, action = "Looking for containers…", "", ""
            elif self.rows:
                title, hint, action = "No matching containers", "Try a different name, image or status.", "Clear search"
            elif not self.has_images:
                title, hint, action = "No active containers", "Add a Linux image to start your first container.", "Open Images"
            else:
                title, hint, action = ("No active containers", "Try a 15-second demo to follow its logs and test Stop. Your script stays untouched.",
                                       "Run live demo…")
            self.empty_title.setText(title)
            self.hint.setText(hint)
            self.action.setText(action)
            self.action.setVisible(bool(action))
            return
        previous = self.selected.key if self.selected else None
        index = next((i for i, entry in enumerate(rows) if entry.name == preferred), None)
        if index is None:
            index = next((i for i, entry in enumerate(rows) if entry.key == previous), 0)
        with QSignalBlocker(self.table):
            self.table.setRowCount(len(rows))
            for i, entry in enumerate(rows):
                for j, value in enumerate([entry.name, entry.image or "—", entry.state, str(entry.pid or "—")]):
                    item = self.table.item(i, j)
                    if item is None or item.text() != value:
                        item = QTableWidgetItem(value)
                        item.setToolTip(value)
                        if j == 2:
                            good = entry.status == "running" and entry.health in (None, "healthy")
                            item.setForeground(QColor("#096849" if good else "#92531c"))
                        self.table.setItem(i, j, item)
            if self.table.currentRow() != index:
                self.table.setCurrentCell(index, 0)
        self.select(index)

    def next_step(self):
        if not self.engine:
            self.navigate.emit(4)
        elif self.list_error:
            self.refresh()
        elif self.rows:
            self.find.clear()
        elif not self.has_images:
            self.navigate.emit(2)
        else:
            self.example.emit()

    def select(self, index):
        if index < 0 or index >= len(self.visible):
            return
        entry = self.visible[index]
        changed = not self.selected or self.selected.key != entry.key
        self.selected = entry
        self.panel.show()
        self.name.setText(self.name.fontMetrics().elidedText(entry.name, Qt.ElideMiddle, 210))
        self.name.setToolTip(entry.name)
        self.stop_button.setEnabled(bool(entry.id) and entry.status not in ("stopping", "exited"))
        self.stop_button.setToolTip("Stop this container" if entry.id else "Update Bolt for identity-checked stop")
        if changed:
            self.raw_logs = self.log_error = ""
            self.log_key = None
            self.search.clear()
            self.logs.verticalScrollBar().setValue(0)
            if entry.id and not self.inspecting:
                self.refresh()
        self.render_output()

    def confirm_stop(self):
        if self.selected and self.selected.id:
            self.stop.emit(self.selected)

    def tab(self, inspect):
        if self.inspecting != inspect:
            self.logs.verticalScrollBar().setValue(0)
        self.inspecting = inspect
        self.inspect.setChecked(inspect)
        self.show_logs.setChecked(not inspect)
        self.tools.setVisible(not inspect)
        self.render_output()
        if not inspect:
            self.refresh()

    def follow_changed(self, enabled):
        if enabled:
            self.follow_tail()
            self.refresh()
        elif self.worker and self.log_key is not None:
            self.again = False
            self.worker.runner.cancel()

    def follow_tail(self):
        if self.follow.isChecked() and not self.inspecting:
            bar = self.logs.verticalScrollBar()
            bar.setValue(bar.maximum())

    def render_output(self):
        entry = self.selected
        if not entry or not self.engine:
            return
        if not entry.id and not self.inspecting:
            text, hint = "", "The current engine cannot verify which container owns these logs."
        elif self.inspecting:
            text, hint = entry.inspect(self.engine.label), ""
        else:
            text = engine.matching_lines(self.raw_logs, self.search.text())
            hint = self.log_error or ("Reading logs…" if self.log_key != entry.key else
                                       "No matching lines." if self.raw_logs else "Waiting for the first log line.")
        if self.logs.toPlainText() != text:
            bar = self.logs.verticalScrollBar()
            position = bar.value()
            self.logs.setPlainText(text)
            bar.setValue(bar.maximum() if self.follow.isChecked() and not self.inspecting else position)
        self.logs.setPlaceholderText(hint[:270])
        self.copy.setEnabled(bool(text))
        if not entry.id:
            status = "Older engine · Update Bolt and recreate old containers for logs and safe stop."
        elif self.inspecting:
            status = "Details from the active Linux supervisor."
        elif self.search.text():
            status = f"{len(text.splitlines())} matching lines"
        else:
            status = "Following latest output" if self.follow.isChecked() else "Paused · Refresh to read the latest output"
        self.foot.setText(status)

    def copy_visible(self):
        QApplication.clipboard().setText(self.logs.toPlainText())
        self.copy.setText("Copied")
        QTimer.singleShot(1300, lambda: self.copy.setText("Copy"))
