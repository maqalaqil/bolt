"""Review an independent background job without touching the script editor."""
from __future__ import annotations

import json
import secrets

from PySide6.QtCore import QSignalBlocker, Qt
from PySide6.QtWidgets import QCheckBox, QComboBox, QDialog, QLineEdit, QVBoxLayout

import engine
from style import Selector, ShellColors, button, editor, label, line, row
from tasks import Task
from launch_settings import LaunchSettings, NETWORKS
from preferences import section, tabs, restart_picker, picker, DEFAULTS

KEEP_RUNNING = 'echo "Hello from Bolt!"\nwhile true; do date -u; sleep 5; done'


class RunDialog(QDialog):
    def __init__(self, parent, runtime, images, selected, script=None, read_only=True):
        super().__init__(parent)
        self.runtime, self.images = runtime, dict(images)
        self.worker = None
        self.closing = False
        self.prefer_custom = script is not None
        self.inspected = None
        self.problem = ""
        self.setWindowTitle("Run container")
        self.setMinimumSize(520, 470)
        self.resize(640, 642)
        layout = QVBoxLayout(self)
        layout.setContentsMargins(25, 22, 25, 22)
        layout.setSpacing(10)
        layout.addWidget(label("Run container", "dialogTitle"))
        location = label("", "caption")
        location.setText("Native CLI   ·   " + location.fontMetrics().elidedText(runtime.label, Qt.ElideMiddle, 310))
        location.setToolTip(runtime.label)
        layout.addWidget(location)
        outer = layout
        self.tabs = tabs(outer)
        self.tabs.tabBar().setStyleSheet("""
            QTabBar::tab { padding:9px 7px; font-size:13px; }
            QTabBar::tab:selected { color:#006f52; border-color:#006f52; }
        """)
        layout = section(self.tabs, "General", form=False)
        prefs = getattr(parent, "prefs", DEFAULTS)
        self.image = Selector()
        self.image.setAccessibleName("Image")
        self.image.setSizeAdjustPolicy(QComboBox.AdjustToMinimumContentsLengthWithIcon)
        self.image.setMinimumContentsLength(12)
        self.image.addItems(list(images))
        self.image.setCurrentText(selected)
        layout.addWidget(label("Image", "strong"))
        layout.addWidget(self.image)
        self.name = QLineEdit()
        self.name.setAccessibleName("Container name")
        self.name.setPlaceholderText("Unique container name")
        self.suffix = secrets.token_hex(3)
        self.generated = ""
        layout.addWidget(label("Container name", "strong"))
        layout.addWidget(self.name)
        self.mode = Selector()
        self.mode.setAccessibleName("Command")
        layout.addWidget(label("Command", "strong"))
        layout.addWidget(self.mode)
        self.explanation = label("Print a greeting, then the UTC time every five seconds. "
                                 "The image needs /bin/sh, date and sleep.", "caption", True)
        layout.addWidget(self.explanation)
        self.preview = editor("Image command arguments")
        self.preview.setReadOnly(True)
        self.preview.setObjectName("command")
        self.preview.setFixedHeight(82)
        layout.addWidget(self.preview)
        self.command = editor("Custom shell command")
        self.command.setTabChangesFocus(True)
        self.command.setFixedHeight(115)
        self.command.setObjectName("command")
        self.command.setPlaceholderText("Enter a shell command to run inside the container")
        self.syntax = ShellColors(self.command.document())
        self.command.setPlainText(script or "")
        layout.addWidget(self.command)
        self.read_only = QCheckBox("Read-only filesystem")
        self.read_only.setChecked(read_only)
        self.read_only.setToolTip("Uncheck to allow temporary writes. Changes disappear when the container exits.")
        layout.addWidget(self.read_only)
        layout.addStretch()
        self.fields = {}
        def field(form, key, title, hint, multi=False):
            widget = editor(title) if multi else QLineEdit()
            widget.setAccessibleName(title)
            widget.setPlaceholderText(hint)
            if multi:
                widget.setObjectName("command")
                widget.setTabChangesFocus(True)
                widget.setFixedHeight(90)
            form.addRow(title, widget)
            self.fields[key] = widget

        process = section(self.tabs, "Process")
        field(process, "hostname", "Hostname", "bolt")
        field(process, "user", "User and group", "Image default or user:group")
        field(process, "cwd", "Working directory", "/app")
        field(process, "env", "Environment", "MODE=production\nPORT=8080", True)
        process.addRow(label("One NAME=value per line. Avoid secrets. Arguments may be visible to local processes.", "caption", True))
        self.secure = QCheckBox("Prevent programs from gaining new privileges")
        process.addRow(self.secure)
        net = section(self.tabs, "Network & storage")
        self.network = picker(["Offline", "Loopback", "Bridge", "Outbound (slirp)"])
        net.addRow("Network", self.network)
        field(net, "ports", "TCP ports", "8080:80\n5432", True)
        net.addRow(label("One host:container mapping per line. Omit the host port to choose a free one. "
                         "Ports bind to Linux localhost. Bridge and outbound modes require Linux networking tools.", "caption", True))
        field(net, "mounts", "Volumes and binds", "data:/mnt\n/srv/files:/opt:ro", True)
        net.addRow(label("One source:/target per line. A name creates or reuses a persistent volume. "
                         "Absolute paths share Linux or WSL directories. Add :ro to prevent writes. "
                         "On read-only roots, target directories must already exist.", "caption", True))
        limits = section(self.tabs, "Resources")
        field(limits, "scratch", "Writable layer (MiB)", "128")
        if prefs["scratch"] != 128:
            self.fields["scratch"].setText(str(prefs["scratch"]))
        self.fields["scratch"].setDisabled(read_only)
        self.read_only.toggled.connect(self.fields["scratch"].setDisabled)
        field(limits, "cpus", "CPU cores", "No limit")
        field(limits, "memory", "Memory (MiB)", "No limit")
        field(limits, "pids", "Task limit", "No limit")
        limits.addRow(label("CPU, memory and task quotas require delegated cgroup v2 controllers. "
                            "If unavailable, the launch fails. The writable layer applies only to temporary writes.", "caption", True))
        lifecycle = section(self.tabs, "Lifecycle")
        self.restart = restart_picker(prefs["restart"])
        lifecycle.addRow("Restart policy", self.restart)
        lifecycle.addRow(label("Use on-failure:3 for three retries. Stopping explicitly ends the container.", "caption", True))
        field(lifecycle, "health", "Health command", "test -f /tmp/ready")
        field(lifecycle, "interval", "Interval (seconds)", "Engine default")
        field(lifecycle, "retries", "Failure threshold", "Engine default")
        lifecycle.addRow(label("The command runs via /bin/sh inside the container. An unhealthy status alone does not restart it.", "caption", True))
        layout = outer
        self.feedback = label("", "validationError", True)
        layout.addWidget(self.feedback)
        line(layout)
        self.summary = label("", "strong", True)
        layout.addWidget(self.summary)
        layout.addWidget(label("Closing Bolt leaves the service running. Stop discards temporary files and logs. "
                               "Named volumes and bind mounts keep their data.", "caption", True))
        actions = row(layout)
        actions.addStretch()
        self.cancel = button("Cancel", self.reject, kind="surface")
        self.run = button("  Run", self.accept, "play", "runContainer", "#ffffff")
        # A carriage return while editing a name must never start a process.
        for item in (self.cancel, self.run):
            item.setAutoDefault(False)
            actions.addWidget(item)
        for widget in self.fields.values():
            widget.textChanged.connect(self.validate)
        self.restart.currentTextChanged.connect(self.validate)
        self.network.currentIndexChanged.connect(self.validate)
        self.read_only.toggled.connect(self.validate)
        self.name.textChanged.connect(self.validate)
        self.command.textChanged.connect(self.validate)
        self.image.currentTextChanged.connect(self.choose_image)
        self.mode.currentIndexChanged.connect(self.change_mode)
        self.choose_image(self.image.currentText())
        self.name.selectAll()
        self.name.setFocus()

    def choose_image(self, tag):
        if self.name.text() == self.generated:
            self.generated = f"{tag.split(':')[0][:48]}-{self.suffix}"
            self.name.setText(self.generated)
        self.image.setToolTip(tag)
        self.inspected = None
        self.image_args = None
        self.problem = ""
        self.preview.clear()
        with QSignalBlocker(self.mode):
            self.mode.clear()
            self.mode.addItem("Reading image settings…")
        self.mode.setEnabled(False)
        self.change_mode()
        if self.worker:
            # Serialise lookups. A result for an earlier selection cannot
            # re-enable Run, even if the user switches A → B → A.
            self.worker.runner.cancel()
            return
        self.inspect()

    def inspect(self):
        tag = self.image.currentText()
        if tag not in self.images:
            self.problem = "Choose a local image."
            self.validate()
            return
        self.worker = Task(lambda run: self.runtime.image_command(run, tag, self.images[tag]), None)
        self.worker.finished.connect(self.loaded)
        self.worker.start()

    def loaded(self):
        task, self.worker = self.worker, None
        task.deleteLater()
        if self.closing:
            return
        if task.runner.cancelled:
            self.inspect()
            return
        self.problem = task.error[:250]
        with QSignalBlocker(self.mode):
            self.mode.clear()
            if task.error:
                self.mode.addItem("Image unavailable")
            else:
                self.inspected = self.image.currentText()
                self.image_args = task.result
                if task.result:
                    # Show exact argument boundaries. Only the tag goes to the
                    # engine, which applies these settings without shell parsing.
                    self.preview.setPlainText(json.dumps(task.result, ensure_ascii=False))
                    self.mode.addItem("Image command", "image")
                self.mode.addItem("Keep running", "keep")
                self.mode.addItem("Custom command", "custom")
                if self.prefer_custom:
                    self.mode.setCurrentIndex(self.mode.findData("custom"))
        self.mode.setEnabled(not task.error)
        self.change_mode()

    def change_mode(self):
        custom = self.mode.currentData() == "custom"
        if self.mode.currentData():
            self.prefer_custom = custom
        self.command.setVisible(custom)
        self.preview.setVisible(self.mode.currentData() == "image")
        self.explanation.setVisible(self.mode.currentData() == "keep")
        self.validate()
        if custom:
            self.command.setFocus()

    def options(self):
        return LaunchSettings(restart=self.restart.currentText(), network=NETWORKS[self.network.currentIndex()],
                              no_new_privileges=self.secure.isChecked(),
                              **{k: (w.text() if isinstance(w, QLineEdit) else w.toPlainText())
                                 for k, w in self.fields.items()})

    def script(self):
        if self.mode.currentData() == "image":
            return None
        return self.command.toPlainText() if self.mode.currentData() == "custom" else KEEP_RUNNING

    def validate(self):
        options = self.options()
        mode = "Read-only root" if self.read_only.isChecked() else "Temporary writes"
        ports = sum(bool(value.strip()) for value in options.ports.splitlines())
        mounts = sum(bool(value.strip()) for value in options.mounts.splitlines())
        self.summary.setText(f"{self.network.currentText()}   ·   {mode}   ·   "
                             f"{ports} port{'s' if ports != 1 else ''}   ·   {mounts} mount{'s' if mounts != 1 else ''}")
        try:
            engine.valid_name(self.name.text())
            if self.script() is not None:
                engine.check_script(self.script())
            options.arguments(self.read_only.isChecked())
            message = self.problem
        except ValueError as error:
            message = str(error)
        self.feedback.setText(message)
        self.feedback.setVisible(bool(message))
        ready = not message and self.inspected == self.image.currentText() and bool(self.mode.currentData())
        self.run.setEnabled(ready)
        return ready

    def accept(self):
        if self.validate():
            super().accept()

    def done(self, result):
        self.closing = True
        if self.worker:
            self.worker.runner.cancel()
            self.worker.wait()
        super().done(result)
