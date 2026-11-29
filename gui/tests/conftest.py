"""Test-session setup for the GUI suite.

A hub call still running on the Qt thread pool when the test process exits makes Qt abort during shutdown (Windows
reports 0xC0000409 after every test has passed). The session therefore waits for the pool to drain before it exits.
"""

from __future__ import annotations

from PySide6.QtCore import QThreadPool


def pytest_sessionfinish(session, exitstatus) -> None:  # noqa: ARG001 - pytest's hook signature
    QThreadPool.globalInstance().waitForDone(10_000)
