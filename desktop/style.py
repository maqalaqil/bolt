"""Shared typography, vector icons and widget styles for Bolt Desktop."""
from pathlib import Path

from PySide6.QtCore import Qt
from PySide6.QtGui import QColor, QFont, QFontDatabase, QIcon, QPainter, QPixmap, QSyntaxHighlighter
from PySide6.QtSvg import QSvgRenderer
from PySide6.QtWidgets import QComboBox, QFrame, QHBoxLayout, QLabel, QPlainTextEdit, QPushButton, QVBoxLayout, QWidget

ART = Path(__file__).resolve().with_name("bolt.svg")
if not ART.is_file():
    ART = ART.parent.parent / "assets/bolt.svg"

ICONS = {
    "terminal": "M4 5h16v14H4z M7 9l3 3-3 3 M13 15h4",
    "clock": "M4 12a8 8 0 1 0 2-5 M4 4v5h5 M12 8v5l3 2",
    "box": "M12 2l9 5v10l-9 5-9-5V7z M3 7l9 5 9-5 M12 12v10 M7.5 4.5l9 5",
    "server": "M3 4h18v6H3z M3 14h18v6H3z M7 7h.1 M7 17h.1",
    "book": "M3 5q5-2 9 1 4-3 9-1v14q-5-2-9 1-4-3-9-1z M12 6v14",
    "file": "M5 2h9l5 5v15H5z M14 2v6h5 M8 12h7 M8 16h5",
    "code": "M7 7l-5 5 5 5 M17 7l5 5-5 5 M14 4l-4 16",
    "plus": "M12 4v16 M4 12h16",
    "open": "M3 19V5h7l2 3h8v3 M3 19l2-8h17l-3 8z",
    "save": "M12 3v12 M7 10l5 5 5-5 M4 15v5h16v-5",
    "copy": "M8 8h12v13H8z M15 8V3H3v12h5",
    "play": "M6 4l13 8-13 8Z",
    "stop": "M5 5h14v14H5z",
    "refresh": "M20 5v6h-6 M20 11A8 8 0 1 0 18 18",
    "settings": "M3 7h4 M11 7h10 M7 4h4v6H7z M3 17h10 M17 17h4 M13 14h4v6h-4z",
    "trash": "M3 6h18 M6 6l1 15h10l1-15 M9 6V3h6v3 M10 10v7 M14 10v7",
    "shield": "M12 2l8 3v6q0 7-8 11-8-4-8-11V5z M8 12l3 3 5-6",
    "chevron": "M6 9l6 6 6-6",
    "chip": "M5 5h14v14H5z M9 9h6v6H9z M9 2v3 M15 2v3 M9 19v3 M15 19v3 M2 9h3 M2 15h3 M19 9h3 M19 15h3",
    "layers": "M2 8l10-5 10 5-10 5z M2 12l10 5 10-5 M2 16l10 5 10-5",
    "alert": "M12 3L2 20h20z M12 9v5 M12 17h.1",
}


def icon(name, color="#526560"):
    fill = color if name in ("play", "stop") else "none"
    svg = (f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" '
           f'fill="{fill}" stroke="{color}" stroke-width="1.8" stroke-linecap="round" '
           f'stroke-linejoin="round"><path d="{ICONS[name]}"/></svg>')
    pixels = QPixmap(48, 48)
    pixels.fill(Qt.transparent)
    painter = QPainter(pixels)
    QSvgRenderer(svg.encode()).render(painter)
    painter.end()
    return QIcon(pixels)


class Selector(QComboBox):
    """Keep the dropdown affordance visible across Qt platform styles."""

    def __init__(self):
        super().__init__()
        self.arrow = icon("chevron")

    def paintEvent(self, event):
        super().paintEvent(event)
        painter = QPainter(self)
        x = 8 if self.isRightToLeft() else self.width() - 24
        self.arrow.paint(painter, x, (self.height() - 16) // 2, 16, 16)
        painter.end()


def label(text, name="", wrap=False):
    result = QLabel()
    result.setTextFormat(Qt.PlainText)
    result.setText(text)
    result.setObjectName(name)
    result.setWordWrap(wrap)
    return result


def button(text, action, symbol="", kind="quiet", color="#405750"):
    item = QPushButton(text)
    item.setObjectName(kind)
    if symbol:
        item.setIcon(icon(symbol, color))
    item.setCursor(Qt.PointingHandCursor)
    item.clicked.connect(lambda _checked=False: action())
    item.setAccessibleName(text)
    return item


def code_font():
    # Qt's generic "monospace" alias can resolve to a proportional UI font,
    # especially with an offscreen display. Prefer an installed fixed face.
    available = QFontDatabase.families()
    preferred = ["Cascadia Mono", "Consolas", "DejaVu Sans Mono", "Liberation Mono", "Menlo", "Courier New"]
    name = next((n for n in [*preferred, *available] if n in available and QFontDatabase.isFixedPitch(n)), None)
    font = QFont(name) if name else QFontDatabase.systemFont(QFontDatabase.FixedFont)
    font.setStyleHint(QFont.Monospace)
    font.setPixelSize(15)
    return font


class ShellColors(QSyntaxHighlighter):
    def highlightBlock(self, line):
        import re
        # Highlight only. Shell text is never interpreted by the editor.
        if len(line) > 4096:
            return
        pattern = r"""(#.*$)|("(?:\\.|[^"\\])*"|'[^']*')|(\b(?:echo|cat|exit|printf|test|uname|id|whoami|exec|sleep)\b)"""
        for match in re.finditer(pattern, line):
            color = ("#64768a", "#08744f", "#245dc4")[match.lastindex - 1]
            # Qt indexes text in UTF-16 units.
            start = len(line[:match.start()].encode("utf-16-le")) // 2
            length = len(match[0].encode("utf-16-le")) // 2
            self.setFormat(start, length, QColor(color))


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
    view.setMinimumHeight(80)
    return view


STYLE = """
QWidget { color:#172b27; font-size: 14px; }
QMainWindow, QDialog, QMessageBox { background:#f7f9f8; }
QWidget#rail { background:#edf3f0; border-right:1px solid #dce5e1; }
QWidget#card { background:white; border:1px solid #d8e2dd; border-radius:13px; }
QWidget#terminal { background:#152725; border:1px solid #152725; border-radius:13px; color:#ecf6f0; }
QLabel { background:transparent; }
QLabel#brand { font-size:26px; font-weight:750; letter-spacing:-1px; }
QLabel#heading { font-size:26px; font-weight:700; letter-spacing:-0.7px; }
QLabel#caption { color:#536760; font-size:13px; }
QLabel#small { color:#536760; font-size:12px; }
QLabel#section { color:#596f66; font-size:11px; font-weight:650; letter-spacing:1.2px; }
QLabel#strong { font-weight:600; }
QLabel#status { color:#096948; font-size:13px; font-weight:600; }
QLabel#screenTitle { color:#f3fbf6; font-weight:600; }
QLabel#screenHint { color:#b8d0c7; font-size:13px; }
QLabel#screenError { color:#ffa998; font-size:13px; font-weight:600; }
QLabel#success { color:#88e9b3; font-size:13px; font-weight:600; }
QPushButton { border:1px solid transparent; border-radius:8px; font-weight:500; padding:7px 10px; background:transparent; }
QPushButton:hover { background:#e4efea; }
QPushButton:focus { border:1px solid #309c78; }
QPushButton:pressed { background:#d4e7dd; }
QPushButton:disabled { color:#87998f; }
QPushButton#railButton { text-align:left; padding:10px 12px; }
QPushButton#railButton:checked { color:#075d44; background:#d2e9dd; font-weight:650; }
QPushButton#railButton:hover:!checked { background:#e1ece6; }
QPushButton#primary, QPushButton#stop { background:#096a4f; color:white; padding:11px 18px; font-weight:650; }
QPushButton#primary:hover { background:#075a43; }
QPushButton#primary:focus { border:1px solid #72c6a5; }
QPushButton#primary:disabled { background:#d8e5df; color:#586e64; }
QPushButton#stop { background:#b23140; }
QPushButton#surface { background:white; border:1px solid #cddbd3; font-weight:600; padding:9px 12px; }
QPushButton#surface:hover { background:#eef7f0; border-color:#8ab59e; }
QPushButton#screen { color:#dbede4; font-size:13px; padding:6px 8px; }
QPushButton#screen:hover { background:#29433c; }
QPushButton#screen:checked { background:#315047; color:#d1ffed; }
QPushButton#screen:disabled { color:#8ca89d; }
QPushButton#danger { color:#ffb5ab; font-size:13px; padding:6px 8px; }
QPushButton#danger:hover { background:#593631; }
QPushButton#danger:disabled { color:#998b83; }
QCheckBox#follow { color:#d8eee4; font-size:13px; }
QLineEdit#logSearch { color:#ebfaf2; background:#1f3732; border:1px solid #3a554d; padding:6px 10px; placeholder-text-color:#aec6bb; }
QLineEdit#logSearch:focus { border-color:#73e1b1; }
QTableWidget { background:white; border:none; selection-background-color:#dcefe5; selection-color:#075d44; }
QTableWidget::item { border-bottom:1px solid #edf1ee; padding:4px 7px; }
QTableWidget::item:hover:!selected { background:#eff7f3; }
QHeaderView::section { color:#50655e; background:#f4f8f6; border:none; padding:7px 8px; font-size:12px; font-weight:600; }
QPushButton#small { padding:5px 8px; font-size:13px; }
QComboBox, QLineEdit { background:white; border:1px solid #cddbd3; border-radius:7px; padding:8px 11px; }
QComboBox:focus, QLineEdit:focus { border:1px solid #18825f; }
QComboBox::drop-down { width:25px; border:none; }
QComboBox::down-arrow { image:none; width:0; height:0; }
QComboBox QAbstractItemView, QListWidget { background:white; color:#243b34; border:none; selection-background-color:#dcefe5; selection-color:#075d44; }
QListWidget::item { border-bottom:1px solid #edf1ee; padding:14px 10px; }
QListWidget::item:hover:!selected { background:#f0f6f2; }
QPlainTextEdit { border:none; background:white; font-size:15px; padding:6px 8px; selection-background-color:#acdaca; selection-color:#122e24; }
QPlainTextEdit#screen { background:#152725; color:#e3f5ed; placeholder-text-color:#b2cbc0; padding:5px 0; selection-background-color:#427965; selection-color:white; }
QPlainTextEdit#screen:disabled { color:#c0d8cc; }
QSplitter::handle { background:transparent; }
QSplitter::handle:hover { background:#dce8e2; border-radius:4px; }
QFrame#line { background:#e7eeea; border:none; }
QFrame#screenLine { background:#2b413a; border:none; }
QToolTip { background:white; color:#243b34; border:1px solid #bdd1c7; padding:5px; }
"""
