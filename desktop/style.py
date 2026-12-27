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
    "check": "M4 12l5 5L20 6",
    "pause": "M7 5v14M17 5v14",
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


def icon(name, color="#595c66"):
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


def container_art():
    """Match the steel container and orange corner stripes in the Mac app."""
    svg = b'''<svg xmlns="http://www.w3.org/2000/svg" viewBox="-104 -70 208 140">
      <g stroke="#303239" stroke-width="1.6" stroke-linejoin="round">
        <path fill="#c7c9d0" d="M-56 -23 13 -52 56 -34 -13 -5Z"/>
        <path fill="#282a31" d="M-56 -23 -13 -5 -13 39 -56 21Z"/>
        <path fill="#666a75" d="M-13 -5 56 -34 56 10 -13 39Z"/>
      </g>
      <path stroke="#484b54" stroke-width="4" stroke-linecap="round"
            d="M-4 -2v30 M4 -5v30 M13 -9v30 M22 -13v30 M30 -16v30 M39 -20v30 M47 -23v30"/>
      <path fill="#ff6b32" d="M-49 -20l5 2v44l-5 -2Z M-40 -16l5 2v44l-5 -2Z"/>
    </svg>'''
    pixels = QPixmap(416, 280)
    pixels.fill(Qt.transparent)
    painter = QPainter(pixels)
    QSvgRenderer(svg).render(painter)
    painter.end()
    pixels.setDevicePixelRatio(2)
    return pixels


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


def button(text, action, symbol="", kind="quiet", color="#34363d"):
    item = QPushButton(text)
    item.setObjectName(kind)
    if symbol:
        item.setIcon(icon(symbol, color))
    item.setCursor(Qt.PointingHandCursor)
    item.clicked.connect(lambda _checked=False: action())
    item.setAccessibleName(text.strip())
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
            color = ("#595c66", "#97411b", "#245dc4")[match.lastindex - 1]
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
QWidget { color:#18191c; font-size:14px; }
QMainWindow, QDialog, QMessageBox { background:#f7f7f8; }
QWidget#rail { background:#ffffff; border-right:1px solid #dcdde1; }
QWidget#card { background:white; border:1px solid #dcdde1; border-radius:12px; }
QWidget#terminal { background:#191a1e; border:1px solid #191a1e; border-radius:13px; color:#e8e9ee; }
QLabel { background:transparent; }
QLabel#brand { font-size:26px; font-weight:750; letter-spacing:-1px; }
QLabel#heading { font-size:28px; font-weight:700; letter-spacing:-0.8px; }
QLabel#dialogTitle { font-size:22px; font-weight:650; letter-spacing:-0.4px; }
QLabel#emptyTitle { font-size:21px; font-weight:650; letter-spacing:-0.4px; }
QLabel#validationError { color:#a62432; font-size:13px; }
QLabel#notice { color:#88520f; background:#fff3d8; padding:10px 13px; border-radius:7px; font-size:13px; }
QLabel#caption { color:#595c66; font-size:13px; }
QLabel#small { color:#595c66; font-size:12px; }
QLabel#section { color:#595c66; font-size:11px; font-weight:650; letter-spacing:1.2px; }
QLabel#strong { font-weight:600; }
QLabel#status { color:#12734b; font-size:13px; font-weight:600; }
QLabel#screenTitle { color:#f6f6f7; font-weight:600; }
QLabel#screenHint { color:#b9bbc6; font-size:13px; }
QLabel#screenError { color:#ffa998; font-size:13px; font-weight:600; }
QLabel#success { color:#66d6a1; font-size:13px; font-weight:600; }
QPushButton { border:1px solid transparent; border-radius:8px; font-weight:500; padding:7px 10px; background:transparent; }
QPushButton:hover { background:#e9eaed; }
QPushButton:focus { border:1px solid #bc4514; }
QPushButton:pressed { background:#dfe0e4; }
QPushButton:disabled { color:#868993; }
QPushButton#railButton { text-align:left; padding:11px 12px; color:#595c66; }
QPushButton#railButton:checked { color:#a3370b; background:#ffe7da; font-weight:650; }
QPushButton#railButton:hover:!checked { background:#f7f7f8; }
QPushButton#primary, QPushButton#stop { background:#202125; color:white; padding:11px 18px; font-weight:650; }
QPushButton#primary:hover { background:#383a41; }
QPushButton#primary:focus { border:1px solid #ff9267; }
QPushButton#primary:disabled { background:#dfe0e4; color:#595c66; }
QPushButton#stop { background:#b23140; }
QPushButton#surface { background:white; border:1px solid #cdd0d5; font-weight:600; padding:9px 12px; }
QPushButton#surface:hover { background:#f7f7f8; border-color:#9396a2; }
QPushButton#screen { color:#e8e9ee; font-size:13px; padding:6px 8px; }
QPushButton#screen:hover { background:#31333a; }
QPushButton#screen:checked { background:#41434c; color:#f6f6f7; }
QPushButton#screen:disabled { color:#9396a2; }
QPushButton#danger { color:#ffb5ab; font-size:13px; padding:6px 8px; }
QPushButton#danger:hover { background:#593631; }
QPushButton#danger:disabled { color:#998b83; }
QPushButton#follow { color:#d2d4db; background:#292b31; font-size:13px; padding:6px 10px; border:1px solid #484b54; }
QPushButton#follow:checked { color:#ffbb9e; background:#4b2e23; border-color:#c65b2b; }
QPushButton#follow:hover, QPushButton#follow:focus { border-color:#ff9267; }
QLineEdit#logSearch { color:#e8e9ee; background:#292b31; border:1px solid #484b54; padding:6px 10px; placeholder-text-color:#b9bbc6; }
QLineEdit#logSearch:focus { border-color:#ff9267; }
QTableWidget { background:white; border:none; selection-background-color:#fff0e8; selection-color:#18191c; }
QTableWidget::item { border-bottom:1px solid #eeeef0; padding:4px 7px; }
QTableWidget::item:hover:!selected { background:#f7f7f8; }
QHeaderView::section { color:#595c66; background:#f4f4f6; border:none; padding:7px 8px; font-size:12px; font-weight:600; }
QPushButton#small { padding:5px 8px; font-size:13px; }
QPushButton#rowAction { color:#a3370b; margin:7px 5px; padding:3px 6px; font-weight:600; }
QPushButton#rowAction:hover { background:#ffe7da; }
QPushButton#small::menu-indicator { image:none; }
QMenu { background:white; border:1px solid #dcdde1; padding:5px; }
QMenu::item { padding:8px 25px 8px 30px; border-radius:5px; }
QMenu::item:selected { background:#ffe7da; }
QComboBox, QLineEdit { background:white; border:1px solid #cdd0d5; border-radius:7px; padding:8px 11px; }
QComboBox:focus, QLineEdit:focus { border:1px solid #bc4514; }
QComboBox::drop-down { width:25px; border:none; }
QComboBox::down-arrow { image:none; width:0; height:0; }
QComboBox QAbstractItemView, QListWidget { background:white; color:#34363d; border:none; selection-background-color:#fff0e8; selection-color:#18191c; }
QListWidget::item { border-bottom:1px solid #eeeef0; padding:14px 10px; }
QListWidget::item:hover:!selected { background:#f7f7f8; }
QPlainTextEdit { border:none; background:white; font-size:15px; padding:6px 8px; selection-background-color:#ffceb8; selection-color:#18191c; }
QPlainTextEdit#command { border:1px solid #cdd0d5; border-radius:7px; font-size:13px; }
QPlainTextEdit#command:focus { border-color:#bc4514; }
QPlainTextEdit#screen { background:#191a1e; color:#e8e9ee; placeholder-text-color:#b9bbc6; padding:5px 0; selection-background-color:#854123; selection-color:white; }
QPlainTextEdit#screen:disabled { color:#d2d4db; }
QPlainTextEdit#screen QScrollBar:vertical { background:#292b31; width:10px; border:none; border-radius:5px; margin:0; }
QPlainTextEdit#screen QScrollBar::handle:vertical { background:#9396a2; min-height:24px; border-radius:5px; }
QPlainTextEdit#screen QScrollBar::handle:vertical:hover { background:#b2b4bf; }
QPlainTextEdit#screen QScrollBar::add-line:vertical, QPlainTextEdit#screen QScrollBar::sub-line:vertical { height:0; border:none; }
QPlainTextEdit#screen QScrollBar::add-page:vertical, QPlainTextEdit#screen QScrollBar::sub-page:vertical { background:none; }
QSplitter::handle { background:transparent; }
QSplitter::handle:hover { background:#dcdde1; border-radius:4px; }
QFrame#line { background:#e9eaed; border:none; }
QFrame#screenLine { background:#31333a; border:none; }
QToolTip { background:white; color:#34363d; border:1px solid #cdd0d5; padding:5px; }
"""

# Local container workspace. Keep the script and remote terminals distinct.
STYLE += """
QTableWidget#containerTable { selection-background-color:#e5f5ee; selection-color:#153f32; }
QTableWidget#containerTable::item { border-bottom:1px solid #e5eeea; padding:4px 9px; }
QTableWidget#containerTable::item:hover:!selected { background:#f3f8f6; }
QTableWidget#containerTable QHeaderView::section { color:#506960; background:white; padding:7px 9px; }
QWidget#containerConsole { background:#112b24; border:1px solid #112b24; border-radius:12px; }
QWidget#containerConsole QFrame#screenLine { background:#36564b; }
QWidget#containerConsole QLabel#screenHint { color:#b4cdc3; font-size:12px; }
QWidget#containerConsole QPlainTextEdit#screen { background:#112b24; color:#edf7f4;
    placeholder-text-color:#b4cdc3; font-size:13px; selection-background-color:#306957; }
QWidget#containerConsole QPushButton#screen, QWidget#containerConsole QPushButton#danger {
    border:1px solid #3f5c52; background:#203d35; font-size:12px; padding:6px 9px; }
QWidget#containerConsole QPushButton#screen:hover { background:#33574c; }
QWidget#containerConsole QPushButton#danger:hover { background:#62342e; }
QWidget#containerConsole QPushButton#screen:focus, QWidget#containerConsole QPushButton#danger:focus {
    border-color:#79dcba; }
QPushButton#detailTab { color:#c3dcd2; border:none; border-radius:0;
    border-bottom:2px solid transparent; padding:6px; font-size:13px; }
QPushButton#detailTab:hover, QPushButton#detailTab:focus { background:#244a3e; }
QPushButton#detailTab:checked { color:#a6f5d7; border-bottom:2px solid #6de3b7; }
QPushButton#detailTab:disabled { color:#87a59a; }
QWidget#containerConsole QLineEdit#logSearch, QWidget#containerConsole QPushButton#follow {
    background:#203d35; border-color:#3f5c52; color:#c5d9d1; }
QWidget#containerConsole QPushButton#follow:checked { background:#214f41; color:#a6f5d7; }
QWidget#containerConsole QLineEdit#logSearch:focus, QWidget#containerConsole QPushButton#follow:focus {
    border-color:#79dcba; }
QPushButton#runContainer { background:#006f52; color:white; padding:10px 15px; font-weight:650; }
QPushButton#runContainer:hover { background:#00543e; }
QPushButton#runContainer:disabled { background:#dfebe6; color:#475e55; }
"""
