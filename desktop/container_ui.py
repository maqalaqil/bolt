"""Shared container rows and detail navigation for native and API jobs."""
from PySide6.QtCore import Qt
from PySide6.QtGui import QColor
from PySide6.QtWidgets import (
    QAbstractItemView, QHeaderView, QStyle, QStyledItemDelegate, QStyleOptionViewItem,
    QTableWidget, QTableWidgetItem,
)

from style import button, row


class ContainerName(QStyledItemDelegate):
    """Keep the exact name searchable and expose the image below it."""

    def paint(self, painter, option, index):
        opt = QStyleOptionViewItem(option)
        self.initStyleOption(opt, index)
        name, opt.text = opt.text, ""
        opt.widget.style().drawControl(QStyle.CE_ItemViewItem, opt, painter, opt.widget)
        painter.save()
        rect = opt.rect.adjusted(10, 4, -6, -4)
        if opt.state & QStyle.State_Selected:
            painter.fillRect(opt.rect.left(), opt.rect.top(), 3, opt.rect.height(), QColor("#047559"))
        font = opt.font
        for i, value in enumerate((name, index.data(Qt.UserRole))):
            font.setPixelSize(12 if i else 14)
            font.setBold(not i)
            painter.setFont(font)
            painter.setPen(QColor("#526961" if i else "#152f28"))
            text = painter.fontMetrics().elidedText(value or "—", Qt.ElideMiddle, max(0, rect.width()))
            line = rect.height() // 2
            painter.drawText(rect.x(), rect.y() + i * line, rect.width(), line,
                             Qt.AlignLeft | Qt.AlignVCenter, text)
        painter.restore()


def container_table(title, last_column):
    table = QTableWidget(0, 5)
    table.setObjectName("containerTable")
    table.setAccessibleName(title)
    table.setHorizontalHeaderLabels(["Container", "Managed by", "Status", "Host port", last_column])
    table.setItemDelegateForColumn(0, ContainerName(table))
    table.setSelectionBehavior(QAbstractItemView.SelectRows)
    table.setSelectionMode(QAbstractItemView.SingleSelection)
    table.setEditTriggers(QAbstractItemView.NoEditTriggers)
    table.setShowGrid(False)
    table.setWordWrap(False)
    table.verticalHeader().hide()
    table.verticalHeader().setDefaultSectionSize(48)
    header = table.horizontalHeader()
    header.setDefaultAlignment(Qt.AlignLeft | Qt.AlignVCenter)
    # Reserve space for the name on a 910px window. Sizing to the longest
    # binding can push the final columns offscreen with Windows font metrics.
    header.setMinimumSectionSize(48)
    header.setSectionResizeMode(0, QHeaderView.Stretch)
    widths = (109, 167, 153, 74) if last_column == "PID" else (109, 114, 153, 116)
    for column, width in enumerate(widths, 1):
        header.resizeSection(column, width)
    return table


def container_row(table, i, entry, owner, state, healthy, ports, extra):
    for j, value in enumerate((entry.name, owner, state, ports, extra)):
        item = table.item(i, j)
        if not item or item.text() != value:
            item = QTableWidgetItem(value)
            if j == 2:
                item.setForeground(QColor("#006f52" if healthy else "#78501d"))
            table.setItem(i, j, item)
        tooltip = value
        if j == 0:
            image = entry.image or "—"
            if item.data(Qt.UserRole) != image:
                item.setData(Qt.UserRole, image)
                item.setData(Qt.AccessibleTextRole, f"{value}, {image}")
            tooltip = f"{value}\n{image}"
        elif j == 3:
            tooltip = "\n".join(entry.ports) or "No host port published"
        if item.toolTip() != tooltip:
            item.setToolTip(tooltip)


def detail_tabs(layout, callback, *, summary=False):
    bar = row(layout, 8)
    tabs = {}
    for name in (["Details"] if summary else []) + ["Logs", "Inspect", "Network", "Storage"]:
        item = button(name, lambda key=name: callback(key), kind="detailTab")
        item.setCheckable(True)
        item.setAutoExclusive(True)
        item.setAutoDefault(False)
        bar.addWidget(item)
        tabs[name] = item
    bar.addStretch()
    next(iter(tabs.values())).setChecked(True)
    return tabs
