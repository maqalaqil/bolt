"""Bolt Desktop for Linux and Windows. Remote sessions use outbound SSH."""
from __future__ import annotations

import os
import sys
import time
from pathlib import Path

from PySide6.QtCore import QProcess, QIODevice, QSaveFile, QSignalBlocker, QSize, Qt, QTimer
from PySide6.QtGui import QColor, QIcon, QKeySequence, QPalette, QShortcut
from PySide6.QtWidgets import (
    QAbstractItemView, QApplication, QCheckBox, QComboBox, QFileDialog, QHeaderView, QInputDialog,
    QLineEdit, QListWidget, QMainWindow, QMenu, QMessageBox, QSizePolicy,
    QSplitter, QStackedWidget, QTableWidget, QTableWidgetItem,
)

import engine
import windows_runtime
from remote_view import RemoteDialog
from mesh_view import MeshPage
from containers import ContainerPage
from run_dialog import RunDialog
from style import ART, STYLE, Selector, ShellColors, box, button, code_font, editor, icon, label, line, row
from tasks import Task
from preferences import preferences, Preferences, ContainerSettings, DEFAULTS

CONTAINERS, IMAGES, SCRIPTS, HISTORY, RUNTIME, MESH = range(6)
NAVIGATION = [
    ("Containers", "box", ""),
    ("Images", "layers", ""),
    ("Scripts", "terminal", "Run shell commands in a temporary container."),
    ("History", "clock", "The last 20 script runs stay in memory until you clear them or quit."),
    ("Runtime", "settings", ""),
    ("Mesh", "chip", ""),
]

EXAMPLES = [
    ("Environment", "chip", True, '# Inspect the Linux container\necho "Hello from Bolt!"\nuname -sm\nid\n'),
    ("Temporary file", "file", False, '# This file lasts for one run\necho "Temporary data" > /tmp/bolt-example\ncat /tmp/bolt-example\n'),
    ("Clean filesystem", "layers", True, '# Run after the temporary file example\ntest ! -e /tmp/bolt-example\necho "Clean filesystem confirmed"\n'),
    ("Exit codes", "alert", True, '# A nonzero status marks a failed job\necho "Example error" >&2\nexit 37\n'),
]


def dialog(parent, title, body, confirm=""):
    alert = QMessageBox(parent)
    alert.setWindowTitle("Bolt")
    alert.setTextFormat(Qt.PlainText)
    alert.setText(title)
    alert.setInformativeText(body)
    if not confirm:
        alert.exec()
        return False
    accept = alert.addButton(confirm, QMessageBox.AcceptRole)
    cancel = alert.addButton(QMessageBox.Cancel)
    alert.setDefaultButton(cancel)
    alert.exec()
    return alert.clickedButton() == accept


class Window(QMainWindow):
    def __init__(self, *, smoke=False):
        super().__init__()
        self.setWindowTitle("Bolt")
        self.setWindowIcon(QIcon(str(ART)))
        self.resize(1130, 760)
        self.setMinimumSize(910, 635)
        self.task = None
        self.engine = None
        self.version = ""
        self.images = {}
        self.history = []
        self.prefs = dict(DEFAULTS) if smoke else preferences()
        self.closing = False
        self.dirty = False
        self.last_output = ""
        self.navigation = []
        self.file_controls = []
        self.pages = QStackedWidget()
        root, horizontal = box(horizontal=True)
        self.setCentralWidget(root)
        rail, sidebar = box("rail", (14, 21, 14, 18), 5)
        rail.setFixedWidth(203)
        horizontal.addWidget(rail)
        self.body, main = box(margin=(27, 24, 27, 22), spacing=19)
        horizontal.addWidget(self.body, 1)
        brand = row(sidebar, 7)
        mark = label("")
        mark.setPixmap(self.windowIcon().pixmap(44, 44))
        brand.addWidget(mark)
        brand.addWidget(label("Bolt", "brand"))
        brand.addStretch()
        sidebar.addSpacing(23)
        # Keep Runtime on Ctrl+5 while showing Mesh beside the workload pages.
        for n, (title, glyph, _) in enumerate(NAVIGATION):
            if n == RUNTIME:
                mesh_position = sidebar.count()
                sidebar.addStretch()
                sidebar.addWidget(button("  Environments", self.open_remote, "server", "railButton"))
                sidebar.addWidget(button("  Settings", self.open_preferences, "settings", "railButton"))
                sidebar.addWidget(button("  Quick start", self.help, "book", "railButton"))
            item = button("  " + title, lambda i=n: self.go(i), glyph, "railButton")
            item.setCheckable(True)
            item.setIconSize(QSize(18, 18))
            self.navigation.append(item)
            if n == MESH:
                sidebar.insertWidget(mesh_position, item)
            else:
                sidebar.addWidget(item)
            QShortcut(QKeySequence(f"Ctrl+{n+1}"), self, activated=lambda i=n: self.go(i))
        self.runtime_button = self.navigation[RUNTIME]
        sidebar.addSpacing(7)
        line(sidebar)
        connection, indicators = box(margin=(11, 10, 4, 2), spacing=8, horizontal=True)
        self.indicator = label("●", "caption")
        self.status = label("Not connected", "caption")
        self.status.setSizePolicy(QSizePolicy.Ignored, QSizePolicy.Preferred)
        indicators.addWidget(self.indicator)
        indicators.addWidget(self.status, 1)
        sidebar.addWidget(connection)
        heading = row(main)
        title_box, title_layout = box(spacing=4)
        self.title = label("", "heading")
        self.subtitle = label("", "caption", True)
        title_layout.addWidget(self.title)
        title_layout.addWidget(self.subtitle)
        heading.addWidget(title_box, 1)
        self.run_button = button("  Run script", self.run_script, "play", "primary", "#ffffff")
        self.run_button.setToolTip("Run script (Ctrl+Enter)")
        self.cancel_button = button("  Cancel", self.cancel, "stop", "stop", "#ffffff")
        self.background = button("Run as container…", self.launch_service, "box", "surface")
        self.background.setToolTip("Review this script and start a detached container")
        heading.addWidget(self.background)
        heading.addWidget(self.run_button)
        heading.addWidget(self.cancel_button)
        main.addWidget(self.pages, 1)
        self.containers = ContainerPage()
        self.pages.addWidget(self.containers)
        heading.addWidget(self.containers.actions)
        self.containers.open_images.connect(lambda: self.go(IMAGES))
        self.containers.open_runtime.connect(lambda: self.go(RUNTIME))
        self.containers.launch.connect(self.run_container)
        self.containers.stop.connect(self.stop)
        self.containers.settings.connect(self.container_settings)
        self.image_page()
        heading.addWidget(self.image_actions)
        self.workspace()
        self.history_page()
        self.runtime_page()
        self.mesh = MeshPage(smoke=smoke)
        self.pages.addWidget(self.mesh)
        self.example(0)
        self.apply_preferences()
        self.go(self.prefs["home"])
        QShortcut(QKeySequence("Ctrl+,"), self, activated=self.open_preferences)
        self.timer = QTimer(self)
        self.timer.setInterval(200)
        self.timer.timeout.connect(self.elapsed)
        for keys, slot in [("Ctrl+Return", self.run_script), ("Ctrl+Enter", self.run_script),
                           ("Ctrl+.", self.cancel), ("Ctrl+O", self.open_file),
                           ("Ctrl+N", self.new_file), ("Ctrl+S", self.save_file), ("F1", self.help)]:
            QShortcut(QKeySequence(keys), self, activated=slot)
        if not smoke and self.prefs["home"] != MESH:
            if engine.WINDOWS and not getattr(sys, "frozen", False):
                self.go(RUNTIME)
            else:
                self.status.setText("Starting Bolt…")
                QTimer.singleShot(0, self.connect_engine)

    def workspace(self):
        page, layout = box(spacing=13)
        self.pages.addWidget(page)
        bar = row(layout)
        bar.addWidget(label("Image", "strong"))
        self.image = Selector()
        self.image.setAccessibleName("Container image")
        self.image.setSizeAdjustPolicy(QComboBox.AdjustToMinimumContentsLengthWithIcon)
        self.image.setMinimumContentsLength(10)
        self.image.setPlaceholderText("Choose a local image")
        self.image.currentTextChanged.connect(self.clear_output)
        bar.addWidget(self.image, 1)
        bar.addSpacing(10)
        bar.addWidget(label("Files", "strong"))
        self.access = Selector()
        self.access.setAccessibleName("Filesystem access")
        self.access.addItems(["Read only", "Temporary writes"])
        self.access.setToolTip("Temporary changes disappear when this job exits.")
        bar.addWidget(self.access)
        split = QSplitter(Qt.Vertical)
        split.setHandleWidth(14)
        split.setChildrenCollapsible(False)
        layout.addWidget(split, 1)
        card, contents = box("card", (12, 6, 12, 10), 5)
        split.addWidget(card)
        tools = row(contents, 3)
        self.filename = label("", "strong")
        self.filename.setSizePolicy(QSizePolicy.Ignored, QSizePolicy.Preferred)
        self.filename.setContentsMargins(8, 0, 0, 0)
        tools.addWidget(self.filename, 1)
        self.examples = button("Examples", lambda: None, "book", "small")
        menu = QMenu(self.examples)
        for index, (title, glyph, _, _) in enumerate(EXAMPLES):
            action = menu.addAction(icon(glyph), title)
            action.triggered.connect(lambda _checked=False, i=index: self.example(i))
        self.examples.setMenu(menu)
        self.file_controls.append(self.examples)
        tools.addWidget(self.examples)
        for text, symbol, action in [("New", "plus", self.new_file), ("Open", "open", self.open_file),
                                      ("Save copy", "save", self.save_file)]:
            item = button(text, action, symbol, "small")
            self.file_controls.append(item)
            tools.addWidget(item)
        line(contents)
        self.script = editor("Shell script")
        self.script.setTabChangesFocus(True)
        self.script.setPlaceholderText("Enter a shell command, or choose a starter script.")
        self.syntax = ShellColors(self.script.document())
        self.script.textChanged.connect(self.changed)
        contents.addWidget(self.script, 1)
        self.validation = label("", "small")
        self.validation.setContentsMargins(9, 0, 0, 0)
        contents.addWidget(self.validation)
        console, console_layout = box("terminal", (18, 9, 16, 13), 6)
        split.addWidget(console)
        output_header = row(console_layout, 6)
        output_header.addWidget(label("Output", "screenTitle"))
        self.outcome = label("", "screenHint")
        output_header.addWidget(self.outcome)
        output_header.addStretch()
        self.copy_button = button("Copy", self.copy_output, "copy", "screen", "#d2d4db")
        self.clear_button = button("Clear", self.clear_output, "trash", "screen", "#d2d4db")
        output_header.addWidget(self.copy_button)
        output_header.addWidget(self.clear_button)
        line(console_layout, True)
        self.output = editor("Job output", output=True)
        console_layout.addWidget(self.output, 1)
        self.next_button = button("Set up runtime", self.next_step, kind="surface")
        console_layout.addWidget(self.next_button, 0, Qt.AlignLeft)
        split.setSizes([305, 220])
        foot = row(layout)
        foot.addWidget(label("Network off     ·     60 second limit     ·     /bin/sh", "small"))
        foot.addStretch()
        foot.addWidget(label("Ctrl + Enter to run", "small"))

    def history_page(self):
        page, body = box("card", 17, 12)
        self.pages.addWidget(page)
        self.history_empty, empty = box(spacing=12)
        body.addWidget(self.history_empty, 1)
        empty.addStretch()
        art = label("")
        art.setPixmap(icon("clock", "#bc4514").pixmap(48, 48))
        empty.addWidget(art, 0, Qt.AlignCenter)
        empty.addWidget(label("No script runs yet", "emptyTitle"), 0, Qt.AlignCenter)
        empty.addWidget(label("Run a script to review its output and exit status here.", "caption"), 0, Qt.AlignCenter)
        empty.addWidget(button("Open Scripts", lambda: self.go(SCRIPTS), "terminal", "surface"), 0, Qt.AlignCenter)
        empty.addStretch()
        self.history_content, layout = box(spacing=12)
        body.addWidget(self.history_content, 1)
        self.history_content.hide()
        actions = row(layout)
        self.search = QLineEdit()
        self.search.setPlaceholderText("Find a script, image or output")
        self.search.setClearButtonEnabled(True)
        self.search.textChanged.connect(self.filter_history)
        actions.addWidget(self.search, 1)
        actions.addWidget(button("Clear history", self.clear_history, "trash"))
        self.runs = QListWidget()
        self.runs.setAccessibleName("Run history")
        self.runs.currentRowChanged.connect(self.select_run)
        layout.addWidget(self.runs, 1)
        console, body = box("terminal", 13)
        self.details = editor("Selected script and output", output=True)
        body.addWidget(self.details)
        layout.addWidget(console, 1)
        self.restore = button("Use script", self.use_record, "code", "surface")
        layout.addWidget(self.restore, 0, Qt.AlignRight)
        self.select_run(-1)

    def image_page(self):
        self.image_actions, actions = box(spacing=8, horizontal=True)
        self.refresh_images = button("Refresh", self.refresh_store, "refresh")
        self.import_button = button("  Import archive…", self.import_image, "plus", "primary", "#ffffff")
        self.starter = button("Get Alpine", self.get_alpine, "save", "surface")
        actions.addWidget(self.refresh_images)
        actions.addWidget(self.starter)
        actions.addWidget(self.import_button)
        page, layout = box(spacing=14)
        self.pages.addWidget(page)
        self.image_tools, tools = box(spacing=10, horizontal=True)
        self.image_search = QLineEdit()
        self.image_search.setAccessibleName("Filter local images")
        self.image_search.setPlaceholderText("Search images by tag or digest")
        self.image_search.setClearButtonEnabled(True)
        self.image_search.textChanged.connect(self.filter_images)
        self.image_count = label("", "caption")
        tools.addWidget(self.image_search, 1)
        tools.addWidget(self.image_count)
        layout.addWidget(self.image_tools)
        card, body = box("card", 12, 8)
        layout.addWidget(card, 1)
        self.empty_images, empty = box(spacing=12)
        empty.addStretch()
        art = label("")
        art.setPixmap(icon("layers", "#bc4514").pixmap(47, 47))
        empty.addWidget(art, 0, Qt.AlignCenter)
        self.image_empty_title = label("", "emptyTitle")
        empty.addWidget(self.image_empty_title, 0, Qt.AlignCenter)
        self.intro = label("", "caption", True)
        self.intro.setAlignment(Qt.AlignCenter)
        empty.addWidget(self.intro)
        self.first_image = button("Open Runtime", self.first_step, kind="primary")
        empty.addWidget(self.first_image, 0, Qt.AlignCenter)
        empty.addStretch()
        body.addWidget(self.empty_images, 1)
        self.image_list = QTableWidget(0, 3)
        self.image_list.setAccessibleName("Local images")
        self.image_list.setHorizontalHeaderLabels(["Image", "Digest", ""])
        self.image_list.setSelectionBehavior(QAbstractItemView.SelectRows)
        self.image_list.setSelectionMode(QAbstractItemView.SingleSelection)
        self.image_list.setEditTriggers(QAbstractItemView.NoEditTriggers)
        self.image_list.setShowGrid(False)
        self.image_list.setWordWrap(False)
        self.image_list.verticalHeader().hide()
        self.image_list.verticalHeader().setDefaultSectionSize(52)
        header = self.image_list.horizontalHeader()
        header.setSectionResizeMode(QHeaderView.Stretch)
        header.setSectionResizeMode(2, QHeaderView.Fixed)
        self.image_list.setColumnWidth(2, 100)
        header.setDefaultAlignment(Qt.AlignLeft | Qt.AlignVCenter)
        self.image_list.cellActivated.connect(self.activate_image)
        self.image_list.currentCellChanged.connect(self.image_selection)
        body.addWidget(self.image_list, 1)
        self.image_footer, footer = box(margin=(4, 5, 4, 2), spacing=8, horizontal=True)
        self.image_hint = label("", "caption")
        self.image_hint.setSizePolicy(QSizePolicy.Ignored, QSizePolicy.Preferred)
        footer.addWidget(self.image_hint, 1)
        self.copy_digest = button("Copy digest", self.copy_image_digest, "copy")
        self.use_image = button("Use in Scripts", self.choose_image, "terminal", "surface")
        footer.addWidget(self.copy_digest)
        footer.addWidget(self.use_image)
        body.addWidget(self.image_footer)
        self.filter_images()

    def refresh_store(self):
        if not self.task and self.engine:
            selected = self.selected_tag()
            self.begin(self.engine.load_images, lambda items: self.refreshed_images(items, selected), "Refreshing images")

    def refreshed_images(self, items, selected):
        self.set_images(items, selected, preserve_search=True)
        self.go(IMAGES)

    def selected_tag(self):
        item = self.image_list.item(self.image_list.currentRow(), 0)
        return item.data(Qt.UserRole) if item else ""

    def image_selection(self, *_args):
        tag = self.selected_tag()
        self.image_hint.setText(tag)
        self.image_hint.setToolTip(tag)
        self.copy_digest.setEnabled(bool(tag) and not self.task)
        self.use_image.setEnabled(bool(tag) and not self.task)

    def copy_image_digest(self):
        if digest := self.images.get(self.selected_tag()):
            QApplication.clipboard().setText(digest)
            self.copy_digest.setText("Copied")
            QTimer.singleShot(1200, lambda: self.copy_digest.setText("Copy digest"))

    def activate_image(self, index, _column):
        if item := self.image_list.item(index, 0):
            self.run_container(item.data(Qt.UserRole))

    def filter_images(self, *_args):
        query = self.image_search.text().strip().casefold()
        first = None
        count = 0
        for index, (tag, digest) in enumerate(self.images.items()):
            visible = query in (tag + " " + digest).casefold()
            self.image_list.setRowHidden(index, not visible)
            if visible:
                count += 1
                if first is None:
                    first = index
        if first is None:
            self.image_list.setCurrentCell(-1, -1)
        elif self.image_list.currentRow() < 0 or self.image_list.isRowHidden(self.image_list.currentRow()):
            self.image_list.setCurrentCell(first, 0)
        if self.images:
            self.image_count.setText(f"{count} of {len(self.images)} images" if query else
                                     f"{count} local image" + ("" if count == 1 else "s"))
        self.image_tools.setVisible(bool(self.images))
        self.image_list.setVisible(bool(count))
        self.image_footer.setVisible(bool(count))
        self.empty_images.setVisible(not count)
        if not count:
            if self.images:
                title, hint, action = "No matching images", "Try a different tag or digest.", "Clear search"
            elif self.engine:
                title, hint, action = "No local images", "Get Alpine Linux or import a trusted root filesystem archive.", "Get Alpine"
            else:
                title, hint, action = "Engine disconnected", "Connect to view and run your local images.", "Open Runtime"
            self.image_empty_title.setText(title)
            self.intro.setText(hint)
            self.first_image.setText(action)
        self.image_selection()

    def runtime_page(self):
        page, layout = box("card", 26, 14)
        self.pages.addWidget(page)
        windows = engine.WINDOWS
        packaged = getattr(sys, "frozen", False)
        layout.addWidget(label("Container engine", "dialogTitle"))
        if packaged:
            detail = ("Bolt uses a private WSL 2 environment. Enter a distribution name to use another one."
                      if windows else "Bolt uses the included engine. Choose a trusted executable to switch engines.")
        else:
            detail = ("Enter a WSL 2 distribution or connect to your default distribution."
                      if windows else "Choose a trusted Bolt executable or use automatic detection.")
        layout.addWidget(label(detail, "caption", True))
        bar = row(layout)
        self.target = QLineEdit()
        self.target.setAccessibleName("WSL distribution" if windows else "Linux Bolt path")
        self.target.setPlaceholderText("Managed by Bolt" if packaged else
                                       "Default distribution" if windows else "Automatic detection")
        self.target.returnPressed.connect(self.connect_engine)
        bar.addWidget(self.target, 1)
        if not windows:
            bar.addWidget(button("Browse…", self.browse_engine, "open"))
        self.connect_button = button("Connect", self.connect_engine, kind="primary")
        bar.addWidget(self.connect_button)
        self.bundled = QCheckBox("Use the included engine in this distribution")
        if windows and engine.BUNDLED.is_file():
            self.bundled.setEnabled(False)
            self.target.textChanged.connect(lambda _: self.controls())
            layout.addWidget(self.bundled)
        else:
            self.bundled.hide()
        self.connection_info = label("", "caption", True)
        self.connection_info.setTextInteractionFlags(Qt.TextSelectableByMouse)
        layout.addWidget(self.connection_info)
        line(layout)
        if packaged:
            layout.addWidget(label("MCP Code Mode", "strong"))
            layout.addWidget(label("Connect an agent to the included engine with read-only access. "
                                   "Bolt updates the selected client’s settings.", "caption", True))
            agents = row(layout)
            self.agent = QComboBox()
            self.agent.setAccessibleName("MCP client")
            for title, key in [("Codex", "codex"), ("Cursor", "cursor"),
                               ("Claude Desktop", "claude"), ("VS Code", "vscode")]:
                if key != "claude" or windows:
                    self.agent.addItem(title, key)
            agents.addWidget(self.agent, 1)
            self.agent_connect = button("Connect agent", lambda: self.update_agent(True), kind="surface")
            self.agent_disconnect = button("Disconnect", lambda: self.update_agent(False))
            agents.addWidget(self.agent_connect)
            agents.addWidget(self.agent_disconnect)
            self.agent_process = QProcess(self)
            self.agent_process.setProcessChannelMode(QProcess.MergedChannels)
            self.agent_process.finished.connect(self.agent_result)
            self.agent_process.errorOccurred.connect(self.agent_error)
            line(layout)
        layout.addWidget(label("Local data", "strong"))
        layout.addWidget(label("Each engine has its own images and containers. Switching engines leaves "
                               "running containers in place. Clear the field and reconnect to use the default.",
                               "caption", True))
        self.show_images = button("Open Images", lambda: self.go(IMAGES), "layers", "surface")
        layout.addWidget(self.show_images, 0, Qt.AlignLeft)
        layout.addStretch()
        layout.addWidget(label("Use trusted images and scripts. Keep secrets out of command arguments and logs.", "small", True))

    def update_agent(self, enable):
        binary = engine.APP_DIR / ("bolt-mcp.exe" if engine.WINDOWS else "engine/bolt-mcp")
        for widget in (self.agent, self.agent_connect, self.agent_disconnect):
            widget.setEnabled(False)
        self.agent_process.start(str(binary), ["--connect" if enable else "--disconnect", self.agent.currentData()])

    def agent_error(self, reason):
        if reason == QProcess.FailedToStart:
            self.agent_result()

    def agent_result(self, *_):
        for widget in (self.agent, self.agent_connect, self.agent_disconnect):
            widget.setEnabled(True)
        message = bytes(self.agent_process.readAllStandardOutput()).decode("utf-8", "replace").strip()
        dialog(self, "MCP Code Mode", message[:400] or "Could not start the included MCP server.")

    def go(self, index):
        if self.task:
            return
        self.pages.setCurrentIndex(index)
        if index == MESH:
            self.mesh.activate()
        for i, item in enumerate(self.navigation):
            item.setChecked(i == index)
        title, _, subtitle = NAVIGATION[index]
        self.title.setText(title)
        if index == HISTORY and not self.prefs["history"]:
            subtitle = "History is off. Enable it in Settings to keep runs in memory."
        self.subtitle.setVisible(bool(subtitle))
        self.subtitle.setText(subtitle)
        self.controls()

    def controls(self):
        busy = self.task is not None
        connected = self.engine is not None
        ready = connected and bool(self.image.currentText())
        self.run_button.setVisible(self.pages.currentIndex() == SCRIPTS and not busy)
        self.cancel_button.setVisible(busy)
        self.connect_button.setEnabled(not busy)
        self.target.setEnabled(not busy)
        self.bundled.setEnabled(not busy and bool(self.target.text().strip()))
        self.image.setEnabled(not busy and bool(self.images))
        self.access.setEnabled(not busy)
        self.script.setReadOnly(busy)
        valid = self.valid()
        self.run_button.setEnabled(ready and valid and not busy)
        self.background.setVisible(self.pages.currentIndex() == SCRIPTS and not busy)
        self.background.setEnabled(ready and valid and not busy)
        self.import_button.setEnabled(connected and not busy)
        self.starter.setVisible(bool(self.images) and "alpine:demo" not in self.images)
        self.starter.setEnabled(connected and not busy)
        self.image_actions.setVisible(self.pages.currentIndex() == IMAGES and not busy)
        self.image_list.setEnabled(not busy)
        self.first_image.setEnabled(not busy)
        self.refresh_images.setEnabled(not busy and connected)
        self.show_images.setEnabled(connected and not busy)
        self.image_selection()
        active = self.pages.currentIndex() == CONTAINERS and not busy and not self.closing
        starting = busy and self.progress in ("Connecting", "Starting Bolt Linux")
        self.containers.configure(self.engine, active, bool(self.images), starting)
        self.containers.actions.setVisible(active)
        self.containers.setEnabled(not busy)
        self.restore.setEnabled(not busy and self.runs.currentRow() >= 0)
        for item in [*self.file_controls, *self.navigation]:
            item.setEnabled(not busy)
        self.copy_button.setEnabled(bool(self.last_output))
        self.clear_button.setEnabled(not busy and bool(self.outcome.text()))
        self.next_button.setVisible(not busy and not ready)
        self.next_button.setText("Import an image" if connected else "Open Runtime")

    def begin(self, operation, callback, message):
        if self.task:
            return
        self.task = Task(operation, callback)
        self.task.finished.connect(self.finished)
        self.started = time.monotonic()
        self.progress = message
        self.cancel_button.setEnabled(message != "Setting up Windows")
        self.controls()
        self.elapsed()
        self.timer.start()
        self.task.start()

    def elapsed(self):
        if self.task:
            self.subtitle.show()
            self.subtitle.setText(f"{self.progress}   ·   {time.monotonic() - self.started:.1f} s")

    def cancel(self):
        if self.task and self.progress != "Setting up Windows":
            self.cancel_button.setEnabled(False)
            self.task.runner.cancel()

    def finished(self):
        task, self.task = self.task, None
        self.timer.stop()
        self.go(self.pages.currentIndex())
        if self.closing:
            self.close()
            return
        if task.error:
            self.subtitle.show()
            self.subtitle.setText("Could not complete the request.")
            if isinstance(task.exception, windows_runtime.SetupRequired) and not task.runner.cancelled:
                self.connection_error(task.error)
                if dialog(self, "Enable Linux support in Windows?", task.error + "\n\n"
                          "Windows will not restart automatically. You can cancel setup and open Mesh without WSL.",
                          "Enable WSL 2"):
                    self.begin(lambda _: windows_runtime.install_wsl(engine.APP_DIR),
                               self.setup_done, "Setting up Windows")
            elif self.progress in ("Connecting", "Starting Bolt Linux", "Setting up Windows"):
                self.connection_error(task.error)
            else:
                if self.progress == "Running script":
                    self.clear_output()
                dialog(self, "Command interrupted" if task.runner.cancelled else "Could not finish", task.error)
        else:
            task.callback(task.result)
        task.deleteLater()

    def setup_done(self, message):
        self.connection_error(message)
        self.subtitle.show()
        self.subtitle.setText("Windows setup completed")
        dialog(self, "Linux support installed", message)

    def connect_engine(self):
        if self.task:
            return
        location = self.target.text().strip()
        bundled = bool(location) and self.bundled.isChecked()
        self.containers.reset()
        starting = not location and getattr(sys, "frozen", False)
        self.connection_info.setText("Preparing the included engine and Alpine image…" if starting
                                     else "Checking the engine and local images…")
        self.begin(lambda runner: engine.connect(runner, location, bundled), self.connected,
                   "Starting Bolt Linux" if starting else "Connecting")

    def connected(self, data):
        self.engine, self.version, items = data
        self.set_images(items)
        self.runtime_button.setToolTip(self.engine.label + "\n" + self.engine.cli)
        self.status.setText("Engine ready")
        self.status.setToolTip(f"{self.engine.label} · {self.version}")
        self.indicator.setStyleSheet("color:#12734b")
        self.connection_info.setText(f"Connected to {self.engine.label}   ·   {self.version}\n{self.engine.cli}")
        self.go(self.prefs["home"])

    def connection_error(self, message):
        self.engine = None
        self.version = ""
        self.set_images({})
        self.runtime_button.setToolTip("")
        self.status.setText("Not connected")
        self.status.setToolTip("")
        self.indicator.setStyleSheet("")
        self.connection_info.setText(message[:400])
        self.go(RUNTIME)

    def set_images(self, items, select=None, *, preserve_search=False):
        old = self.image.currentText()
        previous = self.images.get(old)
        self.images = items
        default = "alpine:demo" if "alpine:demo" in items else next(iter(items), "")
        with QSignalBlocker(self.image):
            self.image.clear()
            self.image.addItems(list(items))
            self.image.setCurrentText(old if old in items else default)
        with QSignalBlocker(self.image_search), QSignalBlocker(self.image_list):
            if not preserve_search:
                self.image_search.clear()
            self.image_list.setRowCount(0)
            self.image_list.setRowCount(len(items))
            font = code_font()
            font.setPixelSize(13)
            for i, (tag, digest) in enumerate(items.items()):
                name = QTableWidgetItem(icon("layers", "#34363d"), " " + tag)
                name.setData(Qt.UserRole, tag)
                name.setToolTip(tag)
                self.image_list.setItem(i, 0, name)
                detail = QTableWidgetItem(digest[:23] + "…")
                detail.setFont(font)
                detail.setForeground(QColor("#595c66"))
                detail.setToolTip(digest)
                self.image_list.setItem(i, 1, detail)
                start = button(" Run…", lambda name=tag: self.run_container(name), "play", "rowAction", "#a3370b")
                start.setAccessibleName("Run " + tag)
                self.image_list.setCellWidget(i, 2, start)
            if items:
                tag = select if select in items else self.image.currentText()
                self.image_list.setCurrentCell(list(items).index(tag), 0)
        self.filter_images()
        if old != self.image.currentText() or self.images.get(old) != previous:
            self.clear_output()
        self.controls()

    def choose_image(self):
        if not self.task and (tag := self.selected_tag()):
            self.image.setCurrentText(tag)
            self.go(SCRIPTS)

    def next_step(self):
        if self.engine:
            self.import_image()
        else:
            self.go(RUNTIME)

    def first_step(self):
        if self.images:
            self.image_search.clear()
        elif self.engine:
            self.get_alpine()
        else:
            self.go(RUNTIME)

    def get_alpine(self):
        current = self.engine
        if dialog(self, "Add Alpine Linux to this engine?",
                  f"Download Alpine 3.22.8 for {current.arch} from dl-cdn.alpinelinux.org, verify its SHA-256 "
                  f"checksum and import it as alpine:demo in {current.label}. No script will run.\n\n"
                  "This import replaces any pending lazy pull for alpine:demo.",
                  "Download and import"):
            self.begin(current.starter, lambda items: self.imported(items, "alpine:demo"),
                       "Downloading and verifying Alpine")

    def import_image(self):
        path, _ = QFileDialog.getOpenFileName(self, "Import a trusted root filesystem", "",
                                              "Linux root filesystem (*.tar *.tar.gz *.tgz)")
        if not path:
            return
        tag, ok = QInputDialog.getText(self, "Import image", "New local tag", text="alpine:demo")
        if not ok:
            return
        current = self.engine
        try:
            engine.valid_name(tag, image=True)
        except ValueError as error:
            dialog(self, "Check the image tag", str(error))
            return
        if dialog(self, f"Import {tag} into {current.label}?",
                  f"{path}\n\nOnly import trusted archives. This replaces any pending lazy pull for {tag}.",
                  "Import image"):
            self.begin(lambda runner: current.import_image(runner, Path(path), tag),
                       lambda items: self.imported(items, tag), "Importing image")

    def imported(self, items, tag):
        self.set_images(items, tag)
        self.go(IMAGES)

    def browse_engine(self):
        path, _ = QFileDialog.getOpenFileName(self, "Choose a trusted Bolt executable")
        if path:
            self.target.setText(path)

    def valid(self):
        try:
            engine.check_script(self.script.toPlainText())
            return True
        except ValueError:
            return False

    def changed(self):
        self.dirty = self.script.document().isModified()
        self.filename.setText(self.name + ("   •" if self.dirty else ""))
        self.filename.setToolTip(self.name)
        self.validation.setText("Shell script   ·   UTF-8" if self.valid() else
                                "Enter up to 16 KiB of shell text without null characters.")
        self.controls()

    def replace(self, name, code, read_only=True):
        if self.task or not self.discard():
            return False
        self.name = name
        self.script.setPlainText(code)
        self.script.document().setModified(False)
        self.access.setCurrentIndex(0 if read_only else 1)
        self.changed()
        self.clear_output()
        self.go(SCRIPTS)
        return True

    def discard(self):
        return not self.dirty or dialog(self, "Discard unsaved changes?",
                                        "Save a copy first if you want to keep these edits.", "Discard changes")

    def new_file(self):
        if self.replace("untitled.sh", ""):
            self.script.setFocus()

    def example(self, index):
        title, _, read_only, text = EXAMPLES[index]
        self.replace(title.lower().replace(" ", "-") + ".sh", text, read_only)

    def open_file(self):
        if self.task:
            return
        path, _ = QFileDialog.getOpenFileName(self, "Open script as a copy", "", "Shell scripts (*.sh);;All files (*)")
        if not path:
            return
        try:
            source = Path(path)
            if not source.is_file():
                raise ValueError("Choose a regular file.")
            with source.open("rb") as file:
                data = file.read(engine.MAX_SCRIPT + 1)
            if len(data) > engine.MAX_SCRIPT or b"\0" in data:
                raise ValueError("Choose a UTF-8 text file up to 16 KiB without null characters.")
            self.replace(source.name, data.decode("utf-8-sig"))
        except (OSError, ValueError) as error:
            dialog(self, "Could not open this script", str(error))

    def save_file(self):
        if self.task:
            return
        path, _ = QFileDialog.getSaveFileName(self, "Save a copy", self.name, "Shell scripts (*.sh)")
        if not path:
            return
        file = QSaveFile(path)
        data = self.script.toPlainText().encode()
        if not file.open(QIODevice.WriteOnly) or file.write(data) != len(data) or not file.commit():
            dialog(self, "Could not save the script", file.errorString())
            return
        self.name = Path(path).name
        self.script.document().setModified(False)
        self.changed()

    def run_script(self):
        if self.task or self.pages.currentIndex() != SCRIPTS or not self.run_button.isEnabled():
            return
        text = self.script.toPlainText()
        image = self.image.currentText()
        read_only = self.access.currentIndex() == 0
        command = self.engine.job(image, text, read_only)
        self.clear_output()
        self.output.setPlainText("Waiting for the command to finish…")
        self.begin(lambda runner: runner.run(command, 65),
                   lambda result: self.record(result, text, image, read_only), "Running script")

    def record(self, result, text, image, read_only):
        elapsed = time.monotonic() - self.started
        state = "Cancelled" if result.cancelled else "Timed out" if result.timed_out else f"Exit {result.code}"
        self.last_output = result.text
        message = result.text or "The command produced no output."
        if result.cancelled and engine.WINDOWS:
            message += "\nThe WSL job may continue until its guest timeout."
        self.output.setPlainText(message)
        self.outcome.setText(f"   {state}    ·    {elapsed:.2f} s")
        self.outcome.setObjectName("success" if state == "Exit 0" else "screenError")
        self.outcome.style().polish(self.outcome)
        if self.prefs["history"]:
            self.history.insert(0, (self.name, image, read_only, text, result.text, state, self.engine))
        del self.history[20:]
        self.filter_history()
        self.go(SCRIPTS)

    def copy_output(self):
        QApplication.clipboard().setText(self.last_output)
        self.copy_button.setText("Copied")
        QTimer.singleShot(1400, lambda: self.copy_button.setText("Copy"))

    def clear_output(self):
        self.last_output = ""
        self.outcome.setText("")
        self.output.setPlainText("")
        self.output.setPlaceholderText("Choose Run script to see the result here." if self.images else
                                       "Import a Linux image to run your first script." if self.engine else
                                       "Connect to a Linux engine to run this script.")
        self.controls()

    def filter_history(self):
        self.history_empty.setVisible(not self.history)
        self.history_content.setVisible(bool(self.history))
        query = self.search.text().casefold()
        self.matches = [r for r in self.history if query in "\n".join([r[0], r[1], *r[3:6]]).casefold()]
        self.runs.clear()
        self.runs.addItems([f"{n}     ·     {image}     ·     {status}" for n, image, _, _, _, status, _ in self.matches])
        self.runs.setCurrentRow(0 if self.matches else -1)
        self.select_run(self.runs.currentRow())

    def select_run(self, index):
        if index < 0:
            self.details.setPlainText("No matching runs." if self.history else "Run a script to see its history here.")
        else:
            _, image, ro, script, output, status, runtime = self.matches[index]
            mode = "Read only" if ro else "Temporary writes"
            self.details.setPlainText(f"{runtime.label}  ·  {image}  ·  {mode}\n\n{script}\n\n{status}\n{output}")
        self.restore.setEnabled(index >= 0 and self.task is None)

    def use_record(self):
        i = self.runs.currentRow()
        if i < 0:
            return
        name, image, ro, text, _, _, runtime = self.matches[i]
        if self.replace(name, text, ro) and runtime == self.engine and image in self.images:
            self.image.setCurrentText(image)

    def clear_history(self):
        if self.history and dialog(self, "Clear recent runs?", "Your current script and output will stay visible.", "Clear history"):
            self.history.clear()
            self.filter_history()

    def launch_service(self):
        if self.valid():
            self.run_container(self.image.currentText(), self.script.toPlainText(), self.access.currentIndex() == 0)

    def apply_preferences(self):
        page = self.containers
        page.default_follow = self.prefs["follow"]
        page.follow.setChecked(page.default_follow)
        page.poll.setInterval(self.prefs["refresh"] * 1000)
        page.follow.setToolTip(f"Refresh and follow logs every {self.prefs['refresh']} seconds")
        page.summary.setToolTip(f"Refreshes every {self.prefs['refresh']} seconds while Containers is open.")
        page.line_limit = self.prefs["lines"]
        for field in (self.script, self.output, page.logs, self.details):
            field.setStyleSheet(f"QPlainTextEdit {{ font-size: {self.prefs['font']}px; }}")
        if not self.prefs["history"]:
            self.history.clear()
            self.filter_history()
        page.render_output()

    def open_remote(self):
        sheet = RemoteDialog(self)
        sheet.exec()
        sheet.deleteLater()

    def open_preferences(self):
        sheet = Preferences(self, self.prefs)
        if sheet.exec():
            self.prefs = preferences()
            self.apply_preferences()
            self.go(self.pages.currentIndex())
        sheet.deleteLater()

    def container_settings(self, target):
        runtime = self.engine
        if self.task or not runtime or not target.id:
            return
        sheet = ContainerSettings(self, target, target.image in self.images)
        try:
            result = sheet.exec()
            if runtime != self.engine or self.task:
                return
            if result == sheet.NEW:
                self.run_container(target.image, read_only=target.read_only)
            elif result == sheet.DialogCode.Accepted:
                command = runtime.update_restart(target, sheet.restart.currentText())
                self.begin(lambda runner: runner.run(command, 65).checked(),
                           lambda _: self.containers.refresh(), "Updating restart policy")
        finally:
            sheet.deleteLater()

    def run_container(self, image=None, script=None, read_only=None):
        if self.task or not self.engine or not self.images:
            return
        if image is None:
            image = "alpine:demo" if "alpine:demo" in self.images else next(iter(self.images))
        if image not in self.images:
            return
        runtime = self.engine
        if read_only is None:
            read_only = self.prefs["readOnly"]
        review = RunDialog(self, runtime, self.images, image, script, read_only)
        try:
            if not review.exec() or runtime != self.engine or self.task:
                return
            tag = review.image.currentText()
            if tag not in self.images or self.images[tag] != review.images.get(tag):
                dialog(self, "Image changed", "Review the current image before running it.")
                return
            name = review.name.text()
            command = runtime.job(tag, review.script(), review.read_only.isChecked(), name, review.options())
            self.change_service(command, name, expected=(tag, review.images[tag], review.image_args))
        finally:
            review.deleteLater()

    def stop(self, target):
        if self.task or not self.engine or not target.id:
            return
        if dialog(self, f"Stop {target.name}?", f"{self.engine.label}  ·  {target.image}  ·  {target.id[:12]}\n"
                  "This ends the container and discards its logs and temporary files.", "Stop container"):
            self.change_service(self.engine.service("stop", target.name, target.id))

    def change_service(self, command, name=None, *, expected=None):
        runtime = self.engine

        def operation(runner):
            if expected:
                tag, digest, image_args = expected
                # Re-read the tag after the review. This narrows the race
                # with another process without claiming an atomic tag lock.
                if runtime.image_command(runner, tag, digest) != image_args:
                    raise RuntimeError("The image command changed. Review the image again before running it.")
            return runner.run(command, 65).checked()

        def completed(_):
            self.containers.prefer(name)
            self.go(CONTAINERS)
        self.begin(operation, completed, "Starting container" if name else "Stopping container")

    def help(self):
        dialog(self, "Run your first container", "Choose Run container… in Containers, or Run… beside a local image. "
               "Review the image, name and command, then select Run. For Alpine, Keep running prints a new line every five seconds.\n\n"
               "Select a container to read its logs, inspect it or stop it. Use Scripts for short tasks and History to review their output.\n\n"
               "Open Mesh (Ctrl+6) to run the built-in text model locally or pair a trusted worker. Sharing starts only when you choose it.\n\n"
               "Only run trusted images and commands. Keep secrets out of scripts and logs.")

    def closeEvent(self, event):
        if self.closing and not self.task:
            self.mesh.shutdown()
            self.containers.shutdown()
            event.accept()
        elif not self.discard():
            event.ignore()
        elif self.task and self.progress == "Setting up Windows":
            dialog(self, "Windows setup is running", "Wait for the Windows installer to finish before closing Bolt.")
            event.ignore()
        elif self.task:
            if dialog(self, "Cancel the active request?", "A detached container or WSL job may continue running.", "Cancel and close"):
                self.closing = True
                self.cancel()
            event.ignore()
        else:
            self.mesh.shutdown()
            self.containers.shutdown()
            event.accept()


def application():
    app = QApplication.instance() or QApplication([sys.argv[0]])
    app.setApplicationName("Bolt")
    if sys.platform.startswith("linux"):
        app.setDesktopFileName("io.github.maqalaqil.Bolt")
    app.setStyle("Fusion")
    palette = app.style().standardPalette()
    palette.setColor(QPalette.PlaceholderText, QColor("#686b75"))
    app.setPalette(palette)
    app.setStyleSheet(STYLE)
    return app


def check_install(path: Path) -> int:
    """Unattended acceptance check. Never elevate, overwrite reports or run a custom image."""
    with path.open("x", encoding="utf-8", newline="\n") as report:
        try:
            run = engine.Runner()
            client, version, items = engine.connect(run)
            if items.get("alpine:demo") != "sha256:" + engine.ALPINE[client.arch]:
                raise RuntimeError("The pinned starter is unavailable or the tag is already in use.")
            result = run.run(client.job("alpine:demo", "printf 'bolt-ready'", True), 65).checked()
            if result != "bolt-ready":
                raise RuntimeError("Unexpected starter output.")
            report.write(f"{version}\nalpine:demo OK\n")
            return 0
        except Exception as exc:
            report.write(f"{exc}\n")
            return 1


def check_mesh_page(gui, page):
    """Exercise the bundled helper through the real native page in a fresh profile."""
    from tempfile import TemporaryDirectory

    def wait():
        deadline = time.monotonic() + 12
        while page.client.request and time.monotonic() < deadline:
            gui.processEvents()
            time.sleep(.01)
        if page.client.request or page.notice.text():
            raise RuntimeError(page.notice.text() or "The native Mesh helper timed out.")

    previous = os.environ.get("BOLT_MESH_HOME")
    with TemporaryDirectory() as directory:
        os.environ["BOLT_MESH_HOME"] = str(Path(directory).resolve() / "mesh")
        try:
            page.refresh()
            wait()
            if not page.initialized or page.peers or page.client.worker or page.mode.currentIndex() != 0:
                raise RuntimeError("Unexpected Mesh defaults in a fresh profile.")
            page.submit.click()
            wait()
            output = page.output.toPlainText()
            if "Lily" not in output or "local" not in page.result_info.text():
                raise RuntimeError("The desktop could not run the offline Mesh sample.")
        finally:
            page.shutdown()
            if previous is None:
                os.environ.pop("BOLT_MESH_HOME", None)
            else:
                os.environ["BOLT_MESH_HOME"] = previous


def main():
    if len(sys.argv) == 3 and sys.argv[1] == "--check-install":
        return check_install(Path(sys.argv[2]))
    smoke = sys.argv[1:] == ["--smoke-test"]
    if smoke:
        os.environ["QT_QPA_PLATFORM"] = "offscreen"
    app = application()
    window = Window(smoke=smoke)
    window.show()
    if smoke:
        # No installed engine, WSL distribution or graphical session required.
        app.processEvents()
        if window.windowIcon().pixmap(32, 32).isNull() or window.run_button.isEnabled():
            return 1
        for i in range(window.pages.count()):
            window.go(i)
            app.processEvents()
        if getattr(sys, "frozen", False):
            check_mesh_page(app, window.mesh)
        window.example(1)
        if window.access.currentIndex() != 1 or window.grab().isNull():
            return 1
        engine.check_script(window.script.toPlainText())
        engine.Engine("/bin/bolt").job("alpine:demo", window.script.toPlainText(), False)
        window.close()
        return 0
    return app.exec()


if __name__ == "__main__":
    raise SystemExit(main())
