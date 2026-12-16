"""Bolt Desktop Mesh. Device selection and trust decisions stay in native Qt."""
from __future__ import annotations

import json
import re
import sys

from PySide6.QtCore import Qt
from PySide6.QtWidgets import (
    QApplication, QButtonGroup, QCheckBox, QDialog, QFileDialog, QFrame, QLineEdit,
    QMessageBox, QPlainTextEdit, QScrollArea, QSizePolicy, QSpinBox, QStackedWidget,
    QVBoxLayout, QWidget,
)
from mesh_client import MeshClient, targets
from style import Selector, box, button, label, row


def field(title, placeholder=""):
    w = QLineEdit()
    w.setPlaceholderText(placeholder or title)
    w.setAccessibleName(title)
    return w


def number(title, default, maximum, suffix="", minimum=1):
    w = QSpinBox()
    w.setRange(minimum, maximum)
    w.setValue(default)
    w.setAccessibleName(title)
    w.setSuffix(suffix)
    w.setMinimumHeight(34)
    return w


def picker(name, items=()):
    w = Selector()
    w.setAccessibleName(name)
    w.setSizeAdjustPolicy(Selector.AdjustToMinimumContentsLengthWithIcon)
    w.setSizePolicy(QSizePolicy.Ignored, QSizePolicy.Fixed)
    w.addItems(items)
    return w


class MeshPage(QWidget):
    def __init__(self, parent=None, *, smoke=False):
        super().__init__(parent)
        self.client = MeshClient(self)
        self.smoke = smoke
        self.initialized = False
        self.selected = []
        self.peers = []
        root = QVBoxLayout(self)
        root.setContentsMargins(0, 0, 0, 0)
        root.setSpacing(10)
        header = row(root, 4)
        self.tabs = QButtonGroup(self)
        self.stack = QStackedWidget()
        for i, (name, construct) in enumerate([
            ("Run", self.run_page), ("Devices", self.devices_page),
            ("Share this device", self.share_page), ("Models", self.models_page),
        ]):
            tab = button(name, lambda n=i: self.stack.setCurrentIndex(n), kind="railButton")
            tab.setCheckable(True)
            self.tabs.addButton(tab, i)
            header.addWidget(tab)
            scroll = QScrollArea()
            scroll.setFrameShape(QFrame.NoFrame)
            scroll.setWidgetResizable(True)
            scroll.setStyleSheet("QScrollArea { background:transparent; }")
            content, layout = box(spacing=12)
            construct(layout)
            layout.addStretch()
            scroll.setWidget(content)
            self.stack.addWidget(scroll)
        self.tabs.button(0).setChecked(True)
        header.addStretch()
        self.refresh_button = button("Refresh", self.refresh, "refresh")
        self.cancel_button = button("Cancel", self.client.cancel, "stop")
        self.cancel_button.hide()
        header.addWidget(self.refresh_button)
        header.addWidget(self.cancel_button)
        self.indicator = label("", "status", True)
        self.indicator.hide()
        root.addWidget(self.indicator)
        self.notice = label("", "caption", True)
        self.notice.hide()
        root.addWidget(self.notice)
        root.addWidget(self.stack, 1)
        self.client.failure.connect(self.message)
        self.client.busy.connect(self.busy)
        self.client.sharing.connect(self.sharing_changed)
        self.update_mode()

    def card(self, parent, title):
        panel, layout = box("card", 16, 10)
        parent.addWidget(panel)
        layout.addWidget(label(title, "strong"))
        return layout

    def run_page(self, layout):
        work = self.card(layout, "Execution")
        self.mode = picker("Execution mode", ["This device", "Route to a worker", "Split across devices", "Container jobs"])
        self.mode.currentIndexChanged.connect(self.update_mode)
        work.addWidget(self.mode)
        self.route, routing = box(spacing=8)
        links = row(routing)
        self.destination = picker("Paired worker")
        links.addWidget(self.destination, 1)
        links.addWidget(button("Add worker", self.add_target, "plus", "surface"))
        links.addWidget(button("Clear", self.reset_route))
        self.chain = label("", "caption", True)
        routing.addWidget(self.chain)
        work.addWidget(self.route)
        self.inputs, fields = box(spacing=10)
        options = row(fields)
        self.model = picker("Local model", ["stories"])
        self.tokens = number("Token limit", 32, 512, " tokens")
        self.memory = number("Memory budget", 512, 1048576, " MiB", 65)
        for w, stretch in [(self.model, 1), (self.tokens, 0), (self.memory, 0)]:
            options.addWidget(w, stretch)
        self.prompt = QPlainTextEdit("Once upon a time")
        self.prompt.setAccessibleName("Prompt")
        self.prompt.setObjectName("command")
        self.prompt.setFixedHeight(88)
        fields.addWidget(self.prompt)
        self.gpu = QCheckBox("Require GPU on every participating device")
        fields.addWidget(self.gpu)
        work.addWidget(self.inputs)
        self.job, jobs = box(horizontal=True, spacing=8)
        self.template = field("Approved job template")
        self.replicas = number("Replicas", 1, 256, " replicas")
        jobs.addWidget(self.template, 1)
        jobs.addWidget(self.replicas)
        work.addWidget(self.job)
        actions = row(work)
        self.privacy = label("", "caption", True)
        actions.addWidget(self.privacy, 1)
        self.submit = button("Generate", self.execute, "play", "primary", "#ffffff")
        actions.addWidget(self.submit)
        result = self.card(layout, "Output")
        self.result_info = label("", "caption", True)
        self.result_info.hide()
        result.addWidget(self.result_info)
        self.output = QPlainTextEdit()
        self.output.setReadOnly(True)
        self.output.setAccessibleName("Mesh output")
        self.output.setPlaceholderText("Results appear here. The Stories sample completes short text.")
        self.output.setFixedHeight(112)
        result.addWidget(self.output)

    def devices_page(self, layout):
        me = self.card(layout, "This device’s fingerprint")
        self.pin = field("Certificate fingerprint")
        self.pin.setReadOnly(True)
        fields = row(me)
        fields.addWidget(self.pin, 1)
        fields.addWidget(button("Copy", lambda: QApplication.clipboard().setText(self.pin.text()), "copy"))
        devices = self.card(layout, "Paired devices")
        self.peer = picker("Manage device")
        devices.addWidget(self.peer)
        self.details = label("", "caption", True)
        self.details.setTextInteractionFlags(Qt.TextSelectableByMouse)
        devices.addWidget(self.details)
        self.peer.currentIndexChanged.connect(self.show_peer)
        actions = row(devices)
        actions.addWidget(button("Check status", self.probe, "refresh"))
        actions.addWidget(button("Permissions…", self.permissions, "shield"))
        actions.addStretch()
        actions.addWidget(button("Revoke…", self.revoke, "trash"))
        pair = self.card(layout, "Pair a device")
        fields = row(pair)
        self.alias = field("Device name", "studio")
        self.address = field("Private address and port", "192.168.1.20:9443")
        fields.addWidget(self.alias, 1)
        fields.addWidget(self.address, 2)
        self.remote_pin = field("Full SHA-256 fingerprint")
        pair.addWidget(self.remote_pin)
        actions = row(pair)
        actions.addWidget(label("New devices have no incoming permissions.", "caption", True), 1)
        actions.addWidget(button("Verify and pair…", self.pair, "plus", "surface"))

    def share_page(self, layout):
        share = self.card(layout, "Share compute")
        share.addWidget(label("Only devices you approve can use this worker. Loopback keeps access on this computer. For another device, enter this computer’s private IP address and port.", "caption", True))
        self.config, settings = box(spacing=10)
        self.listen = field("Listen address")
        self.listen.setText("127.0.0.1:9443")
        settings.addWidget(self.listen)
        self.shared_model = picker("Model to share", ["stories"])
        settings.addWidget(self.shared_model)
        sizes = row(settings)
        self.cpus = number("CPU slots", 1, 65536, " CPU slots")
        self.ram = number("Worker memory", 512, 1048576, " MiB", 65)
        sizes.addWidget(self.cpus)
        sizes.addWidget(self.ram)
        self.offer_gpu = QCheckBox("Share GPU for approved inference and split requests")
        settings.addWidget(self.offer_gpu)
        self.offer_jobs = QCheckBox("Enable locally configured Linux job templates")
        self.offer_jobs.setVisible(sys.platform.startswith("linux"))
        settings.addWidget(self.offer_jobs)
        share.addWidget(self.config)
        actions = row(share)
        actions.addWidget(button("Check GPU", self.gpu_info, "chip", "surface"))
        actions.addStretch()
        self.toggle = button("Start sharing…", self.toggle_worker, "server", "primary", "#ffffff")
        actions.addWidget(self.toggle)
        share.addWidget(label("Quitting Bolt stops this worker. Permissions and cached files remain on disk.", "caption", True))

    def models_page(self, layout):
        local = self.card(layout, "Model library")
        local.addWidget(label("Stories is included. Import a trusted FP32 llama2.c v0 checkpoint and its matching binary tokenizer.", "caption", True))
        local.addWidget(button("Choose checkpoint and tokenizer…", self.import_model, "open", "surface"))
        self.catalog = QPlainTextEdit()
        self.catalog.setReadOnly(True)
        self.catalog.setAccessibleName("Local model IDs")
        self.catalog.setFixedHeight(115)
        local.addWidget(self.catalog)
        transfer = self.card(layout, "Copy a model from a worker")
        self.source = picker("Source device")
        transfer.addWidget(self.source)
        self.digest = field("Verified model ID", "Full model ID from a trusted source")
        transfer.addWidget(self.digest)
        transfer.addWidget(button("Download and verify…", self.pull, "save", "surface"))

    def message(self, text):
        self.notice.setText(text)
        self.notice.setVisible(bool(text))

    def busy(self, value):
        self.cancel_button.setVisible(value)
        self.refresh_button.setVisible(not value)
        self.stack.setEnabled(not value)
        if value:
            self.message("")

    def activate(self):
        if not self.smoke and not self.initialized:
            self.refresh()

    def refresh(self):
        def identity(pin):
            self.pin.setText(pin)
            self.client.run(["peers"], self.set_peers)
        self.client.run(["init"], identity, raw=True)

    def set_peers(self, peers):
        self.initialized = True
        self.peers = peers or []
        if not all(item in self.peers for item in self.selected):
            self.reset_route()
        for box_ in [self.peer, self.source, self.destination]:
            old = box_.currentData()
            box_.clear()
            box_.addItem("Choose a paired device" if self.peers else "Pair a device in Devices first", None)
            for peer in self.peers:
                box_.addItem(peer["name"] + "  ·  " + peer["address"], peer)
            box_.setCurrentIndex(max(0, box_.findData(old)))
        self.client.run(["models"], self.set_models)

    def set_models(self, catalog):
        ids = [m for m in catalog["ids"] if m != catalog["stories"]]
        self.catalog.setPlainText("Stories  ·  " + catalog["stories"] + "\n" + "\n".join(ids))
        for combo in [self.model, self.shared_model]:
            previous = combo.currentText()
            combo.clear()
            combo.addItems(["stories", *ids])
            combo.setCurrentIndex(max(0, combo.findText(previous)))

    def update_mode(self):
        mode = self.mode.currentIndex()
        self.route.setVisible(mode != 0)
        self.job.setVisible(mode == 3)
        self.inputs.setVisible(mode != 3)
        self.submit.setText("Run jobs…" if mode == 3 else "Generate")
        self.privacy.setText(["Prompts stay on this device.", "Any selected worker can receive your prompt.",
                              "The controller relays sensitive model data in the order shown.",
                              "Each worker runs its own approved template."][mode])
        self.reset_route()

    def reset_route(self):
        self.selected = []
        self.chain.setText("Add workers in execution order.")

    def add_target(self):
        p = self.destination.currentData()
        if p and p not in self.selected:
            try:
                targets([*self.selected, p], self.mode.currentIndex() == 2)
            except ValueError as e:
                self.message(str(e))
                return
            self.selected.append(p)
            names = [x["name"] for x in self.selected]
            self.chain.setText(" → ".join(["This device", *names]) if self.mode.currentIndex() == 2 else ", ".join(names))

    def confirm(self, title, text):
        alert = QMessageBox(self)
        alert.setTextFormat(Qt.PlainText)
        alert.setWindowTitle("Bolt Mesh")
        alert.setText(title)
        alert.setInformativeText(text)
        alert.setStandardButtons(QMessageBox.Ok | QMessageBox.Cancel)
        alert.setDefaultButton(QMessageBox.Cancel)
        return alert.exec() == QMessageBox.Ok

    def execute(self):
        mode = self.mode.currentIndex()
        self.result_info.hide()
        try:
            route = targets(self.selected, mode == 2) if mode else []
        except ValueError as e:
            return self.message(str(e))
        if mode == 3:
            template = self.template.text().strip()
            if not re.fullmatch("[a-zA-Z0-9][a-zA-Z0-9_-]{0,62}", template):
                return self.message("Enter a valid template name.")
            if self.confirm("Run approved jobs?", f"{self.replicas.value()} × {template} on {self.chain.text()}"):
                self.client.run(["run", *route, "--replicas", str(self.replicas.value()), template],
                                lambda jobs: self.output.setPlainText(json.dumps(jobs, indent=2)))
            return
        body = self.prompt.toPlainText().encode()
        if not body.strip() or len(body) > 8192:
            return self.message("Enter a prompt of 1 to 8,192 UTF-8 bytes.")
        self.output.clear()
        args = ["generate", *route, "--model", self.model.currentText(), "--tokens", str(self.tokens.value()),
                "--memory", str(self.memory.value())]
        if self.gpu.isChecked():
            args.append("--gpu")
        def complete(result):
            self.result_info.setText("Completed on " + result["worker"])
            self.result_info.show()
            self.output.setPlainText(body.decode() + result["text"] if result["text"] else "End of sequence")
        self.client.run(args, complete, body)

    def show_peer(self):
        p = self.peer.currentData()
        self.details.setText((p["fingerprint"] + "\n" + (", ".join(p["grants"] or []) or "No incoming access"))
                             if p else "Select a device to manage its permissions.")

    def probe(self):
        if p := self.peer.currentData():
            def show(results):
                s = results[0]
                self.message(f"{s['os']} · {s['free_cpus']} CPU slots · {s['free_memory_mib']} MiB · "
                             f"{s.get('gpu') or 'CPU'} · {s['status_ms']} ms" if s["online"] else "Offline or status denied.")
            self.client.run(["status", *targets([p])], show)

    def pair(self):
        name, address, pin = self.alias.text().strip(), self.address.text().strip(), self.remote_pin.text().strip().lower()
        if not re.fullmatch("[a-zA-Z0-9][a-zA-Z0-9_-]{0,62}", name) or not re.fullmatch("[a-f0-9]{64}", pin):
            return self.message("Enter a valid device name and full 64-character certificate fingerprint.")
        if self.confirm("Did you verify the entire fingerprint independently?", f"{name} · {address}\n{pin}"):
            self.client.run(["pair", name, address, pin], lambda _: self.refresh())

    def permissions(self):
        p = self.peer.currentData()
        if not p:
            return
        dialog = QDialog(self)
        dialog.setWindowTitle("Incoming permissions · " + p["name"])
        layout = QVBoxLayout(dialog)
        layout.addWidget(label(p["fingerprint"], "caption"))
        checks = {}
        for grant, text in [("status", "Read worker capacity"), ("infer", "Generate text"),
                            ("shard", "Run model layers"), ("cache", "Download and keep shared models"),
                            ("jobs", "Run any approved container template")]:
            check = QCheckBox(text)
            check.setChecked(grant in (p["grants"] or []))
            checks[grant] = check
            layout.addWidget(check)
        layout.addWidget(button("Review changes…", dialog.accept, kind="surface"))
        if dialog.exec() == QDialog.Accepted:
            grants = [g for g, check in checks.items() if check.isChecked()]
            if self.confirm("Replace incoming permissions for " + p["name"] + "?", ", ".join(grants) or "No incoming access"):
                args = ["grant", p["name"], p["address"], p["fingerprint"]]
                self.client.run(args + ([",".join(grants)] if grants else []), lambda _: self.refresh())

    def revoke(self):
        if (p := self.peer.currentData()) and self.confirm("Remove " + p["name"] + "?", p["fingerprint"]):
            self.client.run(["revoke", "--pin", p["fingerprint"], p["name"]], lambda _: self.refresh())

    def gpu_info(self):
        self.client.run(["gpu"], lambda info: self.message(info["name"] or info["error"]))

    def sharing_changed(self, status):
        self.indicator.setVisible(bool(status))
        self.indicator.setText(status)
        self.toggle.setText("Stop sharing" if status else "Start sharing…")
        self.config.setEnabled(not status)

    def toggle_worker(self):
        if self.client.worker:
            self.client.stop_worker()
            return
        address = self.listen.text().strip()
        args = ["--listen", address, "--cpus", str(self.cpus.value()), "--memory", str(self.ram.value()),
                "--share", self.shared_model.currentText()]
        if self.offer_gpu.isChecked():
            args.append("--gpu")
        if sys.platform.startswith("linux") and self.offer_jobs.isChecked():
            args.append("--jobs")
        if self.confirm("Share with permitted devices?", f"{address} · {self.shared_model.currentText()}\n"
                        f"{self.cpus.value()} slots · {self.ram.value()} MiB · "
                        + ("GPU" if "--gpu" in args else "CPU") + (" · Jobs" if "--jobs" in args else "")):
            self.client.start_worker(args)

    def import_model(self):
        weights, _ = QFileDialog.getOpenFileName(self, "Choose trusted checkpoint")
        if weights:
            vocab, _ = QFileDialog.getOpenFileName(self, "Choose matching tokenizer")
            if vocab:
                self.client.run(["import", weights, vocab], lambda _: self.refresh(), raw=True)

    def pull(self):
        p = self.source.currentData()
        digest = self.digest.text().strip().lower()
        if not p or not re.fullmatch("[a-f0-9]{64}", digest):
            return self.message("Select a source and enter a full 64-character model ID.")
        if self.confirm("Copy this model from " + p["name"] + "?", digest):
            self.client.run(["pull", "--pins", p["fingerprint"], p["name"], digest], lambda _: self.refresh(), raw=True)

    def shutdown(self):
        self.client.shutdown()
