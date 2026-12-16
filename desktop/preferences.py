"""Desktop preferences and identity-checked edits to running containers."""
from PySide6.QtCore import QSettings, Qt
from PySide6.QtWidgets import (QCheckBox, QComboBox, QDialog, QFormLayout, QScrollArea,
                               QSpinBox, QTabWidget, QVBoxLayout, QWidget)
from launch_settings import POLICIES, policy
from style import Selector, label, row, button

DEFAULTS = dict(refresh=3, font=15, follow=True, lines=0, history=True, readOnly=True,
                restart="no", scratch=128, home=0)


def preferences():
    store = QSettings("maqalaqil", "Bolt")
    result = {}
    for key, default in DEFAULTS.items():
        try:
            result[key] = store.value("desktop/" + key, default, type=type(default))
        except (ValueError, TypeError, OverflowError):
            result[key] = default
    for key, lower, upper in [("refresh", 1, 60), ("font", 11, 24), ("lines", 0, 10000),
                              ("scratch", 1, 65536), ("home", 0, 5)]:
        if not lower <= result[key] <= upper:
            result[key] = DEFAULTS[key]
    if result["restart"] not in POLICIES:
        result["restart"] = "no"
    return result


def tabs(parent):
    pages = QTabWidget()
    pages.setStyleSheet("""
        QTabWidget::pane { border:0; border-top:1px solid #dadce1; }
        QTabBar::tab { background:transparent; color:#595c66; padding:10px 12px; border-bottom:2px solid transparent; }
        QTabBar::tab:selected { color:#a6370b; border-color:#e35414; font-weight:600; }
        QScrollArea { border:0; } QSpinBox { background:white; border:1px solid #cdd0d5;
        padding:7px; border-radius:6px; }""")
    parent.addWidget(pages, 1)
    return pages


def section(pages, title, *, form=True):
    content = QWidget()
    content.setObjectName("settingsSection")
    content.setStyleSheet("QWidget#settingsSection { background:#f7f7f8; }")
    layout = QFormLayout(content) if form else QVBoxLayout(content)
    layout.setSpacing(12)
    layout.setContentsMargins(3, 18, 12, 10)
    if form:
        layout.setFieldGrowthPolicy(QFormLayout.AllNonFixedFieldsGrow)
    area = QScrollArea()
    area.setWidgetResizable(True)
    area.setWidget(content)
    pages.addTab(area, title.replace("&", "&&"))
    return layout


def picker(items):
    combo = Selector()
    combo.addItems(items)
    return combo


def restart_picker(value, *, custom=True):
    field = picker(POLICIES)
    field.setEditable(custom)
    field.setInsertPolicy(QComboBox.NoInsert)
    field.setAccessibleName("Restart policy")
    field.setCurrentText(value)
    return field


def number(lo, hi, suffix):
    field = QSpinBox()
    field.setRange(lo, hi)
    field.setSuffix(suffix)
    return field


class Preferences(QDialog):
    def __init__(self, parent, prefs):
        super().__init__(parent)
        self.setWindowTitle("Bolt Settings")
        self.resize(580, 460)
        outer = QVBoxLayout(self)
        outer.setContentsMargins(24, 18, 24, 20)
        outer.addWidget(label("Settings", "dialogTitle"))
        pages = tabs(outer)
        general = section(pages, "General")
        self.home = picker(["Containers", "Images", "Scripts", "History", "Runtime", "Mesh"])
        self.font_size = number(11, 24, " px")
        self.history = QCheckBox("Keep the last 20 script runs in memory")
        general.addRow("Start on", self.home)
        general.addRow("Editor and log text", self.font_size)
        general.addRow(self.history)
        general.addRow(label("Turning off history clears past runs when you save. Your current script stays open.", "caption", True))
        general.addRow(label("Use Runtime in the sidebar to choose the Linux engine or WSL guest and manage agent connections.", "caption", True))
        launches = section(pages, "Container defaults")
        self.readOnly = QCheckBox("Read-only filesystem")
        self.restart = restart_picker("no", custom=False)
        self.scratch = number(1, 65536, " MiB")
        launches.addRow(self.readOnly)
        launches.addRow("Restart policy", self.restart)
        launches.addRow("Writable layer", self.scratch)
        launches.addRow(label("Applies to new background containers. Writable layers hold temporary files. "
                              "Read-only containers ignore this limit. Scripts keep their own access setting.", "caption", True))
        logs = section(pages, "Logs and refresh")
        self.refresh = number(1, 60, " seconds")
        self.lines = number(0, 10000, " lines")
        self.lines.setSpecialValueText("All retained lines")
        self.follow = QCheckBox("Follow logs when a container opens")
        logs.addRow("Refresh containers", self.refresh)
        logs.addRow("Show latest", self.lines)
        logs.addRow(self.follow)
        logs.addRow(label("The display limit applies before searching and copying. It does not delete engine logs.", "caption", True))
        self.load(prefs)
        actions = row(outer)
        actions.addWidget(button("Restore defaults", lambda: self.load(DEFAULTS)))
        actions.addStretch()
        actions.addWidget(button("Cancel", self.reject, kind="surface"))
        actions.addWidget(button("Save settings", self.accept, kind="primary"))

    def load(self, values):
        for k, value in values.items():
            widget = getattr(self, "font_size" if k == "font" else k)
            if k == "home":
                widget.setCurrentIndex(value)
            elif k == "restart":
                widget.setCurrentText(value)
            elif isinstance(widget, QCheckBox):
                widget.setChecked(value)
            else:
                widget.setValue(value)

    def accept(self):
        store = QSettings("maqalaqil", "Bolt")
        for k in DEFAULTS:
            widget = getattr(self, "font_size" if k == "font" else k)
            value = (widget.currentIndex() if k == "home" else widget.currentText() if k == "restart"
                     else widget.isChecked() if isinstance(widget, QCheckBox) else widget.value())
            store.setValue("desktop/" + k, value)
        store.sync()
        if store.status() != QSettings.NoError:
            from PySide6.QtWidgets import QMessageBox
            QMessageBox.warning(self, "Could not save settings", "Check access to your preferences and try again.")
            return
        super().accept()


class ContainerSettings(QDialog):
    NEW = 2

    def __init__(self, parent, item, available):
        super().__init__(parent)
        self.setWindowTitle("Container settings")
        self.resize(560, 490)
        outer = QVBoxLayout(self)
        outer.setContentsMargins(24, 20, 24, 20)
        outer.addWidget(label("Container settings", "dialogTitle"))
        outer.addWidget(label(f"{item.name}   ·   {item.image}   ·   {item.id[:12]}", "caption", True))
        pages = tabs(outer)
        lifecycle = section(pages, "Lifecycle")
        self.restart = restart_picker(item.restart_policy or "no")
        enabled = item.restart_policy is not None and item.status == "running"
        self.restart.setEnabled(enabled)
        lifecycle.addRow("Restart policy", self.restart)
        lifecycle.addRow(label("Applies on the next exit. Use on-failure:3 for up to three retries. "
                               "Existing retries count toward the limit. An explicit stop ends the service."
                               if enabled else "Live changes require a running container on Bolt dev.19 or later.",
                               "caption", True))
        lifecycle.addRow("Restarts so far", label(str(item.restarts)))
        lifecycle.addRow("Health", label(item.health or "No health check"))
        self.error = label("", "validationError", True)
        lifecycle.addRow(self.error)
        info = section(pages, "Configuration")
        for title, text in [("Network", item.network), ("Published TCP", "\n".join(item.ports) or "None"),
                            ("Root filesystem", "Read only" if item.read_only else "Temporary writes"), *item.resources]:
            value = label(str(text), "strong", True)
            value.setTextInteractionFlags(Qt.TextSelectableByMouse)
            info.addRow(title, value)
        outer.addWidget(label("To change launch settings, start a new container from this image. "
                              "The original stays running. Commands, variables, mounts and ports are not copied.", "caption", True))
        actions = row(outer)
        new = button("New from image…", lambda: self.done(self.NEW), kind="surface")
        new.setEnabled(available)
        actions.addWidget(new)
        actions.addStretch()
        actions.addWidget(button("Cancel", self.reject))
        apply = button("Apply policy", self.accept, kind="primary")
        actions.addWidget(apply)

        def validate(value):
            try:
                policy(value)
                self.error.clear()
                apply.setEnabled(enabled and value != item.restart_policy)
            except ValueError as error:
                self.error.setText(str(error))
                apply.setEnabled(False)
        self.restart.currentTextChanged.connect(validate)
        validate(self.restart.currentText())
