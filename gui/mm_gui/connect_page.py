"""Connect phone: pair a phone with a phrase or a QR code, through `mm-overlay serve`.

The page runs `mm-overlay serve` (which publishes this hub to paired devices) and asks it to `pair`. The program makes a hub key
for the phone, serves a pairing mailbox over TLS and prints a phrase and the text of a QR code. This page shows both and says
when the phone took the pairing. The program keeps running while it is open, so the paired phone can reach the hub; Stop ends it.
"""

from __future__ import annotations

import shutil
from pathlib import Path
from urllib.parse import urlparse

import segno
from PySide6.QtCore import QProcess, QRectF, Qt
from PySide6.QtGui import QColor, QFont, QPainter
from PySide6.QtWidgets import (
    QFormLayout,
    QHBoxLayout,
    QLabel,
    QLineEdit,
    QPlainTextEdit,
    QPushButton,
    QVBoxLayout,
    QWidget,
)

from mm_gui.hub import Hub, default_home
from mm_gui.pagebase import Page

QUIET_MODULES = 4


def qr_matrix(text: str) -> list[list[bool]]:
    """The modules of a QR code for `text`, True for a dark module."""
    return [[bool(cell) for cell in row] for row in segno.make(text, error="m", micro=False).matrix]


def read_line(line: str) -> tuple[str, str] | None:
    """One line `mm-overlay` printed, as (kind, value), or None for a line this page does not use."""
    line = line.strip()
    for prefix, kind in (
        ("pairing phrase:", "phrase"),
        ("QR text:", "qr"),
        ("mailbox: serving", "mailbox"),
        ("paired:", "paired"),
        ("the phone declined", "declined"),
        ("pairing failed:", "failed"),
    ):
        if line.startswith(prefix):
            return kind, line[len(prefix):].strip() if kind != "paired" and kind != "declined" else line
    return None


class QrView(QWidget):
    """Draws a QR code, black on white with a quiet zone."""

    def __init__(self):
        super().__init__()
        self._matrix: list[list[bool]] = []
        self.setMinimumSize(120, 120)
        self.setAccessibleName("Pairing QR code")

    def set_text(self, text: str) -> None:
        self._matrix = qr_matrix(text) if text else []
        self.update()

    def has_code(self) -> bool:
        return bool(self._matrix)

    def paintEvent(self, _event) -> None:  # noqa: N802 (Qt)
        painter = QPainter(self)
        painter.fillRect(self.rect(), QColor("white"))
        if not self._matrix:
            return
        total = len(self._matrix) + 2 * QUIET_MODULES
        size = min(self.width(), self.height())
        cell = size / total
        painter.setPen(Qt.PenStyle.NoPen)
        painter.setBrush(QColor("black"))
        for y, row in enumerate(self._matrix):
            for x, dark in enumerate(row):
                if dark:
                    painter.drawRect(QRectF((x + QUIET_MODULES) * cell, (y + QUIET_MODULES) * cell, cell + 0.5, cell + 0.5))


class ConnectPage(Page):
    def __init__(self):
        super().__init__("Connect phone")
        self.process: QProcess | None = None
        # Tests put a script here: the program and arguments that stand in for `mm-overlay`.
        self.launcher: list[str] | None = None
        self.program = QLineEdit(shutil.which("mm-overlay") or "mm-overlay")
        self.program.setAccessibleName("mm-overlay program")
        self.cli = QLineEdit(shutil.which("model-mistress") or "model-mistress")
        self.cli.setAccessibleName("model-mistress program")
        self.name = QLineEdit("phone")
        self.name.setAccessibleName("Name for this phone's key")
        self.phrase = QLabel()
        font = QFont(self.phrase.font())
        font.setPointSizeF(max(font.pointSizeF(), 9) * 1.6)
        font.setBold(True)
        self.phrase.setFont(font)
        self.phrase.setTextInteractionFlags(Qt.TextInteractionFlag.TextSelectableByMouse)
        self.phrase.setAccessibleName("Pairing phrase")
        self.qr_text = QPlainTextEdit()
        self.qr_text.setReadOnly(True)
        self.qr_text.setMaximumHeight(48)
        self.qr_text.setAccessibleName("QR code text")
        self.qr = QrView()
        self.start = QPushButton("Start pairing")
        self.start.clicked.connect(self.begin)
        self.stop = QPushButton("Stop")
        self.stop.clicked.connect(self.end)
        self.stop.setEnabled(False)

        intro = QLabel(
            "Pair a phone in one step. Start pairing runs mm-overlay, which makes a hub key for the phone and shows a phrase and "
            "a QR code. On the phone open Models, then Pair with a phrase or QR code, and scan the code or type the phrase. "
            "The phone and this computer must reach each other on the network while pairing. The phrase works once, for 5 minutes."
        )
        intro.setWordWrap(True)
        form = QFormLayout()
        form.addRow("mm-overlay program", self.program)
        form.addRow("model-mistress program", self.cli)
        form.addRow("Name for the phone", self.name)
        buttons = QHBoxLayout()
        buttons.addWidget(self.start)
        buttons.addWidget(self.stop)
        buttons.addStretch(1)
        layout = QVBoxLayout(self)
        for widget in (intro,):
            layout.addWidget(widget)
        layout.addLayout(form)
        layout.addLayout(buttons)
        layout.addWidget(self.phrase)
        layout.addWidget(self.qr_text)
        layout.addWidget(self.qr, 1)
        layout.addWidget(self.status)

    # ---- running ----------------------------------------------------------------------------------------------

    def command(self) -> tuple[str, list[str]]:
        home = default_home()
        hub_address = urlparse(self.hub.url).netloc if self.hub else "127.0.0.1:8000"
        args = [
            "serve", "--home", str(home / "overlay"), "--hub", hub_address,
            "--cli", self.cli.text().strip() or "model-mistress", "--hub-home", str(home),
        ]
        if self.launcher:
            return self.launcher[0], self.launcher[1:] + args
        return self.program.text().strip() or "mm-overlay", args

    def begin(self) -> None:
        if self.process is not None:
            return
        name = "".join(c for c in self.name.text() if c.isalnum() or c in "-_") or "phone"
        program, args = self.command()
        process = QProcess(self)
        process.setProcessChannelMode(QProcess.ProcessChannelMode.MergedChannels)
        process.readyReadStandardOutput.connect(self._read)
        process.errorOccurred.connect(self._failed)
        process.finished.connect(self._finished)
        process.started.connect(lambda: process.write(f"pair {name}\n".encode()))
        self.process = process
        self.phrase.clear()
        self.qr_text.clear()
        self.qr.set_text("")
        self.start.setEnabled(False)
        self.stop.setEnabled(True)
        self.status.setText("Starting mm-overlay...")
        process.start(program, args)

    def end(self) -> None:
        if self.process is not None:
            self.process.kill()

    def _read(self) -> None:
        if self.process is None:
            return
        text = bytes(self.process.readAllStandardOutput()).decode("utf-8", "replace")
        for raw in text.splitlines():
            event = read_line(raw)
            if event is None:
                continue
            kind, value = event
            if kind == "phrase":
                self.phrase.setText(value)
                self.status.setText("Waiting for the phone (up to 5 minutes)...")
            elif kind == "qr":
                self.qr_text.setPlainText(value)
                self.qr.set_text(value)
            elif kind == "paired":
                self.status.setText("The phone took the pairing. It can now reach this hub through the overlay.")
                self.phrase.clear()
                self.qr_text.clear()
                self.qr.set_text("")
            elif kind == "declined":
                self.status.setText("The phone declined the pairing. Revoke the key made for it if it is not used.")
            elif kind == "failed":
                self.status.setText(f"Pairing failed: {value}")

    def _failed(self, error) -> None:
        if error == QProcess.ProcessError.FailedToStart:
            self.status.setText(f"Could not start {self.program.text().strip() or 'mm-overlay'}. Set its path above.")
            self._reset()

    def _finished(self, *_args) -> None:
        if self.process is not None and "took the pairing" not in self.status.text():
            self.status.setText("mm-overlay stopped.")
        self._reset()

    def _reset(self) -> None:
        self.process = None
        self.start.setEnabled(True)
        self.stop.setEnabled(False)
