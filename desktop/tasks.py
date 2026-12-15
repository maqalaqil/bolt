"""A cancellable local command delivered back to the Qt event loop."""
from PySide6.QtCore import QThread

import engine


class Task(QThread):
    def __init__(self, operation, callback):
        super().__init__()
        self.operation, self.callback = operation, callback
        self.runner = engine.Runner()
        self.result = None
        self.error = ""
        self.exception = None

    def run(self):
        try:
            self.result = self.operation(self.runner)
        except Exception as exc:
            # Surface I/O, transport and decoding failures on the GUI thread.
            self.exception = exc
            self.error = str(exc) or type(exc).__name__
