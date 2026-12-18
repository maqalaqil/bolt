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


# IDs identify the complete cache manifest, not the SHA of a source GGUF.
QWEN = {
    "5f1ba7499099dedc2ca9f5f1dc2aff44eb1db8627011feafcde744b199afaee4":
        ("Qwen2.5 0.5B Instruct", "qwen-0.5b", "Qwen", "491 MB", 1024),
    "12a19dfdf6afac5340b659fad03b698c474f846221b1f8fc4ac1a96f8e2dd416":
        ("Qwen2.5 7B Instruct", "qwen-7b", "bartowski", "4.68 GB", 6144),
}
API_URL = "http://127.0.0.1:9401/v1"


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
        self.stories_id = ""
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
        self.stop_api = button("Stop API", self.client.stop_api, "stop")
        self.stop_api.hide()
        header.addWidget(self.stop_api)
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
        self.client.api_changed.connect(self.api_changed)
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
        selected = row(routing)
        selected.addWidget(self.chain, 1)
        self.check_capacity = button("Check capacity", self.probe_chain, "refresh")
        selected.addWidget(self.check_capacity)
        self.capacity = label("", "caption", True)
        self.capacity.hide()
        routing.addWidget(self.capacity)
        work.addWidget(self.route)
        self.inputs, fields = box(spacing=10)
        options = row(fields)
        self.model = picker("Local model", ["stories"])
        self.tokens = number("Token limit", 32, 512, " tokens")
        self.memory = number("Memory budget", 512, 1048576, " MiB", 65)
        for w, stretch in [(self.model, 1), (self.tokens, 0), (self.memory, 0)]:
            options.addWidget(w, stretch)
        self.chat = QCheckBox("Send as a chat message")
        self.chat.hide()
        self.model.activated.connect(lambda: self.choose_model(self.model, self.memory))
        self.model.currentIndexChanged.connect(self.show_chat)
        fields.addWidget(self.chat)
        self.prompt = QPlainTextEdit("Once upon a time")
        self.prompt.setAccessibleName("Prompt")
        self.prompt.setObjectName("command")
        self.prompt.setFixedHeight(88)
        fields.addWidget(self.prompt)
        self.gpu = QCheckBox("Require GPU on every participating device")
        fields.addWidget(self.gpu)
        self.gpu.toggled.connect(self.capacity.hide)
        self.memory.valueChanged.connect(self.capacity.hide)
        self.model.currentIndexChanged.connect(self.capacity.hide)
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
        api = self.card(layout, "Local API")
        self.api_route = ""
        self.api_status = label("", "caption", True)
        self.api_status.setTextInteractionFlags(Qt.TextSelectableByMouse)
        api.addWidget(self.api_status)
        actions = row(api)
        self.api_start = button("Start local API…", self.start_api, "server", "surface")
        self.copy_url = button("Copy URL", lambda: QApplication.clipboard().setText(API_URL), "copy")
        self.copy_key = button("Copy API key", self.copy_api_key, "copy")
        for widget in (self.api_start, self.copy_url, self.copy_key):
            actions.addWidget(widget)
        actions.addStretch()
        self.copy_url.hide()
        self.copy_key.hide()
        self.api_status.setText("Off · Connect an OpenAI-compatible client using the execution mode above.")

    def devices_page(self, layout):
        me = self.card(layout, "This device’s fingerprint")
        self.pin = field("Certificate fingerprint")
        self.pin.setReadOnly(True)
        fields = row(me)
        fields.addWidget(self.pin, 1)
        fields.addWidget(button("Copy", lambda: QApplication.clipboard().setText(self.pin.text()), "copy"))
        network = self.card(layout, "Nearby devices")
        addresses = row(network)
        addresses.addWidget(button("Show LAN addresses", self.show_addresses, "refresh"))
        self.lan = picker("This device’s private address", ["Choose your address"])
        addresses.addWidget(self.lan, 1)
        network.addWidget(label("Choose your private address to exchange a code or find devices on the same network. "
                                "Use that address when sharing.", "caption", True))
        self.lan_actions, actions = box(horizontal=True, spacing=8)
        actions.addWidget(button("Copy pairing code", self.copy_code, "copy"))
        actions.addWidget(button("Find nearby…", self.discover, kind="surface"))
        actions.addWidget(button("Use for sharing", self.use_for_sharing))
        network.addWidget(self.lan_actions)
        self.lan_actions.hide()
        self.lan.currentIndexChanged.connect(self.lan_changed)
        pair = self.card(layout, "Pair a device")
        hints = row(pair)
        hints.addWidget(button("Paste pairing code", self.paste_code))
        self.nearby = picker("Nearby devices")
        hints.addWidget(self.nearby, 1)
        self.nearby.hide()
        self.nearby.activated.connect(self.use_nearby)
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
        self.shared_model.activated.connect(lambda: self.choose_model(self.shared_model, self.ram))
        settings.addWidget(label("For a three-device split, choose the same model on every device. "
                                 "Allow status and model layers for the controller in Devices → Permissions.",
                                 "caption", True))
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
        local.addWidget(label("Stories is included. Import one supported GGUF or a llama2.c v0 checkpoint "
                              "with its binary tokenizer. Only use files you trust.", "caption", True))
        local.addWidget(button("Import model…", self.import_model, "open", "surface"))
        self.catalog = QPlainTextEdit()
        self.catalog.setReadOnly(True)
        self.catalog.setAccessibleName("Local model IDs")
        self.catalog.setFixedHeight(115)
        local.addWidget(self.catalog)
        downloads = self.card(layout, "Download Qwen2.5 Instruct")
        downloads.addWidget(label("Bolt verifies each download against a pinned SHA-256 digest. "
                                  "Each device needs its own copy on disk.", "caption", True))
        for digest, (title, _, publisher, size, _) in QWEN.items():
            line = row(downloads)
            line.addWidget(label(f"{title}  ·  {publisher}  ·  {size}", "caption", True), 1)
            line.addWidget(button("Download…", lambda d=digest: self.download(d), "save", "surface"))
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
        self.capacity.hide()
        self.stories_id = catalog["stories"]
        ids = [m for m in catalog["ids"] if m != catalog["stories"]]
        lines = ["Stories  ·  " + catalog["stories"]]
        for digest in ids:
            lines.append((QWEN[digest][0] + "  ·  " if digest in QWEN else "") + digest)
        self.catalog.setPlainText("\n".join(lines))
        for combo in [self.model, self.shared_model]:
            previous = combo.currentData() or "stories"
            combo.blockSignals(True)
            combo.clear()
            combo.addItem("Stories", "stories")
            for digest in ids:
                combo.addItem(QWEN[digest][0] if digest in QWEN else digest[:16] + "…", digest)
            combo.setCurrentIndex(max(0, combo.findData(previous)))
            combo.blockSignals(False)
        self.show_chat()

    def show_chat(self):
        self.chat.setVisible(self.model.currentIndex() > 0)

    def choose_model(self, combo, memory):
        digest = combo.currentData()
        if combo is self.model:
            self.chat.setChecked(digest in QWEN)
        if digest in QWEN:
            # Use the suggested limit until the user chooses a custom share.
            if memory.value() == (memory.property("suggested") or 512):
                mib = QWEN[digest][4]
                memory.setValue(mib)
                memory.setProperty("suggested", mib)
        elif digest == "stories" and memory.value() == memory.property("suggested"):
            memory.setValue(512)
            memory.setProperty("suggested", 512)

    def download(self, digest):
        title, alias, publisher, size, _ = QWEN[digest]
        if self.confirm(f"Download {title}?",
                        f"{size} · Q4_K_M GGUF from {publisher} on Hugging Face. "
                        "Bolt will connect to Hugging Face and its download servers to cache this model."):
            self.client.run(["download", alias], lambda _: self.refresh(), raw=True)
            self.message(f"Downloading and verifying {title}…")

    def update_mode(self):
        mode = self.mode.currentIndex()
        self.route.setVisible(mode != 0)
        self.check_capacity.setVisible(mode == 2)
        self.job.setVisible(mode == 3)
        self.inputs.setVisible(mode != 3)
        self.submit.setText("Run jobs…" if mode == 3 else "Generate")
        self.api_start.setEnabled(mode != 3)
        self.memory.setVisible(mode != 1)
        self.privacy.setText(["Prompts stay on this device.", "Any selected worker can receive your prompt.",
                              "Use the same model on every device. Split data can reveal prompts. "
                              "For Qwen 7B on three devices, try 2,048 MiB each.",
                              "Each worker runs its own approved template."][mode])
        self.reset_route()

    def reset_route(self):
        self.capacity.hide()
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
            self.capacity.hide()
            self.selected.append(p)
            names = [x["name"] for x in self.selected]
            self.chain.setText(" → ".join(["This device", *names]) if self.mode.currentIndex() == 2 else ", ".join(names))

    def probe_chain(self):
        try:
            targets(self.selected, split=True)
            args = ["status", *targets(self.selected)]
        except ValueError as e:
            return self.message(str(e))
        self.capacity.hide()
        digest = self.model.currentData()
        if not digest or digest == "stories":
            digest = self.stories_id

        def show(reports):
            local = self.memory.value()
            total = local
            rows = []
            for report in reports:
                name = report["name"]
                if not report["online"]:
                    rows.append(f"{name} · Offline or status denied")
                    continue
                free = report["free_memory_mib"]
                total += free
                warnings = []
                if digest not in (report.get("models") or []):
                    warnings.append("Model not shared")
                if not report["free_cpus"]:
                    warnings.append("Busy")
                if self.gpu.isChecked() and not report.get("gpu"):
                    warnings.append("GPU required")
                device = (report.get("gpu") or "CPU")[:80]
                rows.append(" · ".join([name, f"{free:,} MiB free", device, *warnings]))
            self.capacity.setText("\n".join([
                f"{total:,} MiB reported · {local:,} MiB local budget plus responding workers' free shares. "
                "Each layer must fit on one device.", *rows]))
            self.capacity.show()

        self.client.run(args, show)

    def confirm(self, title, text):
        alert = QMessageBox(self)
        alert.setTextFormat(Qt.PlainText)
        alert.setWindowTitle("Bolt Mesh")
        alert.setText(title)
        alert.setInformativeText(text)
        alert.setStandardButtons(QMessageBox.Ok | QMessageBox.Cancel)
        alert.setDefaultButton(QMessageBox.Cancel)
        return alert.exec() == QMessageBox.Ok

    def api_changed(self, state):
        ready = state == "Ready"
        self.stop_api.setVisible(bool(state))
        self.stop_api.setEnabled(state != "Stopping…")
        self.api_start.setVisible(not state)
        self.copy_url.setVisible(ready)
        self.copy_key.setVisible(ready)
        if ready:
            self.api_status.setText(f"{API_URL}  ·  {self.api_route}  ·  Stop and restart to change routes or keys.")
        elif state:
            self.api_status.setText(state)
        else:
            self.api_route = ""
            self.api_status.setText("Off · Connect an OpenAI-compatible client using the execution mode above.")

    def start_api(self):
        mode = self.mode.currentIndex()
        if mode == 3 or self.client.api:
            return
        try:
            route = targets(self.selected, mode == 2) if mode else []
        except ValueError as e:
            return self.message(str(e))
        args = [*route, "--memory", str(self.memory.value())]
        if self.gpu.isChecked():
            args.append("--gpu")
        plan = self.chain.text() if mode else "This device"
        warning = (" Selected devices can receive prompts or sensitive model data." if mode else "")
        if self.confirm("Start a local API?", f"{API_URL} · {plan}\n"
                        "Anyone with the key on this computer can request any available model on this route."
                        + warning + " Stop the API or quit Bolt to invalidate the key."):
            self.api_route = plan
            self.client.start_api(args)

    def copy_api_key(self):
        if self.client.api_key:
            QApplication.clipboard().setText(self.client.api_key)
            self.message("API key copied. Only paste it into a trusted client.")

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
        chat = self.model.currentIndex() > 0 and self.chat.isChecked()
        if chat and len(body) > 8188:
            return self.message("Enter a chat message of up to 8,188 UTF-8 bytes.")
        if not body.strip() or len(body) > 8192:
            return self.message("Enter a prompt of 1 to 8,192 UTF-8 bytes.")
        self.output.clear()
        args = ["generate", *route, "--model", self.model.currentData() or "stories", "--tokens", str(self.tokens.value()),
                "--memory", str(self.memory.value())]
        if self.gpu.isChecked():
            args.append("--gpu")
        if chat:
            args.append("--chat")

        def complete(result):
            self.result_info.setText("Completed on " + result["worker"])
            self.result_info.show()
            text = result["text"]
            self.output.setPlainText((text if chat else body.decode() + text) if text else "End of sequence")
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

    def lan_changed(self):
        self.lan_actions.setVisible(bool(self.lan.currentData()))
        self.nearby.clear()
        self.nearby.hide()

    def show_addresses(self):
        port = self.listen.text().strip().rpartition(":")[2]
        if not re.fullmatch(r"[0-9]{1,5}", port) or not 1 <= int(port) <= 65535:
            port = "9443"
        self.lan.clear()
        self.lan.addItem("Choose your address", None)

        def complete(hints):
            for hint in hints:
                self.lan.addItem(hint["address"], hint)
            if not hints:
                self.message("No private IPv4 address found. You can still enter a device manually.")
        self.client.run(["pair-code", "--port", port], complete)

    def copy_code(self):
        if hint := self.lan.currentData():
            QApplication.clipboard().setText(hint["code"])
            self.message("Paste this code in Mesh → Devices on the other computer.")

    def use_for_sharing(self):
        if self.client.worker:
            return self.message("Stop sharing before changing the worker address.")
        if hint := self.lan.currentData():
            self.listen.setText(hint["address"])
            self.tabs.button(2).click()

    def discover(self):
        hint = self.lan.currentData()
        if not hint or not self.confirm("Find nearby devices for 15 seconds?",
                f"Your address {hint['address']} and public fingerprint will be visible on this network. "
                "Choose Find nearby on both devices. Nothing is paired or shared automatically."):
            return
        self.lan_changed()
        ip, port = hint["address"].split(":")

        def complete(hints):
            if not hints:
                return self.message("No devices found. Search on both devices at once or exchange pairing codes.")
            self.nearby.addItem("Choose nearby device", None)
            for item in hints:
                self.nearby.addItem(item["address"] + " · " + item["fingerprint"][:12], item)
            self.nearby.show()
            self.message("Choose a device and verify its entire fingerprint.")
        self.client.run(["nearby", "--ip", ip, "--port", port], complete)
        self.message("Looking for nearby devices for 15 seconds…")

    def use_nearby(self, index):
        if hint := self.nearby.itemData(index):
            self.use_hint(hint)

    def use_hint(self, hint):
        self.alias.clear()
        self.address.setText(hint["address"])
        self.remote_pin.setText(hint["fingerprint"])
        self.alias.setFocus()
        self.message("Enter a name and compare the entire fingerprint with the other device before pairing.")

    def paste_code(self):
        code = QApplication.clipboard().text().strip()
        if not re.fullmatch(r"BM1/[0-9.:]{1,21}/[a-f0-9]{64}", code):
            return self.message("Copy a Bolt pairing code from the other device.")
        self.client.run(["pair-code", "--read", code], self.use_hint)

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
                "--share", self.shared_model.currentData() or "stories"]
        if self.offer_gpu.isChecked():
            args.append("--gpu")
        if sys.platform.startswith("linux") and self.offer_jobs.isChecked():
            args.append("--jobs")
        if self.confirm("Share with permitted devices?", f"{address} · {self.shared_model.currentText()}\n"
                        f"{self.cpus.value()} slots · {self.ram.value()} MiB · "
                        + ("GPU" if "--gpu" in args else "CPU") + (" · Jobs" if "--jobs" in args else "")):
            self.client.start_worker(args)

    def import_model(self):
        weights, _ = QFileDialog.getOpenFileName(self, "Choose a trusted GGUF or llama2.c checkpoint")
        if not weights:
            return
        args = ["import", weights]
        if not weights.lower().endswith(".gguf"):
            vocab, _ = QFileDialog.getOpenFileName(self, "Choose matching tokenizer")
            if not vocab:
                return
            args.append(vocab)
        self.client.run(args, lambda _: self.refresh(), raw=True)

    def pull(self):
        p = self.source.currentData()
        digest = self.digest.text().strip().lower()
        if not p or not re.fullmatch("[a-f0-9]{64}", digest):
            return self.message("Select a source and enter a full 64-character model ID.")
        if self.confirm("Copy this model from " + p["name"] + "?", digest):
            self.client.run(["pull", "--pins", p["fingerprint"], p["name"], digest], lambda _: self.refresh(), raw=True)

    def shutdown(self):
        self.client.shutdown()
