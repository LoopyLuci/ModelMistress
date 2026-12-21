"""The Connect phone page: the QR code, the lines it reads, and a run against a stand-in for mm-overlay."""

from __future__ import annotations

import os
import sys
import textwrap
import time

os.environ.setdefault("QT_QPA_PLATFORM", "offscreen")

import pytest  # noqa: E402
from PySide6.QtWidgets import QApplication  # noqa: E402

from mm_gui.connect_page import ConnectPage, QrView, qr_matrix, read_line  # noqa: E402

QR = "transferd-pair:1?c=4217-absurd-aftermath-acme&m=wss%3A%2F%2F192.168.1.5%3A7701%23ab12"


@pytest.fixture(scope="module")
def app():
    return QApplication.instance() or QApplication([])


def wait(app, condition, seconds=15.0):
    end = time.time() + seconds
    while time.time() < end:
        app.processEvents()
        if condition():
            return True
        time.sleep(0.02)
    return False


def test_the_qr_matrix_is_square_and_has_dark_and_light_modules():
    m = qr_matrix(QR)
    assert len(m) == len(m[0]) >= 21
    assert any(any(row) for row in m) and not all(all(row) for row in m)


def test_lines_from_mm_overlay_are_read():
    assert read_line("pairing phrase: 4217-absurd-aftermath-acme") == ("phrase", "4217-absurd-aftermath-acme")
    assert read_line("QR text:        " + QR) == ("qr", QR)
    assert read_line('paired: the phone took the pairing; its hub key is "phone"')[0] == "paired"
    assert read_line("pairing failed: no key")[0] == "failed"
    assert read_line("node:    abc") is None


def test_the_qr_view_draws_once_it_has_text(app):
    view = QrView()
    assert not view.has_code()
    view.set_text(QR)
    assert view.has_code()
    view.resize(260, 260)
    assert not view.grab().isNull()


FAKE = textwrap.dedent(
    f"""
    import sys
    print("node: x", flush=True)
    for line in sys.stdin:
        if line.startswith("pair"):
            print("pairing phrase: 4217-absurd-aftermath-acme", flush=True)
            print("QR text:        {QR}", flush=True)
            print('paired: the phone took the pairing; its hub key is "phone"', flush=True)
            break
    """
)


def test_the_page_runs_the_program_and_shows_the_phrase_then_the_result(app, tmp_path):
    script = tmp_path / "fake_overlay.py"
    script.write_text(FAKE)
    page = ConnectPage()
    page.launcher = [sys.executable, str(script)]
    page.begin()
    assert not page.start.isEnabled() and page.stop.isEnabled()
    assert wait(app, lambda: "took the pairing" in page.status.text())
    assert wait(app, lambda: not page.stop.isEnabled())


def test_a_missing_program_is_reported(app):
    page = ConnectPage()
    page.program.setText("definitely-not-a-program-mm")
    page.begin()
    assert wait(app, lambda: "Could not start" in page.status.text())
    assert page.start.isEnabled()
