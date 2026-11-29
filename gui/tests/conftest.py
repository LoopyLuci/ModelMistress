"""Test-session setup for the GUI suite.

Two things can go wrong after every test has passed, both in Qt's shutdown rather than in a test:

- A hub call still running on the Qt thread pool when the run ends aborts Qt. The session waits for the pool to drain.
- On Windows the interpreter's own teardown can still abort the process (0xC0000409), which would turn a passing run into
  a failing gate. Once pytest has printed its summary, the run therefore ends the process itself with pytest's status.
"""

from __future__ import annotations

import os
import sys

from PySide6.QtCore import QThreadPool

_status = 0


def pytest_sessionfinish(session, exitstatus) -> None:  # noqa: ARG001 - pytest's hook signature
    global _status
    _status = int(exitstatus)
    QThreadPool.globalInstance().waitForDone(10_000)


def pytest_unconfigure(config) -> None:  # noqa: ARG001 - pytest's hook signature
    sys.stdout.flush()
    sys.stderr.flush()
    os._exit(_status)
