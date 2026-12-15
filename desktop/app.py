"""Bolt Desktop for Linux and Windows. No listener or remote UI."""
from __future__ import annotations

import os
import sys
import time
from pathlib import Path

from PySide6.QtCore import QIODevice, QSaveFile, QSize, Qt, QThread, QTimer
from PySide6.QtGui import QColor, QIcon, QKeySequence, QPalette, QShortcut
from PySide6.QtWidgets import (
    QApplication, QCheckBox, QComboBox, QFileDialog, QFrame, QHBoxLayout, QInputDialog,
    QLineEdit, QListWidget, QMainWindow, QMessageBox, QPlainTextEdit, QSizePolicy,
    QSplitter, QStackedWidget, QVBoxLayout, QWidget,
)

import engine
from style import ART, STYLE, ShellColors, button, code_font, icon, label

EXAMPLES = [
    ("Environment", "chip", True, '# Inspect the Linux container\necho "Hello from Bolt!"\nuname -sm\nid\n'),
    ("Temporary file", "file", False, '# This file lasts for one run\necho "Temporary data" > /tmp/bolt-example\ncat /tmp/bolt-example\n'),
    ("Clean filesystem", "layers", True, '# Run after the temporary file example\ntest ! -e /tmp/bolt-example\necho "Clean filesystem confirmed"\n'),
    ("Exit codes", "alert", True, '# A nonzero status marks a failed job\necho "Example error" >&2\nexit 37\n'),
]


def box(name="", margin=0, spacing=0, *, horizontal=False):
    widget = QWidget()
    widget.setObjectName(name)
    layout = (QHBoxLayout if horizontal else QVBoxLayout)(widget)
    layout.setContentsMargins(*((margin,) * 4 if isinstance(margin, int) else margin))
    layout.setSpacing(spacing)
    return widget, layout


def row(parent, spacing=10):
    widget, layout = box(spacing=spacing, horizontal=True)
    parent.addWidget(widget)
    return layout


def line(layout, dark=False):
    rule = QFrame()
    rule.setObjectName("screenLine" if dark else "line")
    rule.setFixedHeight(1)
    layout.addWidget(rule)


def editor(name, *, output=False):
    view = QPlainTextEdit()
    view.setAccessibleName(name)
    view.setFont(code_font())
    view.setReadOnly(output)
    if output:
        view.setObjectName("screen")
        palette = view.palette()
        palette.setColor(QPalette.PlaceholderText, QColor("#b0cac0"))
        view.setPalette(palette)
    view.setMinimumHeight(80)
    return view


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


class Task(QThread):
    def __init__(self, operation, callback):
        super().__init__()
        self.operation, self.callback = operation, callback
        self.runner = engine.Runner()
        self.result = None
        self.error = ""

    def run(self):
        try:
            self.result = self.operation(self.runner)
        except Exception as exc:
            # Surface I/O, transport and decoding failures on the GUI thread.
            self.error = str(exc) or type(exc).__name__


class Window(QMainWindow):
    def __init__(self, *, smoke=False):
        super().__init__()
        self.setWindowTitle("Bolt")
        self.setWindowIcon(QIcon(str(ART)))
        self.resize(1100, 760)
        self.setMinimumSize(910, 635)
        self.task = None
        self.engine = None
        self.version = ""
        self.images, self.services = {}, {}
        self.history = []
        self.closing = False
        self.dirty = False
        self.last_output = ""
        self.navigation = []
        self.file_controls = []
        self.pages = QStackedWidget()
        root, horizontal = box(horizontal=True)
        self.setCentralWidget(root)
        rail, sidebar = box("rail", (15, 23, 15, 16), 5)
        rail.setFixedWidth(223)
        horizontal.addWidget(rail)
        self.body, main = box(margin=(25, 22, 25, 17), spacing=18)
        horizontal.addWidget(self.body, 1)
        brand = row(sidebar, 7)
        mark = label("")
        mark.setPixmap(self.windowIcon().pixmap(44, 44))
        brand.addWidget(mark)
        brand.addWidget(label("Bolt", "brand"))
        brand.addStretch()
        sidebar.addSpacing(15)
        for n, (title, glyph) in enumerate([
            ("Workspace", "terminal"), ("Run history", "clock"), ("Images", "box"),
            ("Services", "server"), ("Runtime", "settings"),
        ]):
            item = button("  " + title, lambda i=n: self.go(i), glyph, "railButton")
            item.setCheckable(True)
            item.setIconSize(QSize(18, 18))
            self.navigation.append(item)
            sidebar.addWidget(item)
            QShortcut(QKeySequence(f"Ctrl+{n+1}"), self, activated=lambda i=n: self.go(i))
        sidebar.addSpacing(20)
        caption = label("STARTER SCRIPTS", "section")
        caption.setContentsMargins(12, 0, 0, 6)
        sidebar.addWidget(caption)
        for i, (title, glyph, _, _) in enumerate(EXAMPLES):
            item = button("  " + title, lambda n=i: self.example(n), glyph, "railButton", "#648178")
            sidebar.addWidget(item)
            self.file_controls.append(item)
        sidebar.addStretch()
        sidebar.addWidget(button("  Quick start", self.help, "book", "railButton"))
        self.runtime_button = button("Set up runtime", lambda: self.go(4), "server", "surface")
        sidebar.addWidget(self.runtime_button)
        self.status = label("Waiting for connection", "caption")
        self.status.setContentsMargins(8, 4, 0, 0)
        sidebar.addWidget(self.status)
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
        heading.addWidget(self.run_button)
        heading.addWidget(self.cancel_button)
        main.addWidget(self.pages, 1)
        self.workspace()
        self.history_page()
        self.image_page()
        self.service_page()
        self.runtime_page()
        self.go(0)
        self.example(0)
        self.timer = QTimer(self)
        self.timer.setInterval(200)
        self.timer.timeout.connect(self.elapsed)
        for keys, slot in [("Ctrl+Return", self.run_script), ("Ctrl+Enter", self.run_script),
                           ("Ctrl+.", self.cancel), ("Ctrl+O", self.open_file),
                           ("Ctrl+N", self.new_file), ("Ctrl+S", self.save_file), ("F1", self.help)]:
            QShortcut(QKeySequence(keys), self, activated=slot)
        if not smoke:
            if engine.WINDOWS:
                self.go(4)
            else:
                QTimer.singleShot(0, self.connect_engine)

    def workspace(self):
        page, layout = box(spacing=13)
        self.pages.addWidget(page)
        bar = row(layout)
        bar.addWidget(label("Image", "strong"))
        self.image = QComboBox()
        self.image.setAccessibleName("Container image")
        self.image.setSizeAdjustPolicy(QComboBox.AdjustToMinimumContentsLengthWithIcon)
        self.image.setMinimumContentsLength(10)
        self.image.setPlaceholderText("Choose a local image")
        self.image.currentTextChanged.connect(self.clear_output)
        bar.addWidget(self.image, 1)
        bar.addSpacing(10)
        bar.addWidget(label("Files", "strong"))
        self.access = QComboBox()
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
        self.copy_button = button("Copy", self.copy_output, "copy", "screen", "#bfd5cb")
        self.clear_button = button("Clear", self.clear_output, "trash", "screen", "#bfd5cb")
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
        page, layout = box("card", 17, 12)
        self.pages.addWidget(page)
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
        self.details = editor("Selected script and output", output=True)
        layout.addWidget(self.details, 1)
        self.restore = button("Use script", self.use_record, "code", "surface")
        layout.addWidget(self.restore, 0, Qt.AlignRight)
        self.select_run(-1)

    def image_page(self):
        page, layout = box("card", 18, 12)
        self.pages.addWidget(page)
        bar = row(layout)
        bar.addWidget(label("Local images", "strong"))
        bar.addStretch()
        self.refresh_images = button("Refresh", self.connect_engine, "refresh")
        self.import_button = button("Import archive", self.import_image, "plus", "surface")
        self.starter = button("Get Alpine", self.get_alpine, "save", "surface")
        bar.addWidget(self.refresh_images)
        bar.addWidget(self.import_button)
        bar.addWidget(self.starter)
        self.empty_images, empty = box(spacing=12)
        empty.addStretch()
        art = label("")
        art.setPixmap(icon("box", "#18825f").pixmap(47, 47))
        empty.addWidget(art, 0, Qt.AlignCenter)
        empty.addWidget(label("Start with a Linux image", "strong"), 0, Qt.AlignCenter)
        self.intro = label("", "caption", True)
        self.intro.setAlignment(Qt.AlignCenter)
        empty.addWidget(self.intro)
        self.first_image = button("Set up runtime", self.first_step, kind="primary")
        empty.addWidget(self.first_image, 0, Qt.AlignCenter)
        empty.addStretch()
        layout.addWidget(self.empty_images, 1)
        self.image_list = QListWidget()
        self.image_list.setAccessibleName("Local images")
        self.image_list.itemDoubleClicked.connect(lambda _: self.choose_image())
        self.image_list.currentRowChanged.connect(lambda _: self.controls())
        layout.addWidget(self.image_list, 1)
        self.image_hint = label("", "caption", True)
        layout.addWidget(self.image_hint)
        self.use_image = button("Use in workspace", self.choose_image, "terminal", "surface")
        layout.addWidget(self.use_image, 0, Qt.AlignRight)

    def service_page(self):
        page, layout = box("card", 18, 12)
        self.pages.addWidget(page)
        bar = row(layout)
        bar.addWidget(label("Detached jobs", "strong"))
        bar.addStretch()
        self.refresh_services = button("Refresh", self.list_services, "refresh")
        self.start_service = button("Start service…", self.launch_service, "plus", "surface")
        bar.addWidget(self.refresh_services)
        bar.addWidget(self.start_service)
        self.service_list = QListWidget()
        self.service_list.setAccessibleName("Detached jobs")
        self.service_list.currentRowChanged.connect(self.select_service)
        layout.addWidget(self.service_list, 1)
        self.service_hint = label("Choose a service to read its logs.", "caption", True)
        layout.addWidget(self.service_hint)
        self.logs = editor("Service logs", output=True)
        layout.addWidget(self.logs, 1)
        self.stop_service = button("Stop service…", self.stop, "stop", "surface", "#a83640")
        layout.addWidget(self.stop_service, 0, Qt.AlignRight)

    def runtime_page(self):
        page, layout = box("card", 26, 14)
        self.pages.addWidget(page)
        windows = engine.WINDOWS
        layout.addWidget(label("Connect to WSL 2" if windows else "Linux engine", "strong"))
        layout.addWidget(label(
            "Connect starts the selected Linux distribution. Leave the field empty to use your WSL default."
            if windows else "Bolt looks for an installed Linux CLI first, then the bundled engine. To override it, choose a trusted executable.",
            "caption", True))
        bar = row(layout)
        self.target = QLineEdit()
        self.target.setAccessibleName("WSL distribution" if windows else "Linux Bolt path")
        self.target.setPlaceholderText("Default distribution" if windows else "Automatic detection")
        self.target.returnPressed.connect(self.connect_engine)
        bar.addWidget(self.target, 1)
        if not windows:
            bar.addWidget(button("Browse…", self.browse_engine, "open"))
        self.connect_button = button("Connect", self.connect_engine, kind="primary")
        bar.addWidget(self.connect_button)
        self.bundled = QCheckBox("Use bundled engine in WSL for this session")
        if windows and engine.BUNDLED.is_file():
            layout.addWidget(self.bundled)
        else:
            self.bundled.hide()
        self.connection_info = label("", "caption", True)
        self.connection_info.setTextInteractionFlags(Qt.TextSelectableByMouse)
        layout.addWidget(self.connection_info)
        line(layout)
        layout.addWidget(label("Set up your first image", "strong"))
        layout.addWidget(label(
            "1.  Connect as a regular Linux user with rootless containers enabled.\n\n"
            "2.  Open Images and choose Get Alpine, or import a trusted Linux archive with /bin/sh.\n\n"
            "3.  Choose the image, review the Environment starter script, then select Run script.",
            "caption", True))
        self.show_images = button("Open Images", lambda: self.go(2), "box", "surface")
        layout.addWidget(self.show_images, 0, Qt.AlignLeft)
        layout.addStretch()
        layout.addWidget(label("Only run trusted scripts and images. Scripts can appear in process arguments.", "small", True))

    def go(self, index):
        if self.task:
            return
        self.pages.setCurrentIndex(index)
        for i, item in enumerate(self.navigation):
            item.setChecked(i == index)
        title, subtitle = [
            ("Run a script", "Try a starter script or write your own shell commands."),
            ("Run history", "The last 20 runs stay in memory until you clear them or quit."),
            ("Images", "Choose the filesystem your next job will start from."),
            ("Services", "Manage background jobs started with the Bolt CLI or this window."),
            ("Runtime", "Choose where your Linux containers run."),
        ][index]
        self.title.setText(title)
        self.subtitle.setText(subtitle)
        self.controls()
        if index == 3:
            self.list_services()

    def controls(self):
        busy = self.task is not None
        connected = self.engine is not None
        ready = connected and bool(self.image.currentText())
        self.run_button.setVisible(self.pages.currentIndex() == 0 and not busy)
        self.cancel_button.setVisible(busy)
        self.connect_button.setEnabled(not busy)
        self.target.setEnabled(not busy)
        self.bundled.setEnabled(not busy)
        self.image.setEnabled(not busy and bool(self.images))
        self.access.setEnabled(not busy)
        self.script.setReadOnly(busy)
        valid = self.valid()
        self.run_button.setEnabled(ready and valid and not busy)
        self.import_button.setEnabled(connected and not busy)
        self.starter.setVisible(bool(self.images) and "alpine:demo" not in self.images)
        self.starter.setEnabled(connected and not busy)
        self.empty_images.setVisible(not self.images)
        self.image_list.setVisible(bool(self.images))
        self.image_hint.setVisible(bool(self.images))
        self.use_image.setVisible(bool(self.images))
        self.first_image.setEnabled(not busy)
        self.first_image.setText("Get Alpine" if connected else "Set up runtime")
        self.intro.setText("Download a verified copy of Alpine Linux or import your own root filesystem."
                           if connected else "Connect to a Linux engine to see the images in its local store.")
        self.refresh_images.setEnabled(not busy and connected)
        self.show_images.setEnabled(connected and not busy)
        self.use_image.setEnabled(not busy and self.image_list.currentRow() >= 0)
        self.start_service.setEnabled(not busy and ready and valid)
        self.refresh_services.setEnabled(not busy and connected)
        self.stop_service.setEnabled(not busy and self.service_list.currentRow() >= 0)
        self.restore.setEnabled(not busy and self.runs.currentRow() >= 0)
        for item in [*self.file_controls, *self.navigation, self.service_list, self.runtime_button]:
            item.setEnabled(not busy)
        self.copy_button.setEnabled(bool(self.last_output))
        self.clear_button.setEnabled(not busy and bool(self.outcome.text()))
        self.next_button.setVisible(not busy and not ready)
        self.next_button.setText("Import an image" if connected else "Set up runtime")
        self.image_hint.setText("Choose a tag and select Use in workspace." if self.images else
                                "Import a trusted Linux root filesystem archive with /bin/sh." if connected else
                                "Open Runtime in the sidebar to connect your engine.")
        if not connected:
            self.service_hint.setText("Connect your engine in Runtime to see services.")

    def begin(self, operation, callback, message):
        if self.task:
            return
        self.task = Task(operation, callback)
        self.task.finished.connect(self.finished)
        self.started = time.monotonic()
        self.progress = message
        self.cancel_button.setEnabled(True)
        self.controls()
        self.elapsed()
        self.timer.start()
        self.task.start()

    def elapsed(self):
        if self.task:
            self.subtitle.setText(f"{self.progress}   ·   {time.monotonic() - self.started:.1f} s")

    def cancel(self):
        if self.task:
            self.cancel_button.setEnabled(False)
            self.task.runner.cancel()

    def finished(self):
        task, self.task = self.task, None
        self.timer.stop()
        self.controls()
        if self.closing:
            self.close()
            return
        if task.error:
            self.subtitle.setText("Could not complete the request.")
            if self.progress == "Connecting":
                self.connection_error(task.error)
            else:
                if self.progress == "Running script":
                    self.clear_output()
                dialog(self, "Command interrupted" if task.runner.cancelled else "Could not finish", task.error)
        else:
            task.callback(task.result)
        task.deleteLater()

    def connect_engine(self):
        if self.task:
            return
        location = self.target.text().strip()
        bundled = self.bundled.isChecked()
        self.service_list.clear()
        self.logs.clear()
        self.services = {}
        self.connection_info.setText("Checking the engine and local images…")
        self.begin(lambda runner: engine.connect(runner, location, bundled), self.connected, "Connecting")

    def connected(self, data):
        self.engine, self.version, items = data
        self.set_images(items)
        self.runtime_button.setText(self.engine.label)
        self.runtime_button.setToolTip(self.engine.cli)
        self.status.setText(self.version)
        self.connection_info.setText(f"Connected to {self.engine.label}   ·   {self.version}\n{self.engine.cli}")
        self.go(0 if items else 2)

    def connection_error(self, message):
        self.engine = None
        self.version = ""
        self.set_images({})
        self.runtime_button.setText("Set up runtime")
        self.status.setText("Not connected")
        self.connection_info.setText(message[:400])
        self.go(4)

    def set_images(self, items, select=None):
        old = select or self.image.currentText()
        self.images = items
        self.image.clear()
        self.image.addItems(list(items))
        self.image_list.clear()
        self.image_list.addItems([f"{tag}     ·     {digest[:19]}…" for tag, digest in items.items()])
        if items:
            index = list(items).index(old) if old in items else 0
            self.image.setCurrentIndex(index)
            self.image_list.setCurrentRow(index)
        self.controls()
        self.clear_output()

    def choose_image(self):
        if self.task or self.image_list.currentRow() < 0:
            return
        self.image.setCurrentIndex(self.image_list.currentRow())
        self.go(0)

    def next_step(self):
        if self.engine:
            self.import_image()
        else:
            self.go(4)

    def first_step(self):
        if self.engine:
            self.get_alpine()
        else:
            self.go(4)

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
        self.go(0)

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
        self.go(0)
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
        if self.task or self.pages.currentIndex() != 0 or not self.run_button.isEnabled():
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
        self.history.insert(0, (self.name, image, read_only, text, result.text, state, self.engine))
        del self.history[20:]
        self.filter_history()
        self.go(0)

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

    def list_services(self):
        if self.engine and not self.task:
            command = self.engine.arguments("ps")
            self.begin(lambda runner: engine.services(runner.run(command).checked()), self.got_services, "Refreshing services")

    def got_services(self, entries):
        self.services = entries
        self.service_list.clear()
        self.logs.clear()
        self.service_list.addItems([f"{name}   ·   PID {pid}   ·   {status}" for name, (pid, status) in entries.items()])
        self.service_hint.setText("Choose a service to read its logs." if entries else
                                  "No detached jobs. Start a service from your workspace script.")
        self.subtitle.setText("Services keep running after you close Bolt.")
        self.controls()

    def select_service(self, index):
        self.logs.clear()
        if index < 0 or self.task or not self.engine:
            self.controls()
            return
        command = self.engine.service("logs", list(self.services)[index])
        self.begin(lambda runner: runner.run(command).checked(), self.got_logs, "Reading service logs")

    def got_logs(self, text):
        self.subtitle.setText("Services keep running after you close Bolt.")
        self.logs.setPlainText(text or "No output from this service.")

    def launch_service(self):
        name, ok = QInputDialog.getText(self, "Start service", "Choose a unique service name")
        if not ok:
            return
        script, image = self.script.toPlainText(), self.image.currentText()
        read_only = self.access.currentIndex() == 0
        try:
            command = self.engine.job(image, script, read_only, name)
        except ValueError as error:
            dialog(self, "Check the service name", str(error))
            return
        mode = "Read only" if read_only else "Temporary writes"
        if dialog(self, f"Start {name} on {self.engine.label}?", f"{image}  ·  {mode}  ·  Network off\n"
                  "This job continues until it exits or you stop it.\n\n" + script, "Start service"):
            self.change_service(command)

    def stop(self):
        name = list(self.services)[self.service_list.currentRow()]
        if dialog(self, f"Stop {name}?", "This stops the current job with that name and discards its logs and temporary files.", "Stop service"):
            self.change_service(self.engine.service("stop", name))

    def change_service(self, command):
        self.begin(lambda runner: runner.run(command, 65).checked(), lambda _: self.list_services(), "Updating service")

    def help(self):
        dialog(self, "Your first run", "Connect to Linux or WSL 2 in Runtime. Open Images to import a trusted root filesystem "
               "with /bin/sh, then choose it for your workspace.\n\nReview the Environment script and click Run script. "
               "Choose Temporary writes if the script needs to create files. Changes disappear on exit.\n\n"
               "Only use trusted scripts. Commands may appear in process arguments. Keep secrets out of scripts and output.")

    def closeEvent(self, event):
        if self.closing and not self.task:
            event.accept()
        elif not self.discard():
            event.ignore()
        elif self.task:
            if dialog(self, "Cancel the active request?", "A detached service or WSL job may continue running.", "Cancel and close"):
                self.closing = True
                self.cancel()
            event.ignore()
        else:
            event.accept()


def application():
    app = QApplication([sys.argv[0]])
    app.setApplicationName("Bolt")
    app.setStyle("Fusion")
    palette = app.style().standardPalette()
    palette.setColor(QPalette.PlaceholderText, QColor("#72877d"))
    app.setPalette(palette)
    app.setStyleSheet(STYLE)
    return app


def main():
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
