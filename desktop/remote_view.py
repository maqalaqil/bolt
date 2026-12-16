"""Remote environments have their own selection, process and action scope."""
import json

from PySide6.QtCore import QProcess, Qt, QTimer
from PySide6.QtWidgets import (
    QComboBox, QDialog, QDialogButtonBox, QFormLayout, QHBoxLayout, QLabel,
    QLineEdit, QListWidget, QListWidgetItem, QPlainTextEdit, QPushButton,
    QSplitter, QVBoxLayout, QWidget,
)

import engine


def helper():
    return str(engine.APP_DIR / ("bolt-mcp.exe" if engine.WINDOWS else "engine/bolt-mcp"))


def text(value=""):
    widget = QLabel()
    widget.setTextFormat(Qt.PlainText)
    widget.setWordWrap(True)
    widget.setText(value)
    return widget


def button(title, callback):
    widget = QPushButton(title)
    widget.setAutoDefault(False)
    widget.clicked.connect(lambda: callback())
    return widget


def output():
    widget = QPlainTextEdit()
    widget.setReadOnly(True)
    widget.document().setMaximumBlockCount(3000)
    return widget


class Terminal(QDialog):
    def __init__(self, parent, target, args):
        super().__init__(parent)
        self.setWindowTitle("Bolt · Container terminal")
        self.resize(800, 490)
        box = QVBoxLayout(self)
        box.addWidget(text(target))
        self.screen = output()
        box.addWidget(self.screen)
        self.line = QLineEdit(placeholderText="Enter a shell command")
        box.addWidget(self.line)
        buttons = QHBoxLayout()
        box.addLayout(buttons)
        self.process = p = QProcess(self)
        self.line.returnPressed.connect(self.send)
        buttons.addWidget(button("Interrupt", lambda: p.write(b"\x03")))
        buttons.addStretch()
        buttons.addWidget(button("Disconnect", self.reject))
        p.readyReadStandardOutput.connect(self.receive)
        p.finished.connect(self.ended)
        p.errorOccurred.connect(lambda *_: self.ended())
        p.start(helper(), ["--remote-shell", *args])
        self.line.setFocus()

    def send(self):
        self.process.write((self.line.text() + "\n").encode())
        self.line.clear()

    def receive(self):
        value = bytes(self.process.readAllStandardOutput()).decode(errors="replace")
        self.screen.setPlainText((self.screen.toPlainText() + value)[-65536:])
        bar = self.screen.verticalScrollBar()
        bar.setValue(bar.maximum())

    def ended(self, *_):
        self.line.setEnabled(False)
        self.screen.appendPlainText("\nSession closed. Check terminal permissions if unexpected.")

    def done(self, result):
        self.process.closeWriteChannel()
        if not self.process.waitForFinished(700):
            self.process.kill()
            self.process.waitForFinished(500)
        super().done(result)


class RemoteDialog(QDialog):
    def __init__(self, parent):
        super().__init__(parent)
        self.setWindowTitle("Bolt · Environments")
        self.resize(960, 620)
        self.session = ""
        self.panel = {}
        self.follow = None
        self.pending = None
        self.proc = QProcess(self)
        self.proc.finished.connect(self.received)
        self.proc.errorOccurred.connect(self.failed)
        layout = QVBoxLayout(self)
        layout.setSpacing(12)
        self.controls = QWidget()
        top = QHBoxLayout(self.controls)
        top.setContentsMargins(0, 0, 0, 0)
        self.profiles = QComboBox()
        self.profiles.currentIndexChanged.connect(self.reset)
        top.addWidget(text("SSH environment"))
        top.addWidget(self.profiles, 1)
        top.addWidget(button("Add", self.add))
        self.forget = button("Forget", self.remove)
        top.addWidget(self.forget)
        self.connect_button = button("Connect", self.connect_host)
        top.addWidget(self.connect_button)
        layout.addWidget(self.controls)
        self.context = text()
        self.status = text()
        layout.addWidget(self.context)
        layout.addWidget(self.status)
        self.body = QWidget()
        body = QVBoxLayout(self.body)
        body.setContentsMargins(0, 0, 0, 0)
        nav = QHBoxLayout()
        self.sections = QComboBox()
        self.sections.activated.connect(lambda *_: self.refresh())
        nav.addWidget(self.sections)
        nav.addWidget(button("Refresh", self.refresh))
        self.live = button("Stop live logs", self.stop_logs)
        nav.addWidget(self.live)
        nav.addStretch()
        self.general = QHBoxLayout()
        nav.addLayout(self.general)
        body.addLayout(nav)
        split = QSplitter()
        self.items = QListWidget()
        self.items.currentRowChanged.connect(self.select)
        split.addWidget(self.items)
        self.detail = output()
        split.addWidget(self.detail)
        split.setSizes([310, 570])
        body.addWidget(split, 1)
        self.actions = QHBoxLayout()
        body.addLayout(self.actions)
        layout.addWidget(self.body, 1)
        footer = QHBoxLayout()
        footer.addWidget(button("Remote setup and permissions", self.guide))
        footer.addStretch()
        footer.addWidget(button("Close", self.reject))
        layout.addLayout(footer)
        self.timer = QTimer(self)
        self.timer.setInterval(5000)
        self.timer.timeout.connect(self.poll)
        self.reset()
        self.call("profiles")

    def guide(self):
        sheet = QDialog(self)
        sheet.setWindowTitle("Remote setup and permissions")
        sheet.resize(770, 530)
        layout = QVBoxLayout(sheet)
        body = output()
        try:
            body.setPlainText((engine.APP_DIR / "remote.md").read_text(encoding="utf-8"))
        except OSError:
            body.setPlainText("Reinstall the complete Bolt app to read the bundled guide.")
        layout.addWidget(body)
        layout.addWidget(button("Done", sheet.accept), alignment=Qt.AlignRight)
        sheet.exec()
        sheet.deleteLater()

    def reset(self, *_):
        self.stop_logs()
        self.panel = {}
        self.session = ""
        self.context.setText("Connect to a Linux host with a verified SSH key. Local containers stay separate.")
        self.status.clear()
        self.items.clear()
        self.detail.clear()
        self.body.hide()
        self.forget.setEnabled(bool(self.profiles.currentText()))
        self.connect_button.setEnabled(bool(self.profiles.currentText()))

    def stop_logs(self):
        self.timer.stop()
        self.live.hide()
        self.follow = None

    def poll(self):
        if self.follow and self.pending is None:
            self.call(self.follow["op"], self.follow["args"])

    def connect_host(self):
        self.reset()
        self.call("containers")

    def refresh(self):
        self.stop_logs()
        self.items.clear()
        self.detail.clear()
        self.call(self.sections.currentText().lower())

    def call(self, op, args=None, confirmed=False):
        if self.pending is not None:
            return
        self.pending = dict(op=op, profile=self.profiles.currentText(), args=args or {}, confirmed=confirmed)
        if self.session:
            self.pending["session"] = self.session
        self.controls.setEnabled(False)
        self.body.setEnabled(False)
        if not self.follow:
            self.status.setText("Working…")
        self.proc.start(helper(), ["--remote-client"])
        self.proc.write(json.dumps(self.pending, ensure_ascii=False).encode())
        self.proc.closeWriteChannel()

    def failed(self, *_):
        if self.pending:
            self.pending = None
            self.controls.setEnabled(True)
            self.reset()
            self.status.setText("Could not run the bundled Bolt helper.")

    def received(self, *_):
        if self.pending is None:
            return
        req, self.pending = self.pending, None
        self.controls.setEnabled(True)
        self.body.setEnabled(True)
        try:
            result = json.loads(bytes(self.proc.readAllStandardOutput()))
        except (ValueError, UnicodeError):
            result = {"error": "Invalid reply. Reconnect to check the host before retrying."}
        if "error" in result:
            self.reset()
            self.status.setText(result["error"])
        elif "profiles" in result:
            self.profiles.clear()
            self.profiles.addItems(result["profiles"])
            self.profiles.setCurrentText(req["args"].get("name", req["profile"]))
            self.reset()
        elif "message" in result:
            if req["confirmed"]:
                self.refresh()
                self.notice = result["message"]
            else:
                self.status.setText("Live logs · Refreshing every 5 seconds" if self.follow else "Project status")
                self.detail.setPlainText(result["message"] or "No output yet.")
                self.detail.verticalScrollBar().setValue(self.detail.verticalScrollBar().maximum())
        else:
            self.panel = result
            self.session = result["session"]
            self.context.setText(("PRODUCTION · Changes need approval   |   " if result["production"] else "") +
                                 result["context"])
            self.status.setText(getattr(self, "notice", "") or f'{len(result["rows"])} items')
            self.notice = ""
            self.sections.clear()
            self.sections.addItems([x.capitalize() for x in result["sections"]])
            self.sections.setCurrentText(req["op"].capitalize())
            self.buttons(self.general, result["actions"])
            self.items.clear()
            self.buttons(self.actions, [])
            for item in result["rows"]:
                suffix = "\n" + item["detail"].split("  ·  ")[1] if req["op"] == "containers" else ""
                self.items.addItem(QListWidgetItem(item["title"] + suffix))
            self.body.show()
            if self.items.count():
                self.items.setCurrentRow(0)
            else:
                self.detail.setPlainText("No items in this environment.")

    def buttons(self, layout, actions):
        while layout.count():
            layout.takeAt(0).widget().deleteLater()
        for a in actions:
            layout.addWidget(button(a["title"], lambda action=a: self.act(action)))

    def select(self, index):
        self.stop_logs()
        if index >= 0:
            item = self.panel["rows"][index]
            self.detail.setPlainText(item["detail"])
            self.buttons(self.actions, item["actions"])
        else:
            self.buttons(self.actions, [])

    def form(self, title, message, fields, defaults=None):
        sheet = QDialog(self)
        sheet.setWindowTitle(title)
        sheet.setMinimumWidth(510)
        layout = QFormLayout(sheet)
        if len(message) > 350:
            body = output()
            body.setPlainText(message)
            layout.addRow(body)
        else:
            layout.addRow(text(message))
        inputs = {}
        for field in fields:
            widget = QPlainTextEdit() if field == "script" else QLineEdit((defaults or {}).get(field, ""))
            inputs[field] = widget
            layout.addRow({"key": "Key in ~/.ssh", "environment": "Expected environment",
                           "name": "Name"}.get(field, field.capitalize()), widget)
        buttons = QDialogButtonBox(QDialogButtonBox.Cancel)
        accept = buttons.addButton(title, QDialogButtonBox.AcceptRole)
        accept.setAutoDefault(False)
        buttons.button(QDialogButtonBox.Cancel).setDefault(True)
        buttons.accepted.connect(sheet.accept)
        buttons.rejected.connect(sheet.reject)
        layout.addRow(buttons)
        if sheet.exec():
            return {k: v.toPlainText() if k == "script" else v.text() for k, v in inputs.items()}
        return None

    def add(self):
        self.stop_logs()
        fields = ["name", "environment", "host", "port", "user", "key"]
        values = self.form("Save profile", "Use a unique profile name and the environment ID from your administrator. "
                           "Verify the host in ~/.ssh/known_hosts first. Enter only the key filename.",
                           fields, {"port": "22", "key": "id_ed25519"})
        if values:
            self.call("save", values)

    def remove(self):
        self.stop_logs()
        if self.form("Forget", "Remove local profile " + self.profiles.currentText() + "? The SSH key stays on disk.", []) is not None:
            self.call("forget", confirmed=True)

    def act(self, action):
        self.stop_logs()
        op, args = action["op"], dict(action["args"])
        if action["confirm"]:
            info = self.context.text() + "\n"
            if not action["fields"]:
                item = self.panel["rows"][self.items.currentRow()]
                info += item["title"] + "\n" + item["detail"] + "\n"
            info += json.dumps(args, ensure_ascii=False)
            if op == "approve":
                info += "\nThis executes the exact request immediately."
            values = self.form(action["title"], info, action["fields"])
            if values is None:
                return
            args.update(values)
        if op == "terminal":
            term = Terminal(self, info, [self.profiles.currentText(), self.session, args["id"]])
            term.exec()
            term.deleteLater()
            return
        if op in ("logs", "serviceLogs"):
            self.follow = action
            self.live.show()
            self.timer.start()
        self.call(op, args, action["confirm"])

    def done(self, result):
        self.stop_logs()
        self.pending = None
        if self.proc.state() != QProcess.NotRunning:
            self.proc.kill()
            self.proc.waitForFinished(500)
        super().done(result)
