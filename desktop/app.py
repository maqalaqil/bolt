"""Bolt Desktop for Linux and Windows. No listener or remote UI."""
from __future__ import annotations

import os
import secrets
import sys
import time
from pathlib import Path

from PySide6.QtCore import QIODevice, QSaveFile, QSize, Qt, QTimer
from PySide6.QtGui import QColor, QIcon, QKeySequence, QPalette, QShortcut
from PySide6.QtWidgets import (
    QApplication, QCheckBox, QComboBox, QFileDialog, QInputDialog,
    QLineEdit, QListWidget, QMainWindow, QMessageBox, QSizePolicy,
    QSplitter, QStackedWidget,
)

import engine
import windows_runtime
from containers import ContainerPage
from style import ART, STYLE, Selector, ShellColors, box, button, editor, icon, label, line, row
from tasks import Task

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
        self.resize(1100, 760)
        self.setMinimumSize(910, 635)
        self.task = None
        self.engine = None
        self.version = ""
        self.images = {}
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
            ("Containers", "server"), ("Runtime", "settings"),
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
        self.background = button("Start container…", self.launch_service, "server", "surface")
        self.background.setToolTip("Review this script and start a detached container")
        heading.addWidget(self.background)
        heading.addWidget(self.run_button)
        heading.addWidget(self.cancel_button)
        main.addWidget(self.pages, 1)
        self.workspace()
        self.history_page()
        self.image_page()
        self.containers = ContainerPage()
        self.pages.addWidget(self.containers)
        self.containers.navigate.connect(self.go)
        self.containers.launch.connect(self.launch_service)
        self.containers.stop.connect(self.stop)
        self.containers.example.connect(self.demo_container)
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
            if engine.WINDOWS and not getattr(sys, "frozen", False):
                self.go(4)
            else:
                self.status.setText("Starting Bolt…")
                self.runtime_button.setText("Bolt Linux")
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

    def runtime_page(self):
        page, layout = box("card", 26, 14)
        self.pages.addWidget(page)
        windows = engine.WINDOWS
        packaged = getattr(sys, "frozen", False)
        layout.addWidget(label("Bolt Linux", "strong"))
        if packaged:
            detail = ("Bolt manages a private Linux environment using WSL 2. Leave the field empty to use it. "
                      "Enter a distribution name only to switch to an existing installation."
                      if windows else "The engine and Alpine image are included. Leave the field empty to use them, "
                      "or choose a trusted Bolt executable to use another installation.")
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
        layout.addWidget(label("Your first run", "strong"))
        layout.addWidget(label(
            "Open Workspace and choose Run script to try the included Alpine image. "
            "Use Images to add your own trusted root filesystem archives." if packaged else
            "Connect to a Linux engine, add Alpine in Images, then choose Run script in Workspace.",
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
            ("Containers", "Manage background containers started with Bolt Desktop or bolt run -d."),
            ("Runtime", "Choose where your Linux containers run."),
        ][index]
        self.title.setText(title)
        self.subtitle.setText(subtitle)
        self.controls()


    def controls(self):
        busy = self.task is not None
        connected = self.engine is not None
        ready = connected and bool(self.image.currentText())
        self.run_button.setVisible(self.pages.currentIndex() == 0 and not busy)
        self.cancel_button.setVisible(busy)
        self.connect_button.setEnabled(not busy)
        self.target.setEnabled(not busy)
        self.bundled.setEnabled(not busy and bool(self.target.text().strip()))
        self.image.setEnabled(not busy and bool(self.images))
        self.access.setEnabled(not busy)
        self.script.setReadOnly(busy)
        valid = self.valid()
        self.run_button.setEnabled(ready and valid and not busy)
        self.background.setVisible(self.pages.currentIndex() == 0 and not busy)
        self.background.setEnabled(ready and valid and not busy)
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
        self.containers.configure(self.engine, self.pages.currentIndex() == 3 and not busy and not self.closing,
                                  bool(self.images), valid)
        self.containers.setEnabled(not busy)
        self.restore.setEnabled(not busy and self.runs.currentRow() >= 0)
        for item in [*self.file_controls, *self.navigation, self.runtime_button]:
            item.setEnabled(not busy)
        self.copy_button.setEnabled(bool(self.last_output))
        self.clear_button.setEnabled(not busy and bool(self.outcome.text()))
        self.next_button.setVisible(not busy and not ready)
        self.next_button.setText("Import an image" if connected else "Set up runtime")
        self.image_hint.setText("Choose a tag and select Use in workspace." if self.images else
                                "Import a trusted Linux root filesystem archive with /bin/sh." if connected else
                                "Open Runtime in the sidebar to connect your engine.")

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
            self.subtitle.setText(f"{self.progress}   ·   {time.monotonic() - self.started:.1f} s")

    def cancel(self):
        if self.task and self.progress != "Setting up Windows":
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
            if isinstance(task.exception, windows_runtime.SetupRequired) and not task.runner.cancelled:
                self.connection_error(task.error)
                if dialog(self, "Enable Linux support in Windows?", task.error + "\n\n"
                          "Windows will not restart automatically.", "Enable WSL 2"):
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
        self.runtime_button.setText(self.runtime_button.fontMetrics().elidedText(self.engine.label, Qt.ElideMiddle, 135))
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
            if not old and "alpine:demo" in items:
                index = list(items).index("alpine:demo")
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

    def demo_container(self):
        image = self.image.currentText()
        if self.task or not self.engine or not image:
            return
        name = "live-demo-" + secrets.token_hex(3)
        script = ('echo "Hello from Bolt!"\nstep=1\nwhile test "$step" -le 15; do\n'
                  '  printf \'Step %02d/15    %s UTC\\n\' "$step" "$(date -u +%H:%M:%S)"\n'
                  '  sleep 1\n  step=$((step + 1))\ndone\n')
        if dialog(self, f"Run {name} on {self.engine.label}?",
                  f"{image}  ·  Read only  ·  Network off\n\n"
                  "The demo prints the time for 15 seconds. Its logs disappear on exit. "
                  "Your workspace script stays untouched.\n\n" + script, "Run demo"):
            self.change_service(self.engine.job(image, script, True, name), name)

    def launch_service(self):
        if self.task or not self.engine or not self.image.currentText() or not self.valid():
            return
        name, ok = QInputDialog.getText(self, "Start container", "Choose a unique container name")
        if not ok:
            return
        script, image = self.script.toPlainText(), self.image.currentText()
        read_only = self.access.currentIndex() == 0
        try:
            command = self.engine.job(image, script, read_only, name)
        except ValueError as error:
            dialog(self, "Check the container name", str(error))
            return
        mode = "Read only" if read_only else "Temporary writes"
        if dialog(self, f"Start {name} on {self.engine.label}?", f"{image}  ·  {mode}  ·  Network off\n"
                  "This script keeps running after you close Bolt, until it exits or you stop it.\n\n" + script,
                  "Start container"):
            self.change_service(command, name)

    def stop(self, target):
        if self.task or not self.engine or not target.id:
            return
        if dialog(self, f"Stop {target.name}?", f"{self.engine.label}  ·  {target.image}  ·  {target.id[:12]}\n"
                  "This ends the container and discards its logs and temporary files.", "Stop container"):
            self.change_service(self.engine.service("stop", target.name, target.id))

    def change_service(self, command, name=None):
        def completed(_):
            self.containers.prefer(name)
            self.go(3)
        self.begin(lambda runner: runner.run(command, 65).checked(), completed,
                   "Starting container" if name else "Stopping container")

    def help(self):
        dialog(self, "Your first run", "Open Workspace and try the included Alpine image. Use Images to import other "
               "trusted root filesystems with /bin/sh.\n\nReview the Environment script and click Run script. "
               "Choose Temporary writes if the script needs to create files. Changes disappear on exit.\n\n"
               "Only use trusted scripts. Commands may appear in process arguments. Keep secrets out of scripts and output.")

    def closeEvent(self, event):
        if self.closing and not self.task:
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
            self.containers.shutdown()
            event.accept()


def application():
    app = QApplication([sys.argv[0]])
    app.setApplicationName("Bolt")
    if sys.platform.startswith("linux"):
        app.setDesktopFileName("io.github.maqalaqil.Bolt")
    app.setStyle("Fusion")
    palette = app.style().standardPalette()
    palette.setColor(QPalette.PlaceholderText, QColor("#72877d"))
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
