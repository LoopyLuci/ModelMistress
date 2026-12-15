"""The Agents page: the orchestrator's tasks, projects, lanes, provider policy and spend, and every setting. It speaks the
hub's operations (agents.*, task.*, project.*, provider.policy.*; docs/agents.md). The orchestrator is off until the owner
switches it on here, and so is publishing. A refusal from the hub is shown in plain words, never hidden."""

from __future__ import annotations

from typing import Any, Callable

from PySide6.QtCore import QObject, Qt, Signal
from PySide6.QtWidgets import (
    QAbstractItemView,
    QCheckBox,
    QComboBox,
    QFormLayout,
    QGroupBox,
    QHBoxLayout,
    QLabel,
    QLineEdit,
    QListWidget,
    QMessageBox,
    QPlainTextEdit,
    QPushButton,
    QScrollArea,
    QSpinBox,
    QTableWidget,
    QTableWidgetItem,
    QTabWidget,
    QVBoxLayout,
    QWidget,
)

from mm_gui.hub import Hub, HubError
from mm_gui.pagebase import Page
from mm_gui.tasks import run_task

TASK_STATES = ["queued", "blocked", "leased", "running", "verifying", "publishing", "succeeded", "failed", "cancelled", "needs_owner"]
STATE_TEXT = {
    "queued": "waiting for a free slot",
    "blocked": "waiting for tasks it depends on",
    "leased": "taken by the queue",
    "running": "the agent is working",
    "verifying": "checking the result",
    "publishing": "publishing the result",
    "succeeded": "done",
    "failed": "failed",
    "cancelled": "cancelled",
    "needs_owner": "waiting for your approval",
}
PROFILES = [
    ("local_only", "Local only", "Only models on your own machines see this project."),
    ("trusted", "Trusted", "Also providers that keep nothing and do not train on it."),
    ("open", "Open", "Any provider you switched on. For public data only."),
]
INTERNET = [
    ("none", "No internet", "The agent reaches nothing but its model."),
    ("allowlist", "Listed sites only", "Only the sites you list."),
    ("read_only_fetch", "Read-only fetch", "The agent may read web pages, nothing else."),
    ("open", "Open", "Anything on the internet."),
]
DATA_CLASSES = [("public", "Public"), ("working", "Working files"), ("confidential", "Confidential"), ("personal", "Personal")]
MODES = [
    ("work", "Work", "The agent may change files in its copy; the change is kept as a bundle."),
    ("audit", "Audit", "Read only: the agent looks and reports. Any change is refused."),
    ("safe", "Safe", "The most careful mode: smaller steps, the checks run before anything is kept."),
]
BACKENDS = [
    ("auto", "Automatic", "The first confinement this machine can prove works."),
    ("wsl", "Windows Subsystem for Linux", "A throw-away Linux distro per attempt."),
    ("linux", "Linux sandbox", "Namespaces on a Linux machine (needs the mm-agent program next to the hub)."),
    ("appcontainer", "Windows app container", "A locked-down Windows process with no network but the model route."),
]
ERRORS = {
    "orchestrator_off": "The orchestrator is off, so no task is accepted. Turn it on in Agents, Settings.",
    "no_lane": "No lane can take this task: none is switched on that the project allows, with a provider that may see this data. "
    "Check the project, the lane and the provider policy.",
    "nothing_to_approve": "There is nothing to approve: this task has no flagged paths waiting for you.",
    "refused": "The queue refused this change. Its state may have moved on; reload and try again.",
    "not_found": "That item no longer exists.",
    "invalid": "A value is not allowed. Nothing was changed.",
    "forbidden": "The hub refused this. These controls work from this machine with the owner token only.",
    "owner_token_local_only": "The hub accepts the owner token from the machine it runs on only.",
}

# (path, label, help, kind, minimum). kind: bool, int, text, lines. One table drives every plain setting.
GENERAL = [
    (("lease_secs",), "Hold a task for a running attempt (seconds)", "If the hub stops, the task goes back in the queue after this long.", "int", 1),
    (("backoff_secs",), "First wait before a retry (seconds)", "Doubles after each failed attempt.", "int", 1),
    (("backoff_max_secs",), "Longest wait before a retry (seconds)", "The doubling stops here.", "int", 1),
    (("quota_wait_secs",), "Wait when a provider is out of quota (seconds)", "A task waits instead of failing.", "int", 1),
    (("poll_ms",), "How often the queue looks for work (milliseconds)", "At least 20.", "int", 20),
    (("token_max_requests",), "Most calls one attempt may make", "The run token stops working after this many calls.", "int", 1),
    (("token_max_tokens",), "Most tokens one attempt may use", "The run token stops working after this many tokens.", "int", 1),
]
SLOTS = [
    (("slots", "global"), "Tasks at once, in all", "The most tasks running together.", "int", 1),
    (("slots", "per_lane"), "Tasks at once per lane", "Unless a lane has its own number.", "int", 1),
    (("slots", "per_project"), "Tasks at once per project", "Unless a project has its own number.", "int", 1),
    (("slots", "per_provider"), "Tasks at once per provider", "Unless a provider has its own number.", "int", 1),
]
RUN = [
    (("run", "scope_check"), "Refuse changes outside the task's scope", "Also refuses any change in audit mode.", "bool", 0),
    (("run", "verify"), "Run the task's checks after the agent ends", "The checks run inside the sandbox.", "bool", 0),
    (("run", "bundle"), "Keep the change as a bundle", "Work mode only. Publishing needs a bundle.", "bool", 0),
    (("run", "audit_readonly_files"), "Make files read-only during an audit", "Extra protection on top of refusing changes.", "bool", 0),
    (("run", "probe_cache"), "Remember that the sandbox passed its test", "Off: the test runs before every attempt.", "bool", 0),
    (("run", "probe_cache_secs"), "How long a passed sandbox test is remembered (seconds)", "", "int", 1),
    (("run", "memory_mib"), "Memory an attempt may use (MiB)", "", "int", 1),
    (("run", "max_processes"), "Most processes an attempt may start", "", "int", 1),
    (("run", "cpu_percent"), "CPU an attempt may use (percent)", "100 is one full core.", "int", 1),
    (("run", "verify_timeout_secs"), "Longest a check may run (seconds)", "", "int", 1),
    (("run", "max_report_bytes"), "Largest report kept (bytes)", "", "int", 1),
    (("run", "max_log_bytes"), "Largest log kept (bytes)", "", "int", 1),
    (("run", "shell"), "Program that runs a check line inside the sandbox (one word per line)", "", "lines", 0),
    (("run", "exclude"), "Names left out of the workspace copy (one per line)", "For example node_modules.", "lines", 0),
]
PUBLISH = [
    (("publish", "scope_check"), "Every changed path must be inside the scope", "", "bool", 0),
    (("publish", "secret_scan"), "Scan added lines for credentials", "A hit stops the push.", "bool", 0),
    (("publish", "flag_check"), "Ask me before pushing CI, hook, agent-rule or script changes", "The task waits for your approval.", "bool", 0),
    (("publish", "open_pr"), "Open a pull request after the push", "Off: the branch is pushed and nothing else happens.", "bool", 0),
    (("publish", "draft"), "Make the pull request a draft", "", "bool", 0),
    (("publish", "max_bundle_bytes"), "Largest bundle (bytes)", "", "int", 1),
    (("publish", "max_file_bytes"), "Largest file (bytes)", "", "int", 1),
    (("publish", "max_total_bytes"), "Largest total change (bytes)", "", "int", 1),
    (("publish", "max_files"), "Most files", "", "int", 1),
    (("publish", "max_commits"), "Most commits", "", "int", 1),
    (("publish", "author_name"), "Name on the commit", "", "text", 0),
    (("publish", "author_email"), "Address on the commit", "", "text", 0),
]


def explain(error: Exception | str, code: str = "") -> str:
    """The words for an error from an operation: the code's plain explanation plus the hub's own message."""
    message = str(error)
    code = code or getattr(error, "code", "")
    if code not in ERRORS:
        code = next((c for c in ERRORS if c in message), "")
    if not code:
        return message
    plain = ERRORS[code]
    return plain if not message or plain in message or message == code else f"{plain} ({message})"


def lines(text: str) -> list[str]:
    return [line.strip() for line in text.splitlines() if line.strip()]


def patch_for(path: tuple[str, ...], value: Any) -> dict:
    """The partial body of agents.settings.set that changes one setting."""
    for key in reversed(path):
        value = {key: value}
    return value


def get_path(obj: Any, path: tuple[str, ...]) -> Any:
    for key in path:
        if not isinstance(obj, dict):
            return None
        obj = obj.get(key)
    return obj


def fmt_bytes(n: int | None) -> str:
    if n is None:
        return "-"
    if n < 1024:
        return f"{n} B"
    if n < 1024 * 1024:
        return f"{n / 1024:.1f} KB"
    return f"{n / 1024 / 1024:.1f} MB"


def dollars(n: float | None) -> str:
    return "-" if n is None else f"${n:.4f}" if n < 1 else f"${n:.2f}"


def bar(share: float, width: int = 20) -> str:
    return "#" * round(max(0.0, min(1.0, share)) * width)


def _combo(choices: list[tuple], name: str, *, blank: str | None = None) -> QComboBox:
    box = QComboBox()
    box.setAccessibleName(name)
    if blank is not None:
        box.addItem(blank, "")
    for value, label, *rest in choices:
        box.addItem(label, value)
        if rest:
            box.setItemData(box.count() - 1, rest[0], Qt.ItemDataRole.ToolTipRole)
    return box


def _pick(box: QComboBox, value: Any) -> None:
    box.setCurrentIndex(max(0, box.findData("" if value is None else value)))


def _table(columns: list[str], name: str) -> QTableWidget:
    t = QTableWidget(0, len(columns))
    t.setHorizontalHeaderLabels(columns)
    t.setSelectionBehavior(QAbstractItemView.SelectionBehavior.SelectRows)
    t.setSelectionMode(QAbstractItemView.SelectionMode.SingleSelection)
    t.setEditTriggers(QAbstractItemView.EditTrigger.NoEditTriggers)
    t.verticalHeader().setVisible(False)
    t.horizontalHeader().setStretchLastSection(True)
    t.setAccessibleName(name)
    return t


def _fill(table: QTableWidget, rows: list[list[str]]) -> None:
    table.setRowCount(len(rows))
    for r, row in enumerate(rows):
        for c, text in enumerate(row):
            table.setItem(r, c, QTableWidgetItem(str(text)))


def _text(name: str, height: int = 60) -> QPlainTextEdit:
    box = QPlainTextEdit()
    box.setAccessibleName(name)
    box.setMaximumHeight(height)
    return box


def _line(name: str) -> QLineEdit:
    box = QLineEdit()
    box.setAccessibleName(name)
    return box


class _Reply(QObject):
    done = Signal(object)


class _Section(QWidget):
    """One tab. It calls the hub through the page, so a failure lands in the page's status line in plain words."""

    def __init__(self, page: "AgentsPage"):
        super().__init__()
        self.page = page
        self.note = QLabel()
        self.note.setWordWrap(True)
        self.note.setAccessibleName("Note")

    def call(self, what: str, op: str, args: dict | None, done: Callable[[Any], None] | None = None,
             failed: Callable[[], None] | None = None) -> None:
        # Reading what a tab shows is silent when it works, so a refusal shown a moment ago is not wiped by the reload after it.
        self.page.call(what, op, args, done, failed, quiet=what.startswith("Reading"))

    def refresh(self) -> None:
        """Read what the tab shows."""


class TasksSection(_Section):
    COLUMNS = ["Task", "Project", "State", "Tries", "Lane", "What"]

    def __init__(self, page):
        super().__init__(page)
        self.state_filter = _combo([(s, f"{s}: {STATE_TEXT[s]}") for s in TASK_STATES], "State", blank="all states")
        self.state_filter.activated.connect(lambda _i: self.refresh())
        self.project_filter = _line("Project")
        self.project_filter.setPlaceholderText("all projects")
        self.project_filter.editingFinished.connect(self.refresh)
        reload = QPushButton("Reload")
        reload.clicked.connect(self.refresh)
        self.queue_state = QLabel()
        self.queue_state.setAccessibleName("Queue")
        self.pause_button = QPushButton("Pause queue")
        self.pause_button.setToolTip("No new task starts; running ones finish. This is for the whole queue, not one task.")
        self.pause_button.clicked.connect(lambda: self._queue("task.pause", "The queue is paused. Running tasks finish; nothing new starts."))
        self.resume_button = QPushButton("Resume queue")
        self.resume_button.clicked.connect(lambda: self._queue("task.resume", "The queue is running again."))
        self.table = _table(self.COLUMNS, "Tasks")
        self.table.itemSelectionChanged.connect(self._selected)
        self.detail = QPlainTextEdit()
        self.detail.setReadOnly(True)
        self.detail.setAccessibleName("Task detail")
        self.approve_button = QPushButton("Approve flagged paths")
        self.approve_button.setToolTip("Your yes for CI, hook, agent-rule or script changes. The stored result is published; the agent does not run again.")
        self.approve_button.clicked.connect(lambda: self._act("task.approve", "Approved. The stored result is published."))
        self.retry_button = QPushButton("Retry")
        self.retry_button.clicked.connect(lambda: self._act("task.retry", "Queued again."))
        self.cancel_button = QPushButton("Cancel task")
        self.cancel_button.clicked.connect(lambda: self._act("task.cancel", "Cancelled."))
        self.project = _line("New task project")
        self.lane = _line("New task lane")
        self.lane.setPlaceholderText("lane (optional)")
        self.brief = _text("New task brief", 80)
        self.checks = _text("New task checks")
        self.queue_button = QPushButton("Queue task")
        self.queue_button.clicked.connect(self._submit)
        self.rows: list[dict] = []

        top = QHBoxLayout()
        for w in (self.state_filter, self.project_filter, reload, self.queue_state, self.pause_button, self.resume_button):
            top.addWidget(w)
        buttons = QHBoxLayout()
        for w in (self.approve_button, self.retry_button, self.cancel_button):
            buttons.addWidget(w)
        buttons.addStretch(1)
        new = QGroupBox("Queue a new task")
        form = QFormLayout(new)
        form.addRow("Project", self.project)
        form.addRow("Lane (optional)", self.lane)
        form.addRow("What the agent should do", self.brief)
        form.addRow("Checks afterwards (one command per line)", self.checks)
        form.addRow(self.queue_button)
        layout = QVBoxLayout(self)
        layout.addWidget(self.note)
        layout.addLayout(top)
        layout.addWidget(self.table, 2)
        layout.addLayout(buttons)
        layout.addWidget(self.detail, 2)
        layout.addWidget(new)
        self._buttons()

    def refresh(self) -> None:
        args: dict = {}
        if self.state_filter.currentData():
            args["state"] = self.state_filter.currentData()
        if self.project_filter.text().strip():
            args["project"] = self.project_filter.text().strip()

        def done(value: dict) -> None:
            self.rows = value["tasks"]
            _fill(self.table, [[t["id"], t["project"], t["state"], f"{t['attempts']} / {t['max_attempts']}", t["lane"] or "-",
                                t["brief"] + (f" ({t['reason']})" if t.get("reason") else "")] for t in self.rows])
            self._buttons()

        self.call("Reading the tasks", "task.list", args, done)
        self.call("Reading the queue", "agents.status", None, self._status)

    def _status(self, s: dict) -> None:
        self.paused = bool(s["paused"])
        counts = ", ".join(f"{k} {v}" for k, v in sorted(s["tasks"].items())) or "no tasks yet"
        self.queue_state.setText(("Queue paused. " if self.paused else "Queue not paused. ") + counts)
        self.pause_button.setEnabled(not self.paused)
        self.resume_button.setEnabled(self.paused)
        self.note.setText("" if s["enabled"] else "The orchestrator is off. Nothing runs and no task is accepted. Switch it on in Settings.")

    def selected_id(self) -> str | None:
        row = self.table.currentRow()
        return self.rows[row]["id"] if 0 <= row < len(self.rows) else None

    def _state(self) -> str:
        row = self.table.currentRow()
        return self.rows[row]["state"] if 0 <= row < len(self.rows) else ""

    def _buttons(self) -> None:
        state = self._state()
        self.approve_button.setEnabled(state == "needs_owner")
        self.retry_button.setEnabled(state in ("failed", "cancelled", "blocked", "needs_owner"))
        self.cancel_button.setEnabled(bool(state) and state not in ("succeeded", "failed", "cancelled"))

    def _selected(self) -> None:
        self._buttons()
        tid = self.selected_id()
        if tid is None:
            return
        results: dict = {}

        def got_task(value: dict) -> None:
            results["task"] = value
            self.call("Reading the bundle", "task.bundle", {"id": tid}, got_bundle)

        def got_bundle(value: dict) -> None:
            self.detail.setPlainText(self.describe(results["task"], value))

        self.call("Reading the task", "task.get", {"id": tid}, got_task)

    @staticmethod
    def describe(got: dict, bundle: dict) -> str:
        entry = got["task"]
        task = entry["task"]
        out = [f"{task['id'] if 'id' in task else ''} {entry['state']}: {STATE_TEXT.get(entry['state'], entry['state'])}".strip(),
               f"Project: {task.get('project', '')}", f"Brief: {task.get('brief', '')}",
               f"Lane and provider: {entry.get('lane') or '-'} / {entry.get('provider') or '-'}",
               f"Attempts: {entry.get('attempts', 0)} of {task.get('max_attempts', 0)}"]
        if entry.get("reason"):
            out.append(f"Why it is waiting: {entry['reason']}")
        b = bundle["bundle"]
        out.append("")
        out.append("Bundle: " + (f"kept, {fmt_bytes(b.get('bytes'))}" if b["present"] else "none"))
        out.append("Published: " + ("yes" if bundle.get("published") else "no"))
        if bundle.get("not_published_because"):
            out.append(f"Not published because: {bundle['not_published_because']}")
        for key, title in (("changed", "Changed"), ("flagged", "Flagged (CI, hooks, agent rules, scripts)"), ("out_of_scope", "Outside the task's scope")):
            if bundle.get(key):
                out.append(f"{title}:")
                out += [f"  {p}" for p in bundle[key]]
        if bundle.get("flagged"):
            out.append("Flagged paths: " + ("approved" if bundle.get("approved") else "waiting for you"))
        if entry.get("report"):
            out += ["", "Report:", entry["report"]]
        return "\n".join(out)

    def _act(self, op: str, done_text: str) -> None:
        tid = self.selected_id()
        if tid is None:
            return

        def done(_value: Any) -> None:
            self.page.status.setText(done_text)
            self.refresh()

        self.call("Changing the task", op, {"id": tid}, done)

    def _queue(self, op: str, done_text: str) -> None:
        def done(_value: Any) -> None:
            self.refresh()
            self.page.status.setText(done_text)

        self.call("Changing the queue", op, {}, done)

    def _submit(self) -> None:
        project, brief = self.project.text().strip(), self.brief.toPlainText().strip()
        if not project or not brief:
            self.page.status.setText("A task needs a project and what the agent should do.")
            return
        args: dict = {"project": project, "brief": brief}
        if self.lane.text().strip():
            args["lane"] = self.lane.text().strip()
        if lines(self.checks.toPlainText()):
            args["verify"] = lines(self.checks.toPlainText())

        def done(value: dict) -> None:
            self.brief.clear()
            self.checks.clear()
            self.refresh()
            self.page.status.setText(f"The task {value['id']} is queued ({value['state']}).")

        self.call("Queueing the task", "task.submit", args, done)


class ProjectsSection(_Section):
    def __init__(self, page):
        super().__init__(page)
        self.listing = QListWidget()
        self.listing.setAccessibleName("Projects")
        self.listing.currentRowChanged.connect(self._pick)
        new = QPushButton("New project")
        new.clicked.connect(self.start_new)
        self.id = _line("Project id")
        self.data_class = _combo(DATA_CLASSES, "Data class")
        _pick(self.data_class, "working")
        self.profile = _combo([(p, f"{label}: {what}") for p, label, what in PROFILES], "Profile", blank="Use the hub's default")
        self.internet = _combo([(p, f"{label}: {what}") for p, label, what in INTERNET], "Internet level", blank="Use the hub's default")
        self.domains = _text("Allowed sites")
        self.allow_paid = _combo([("yes", "Allowed: the agent may use models that cost money"), ("no", "Not allowed: free and local models only")],
                                 "Allow paid models", blank="Use the hub's default")
        self.providers = _text("Allowed providers")
        self.lanes = _text("Allowed lanes")
        self.may_write = QCheckBox("The agent may change files (off: audit only)")
        self.may_write.setAccessibleName("May write")
        self.open_pr = QCheckBox("Open a pull request for its result (only when publishing is on)")
        self.open_pr.setAccessibleName("Open a pull request")
        self.repo = _line("Repository folder")
        self.remote = _line("Remote")
        self.forge_repo = _line("Forge repository")
        self.base_branch = _line("Base branch")
        self.base_commit = _line("Base commit")
        self.scope = _text("Scope", 70)
        self.save_button = QPushButton("Save project")
        self.save_button.clicked.connect(self.save)
        self.effective = QLabel()
        self.effective.setWordWrap(True)
        self.effective.setAccessibleName("What applies")
        self.projects: list[dict] = []
        self.is_new = True

        form = QFormLayout()
        for label, widget in (
            ("Name (the repository's id)", self.id), ("Kind of data", self.data_class), ("Which models may see it", self.profile),
            ("Internet for the agent", self.internet), ("Sites it may reach (one per line)", self.domains), ("Paid models", self.allow_paid),
            ("Providers it may use (one per line)", self.providers), ("Lanes it may use (one per line)", self.lanes),
            ("", self.may_write), ("", self.open_pr), ("Folder on this machine", self.repo), ("Remote (where to push)", self.remote),
            ("Forge repository (owner/name)", self.forge_repo), ("Base branch", self.base_branch),
            ("Base commit (blank: the branch head)", self.base_commit), ("Scope: paths a task may change (one per line)", self.scope),
        ):
            form.addRow(label, widget)
        side = QVBoxLayout()
        side.addWidget(new)
        side.addWidget(self.listing)
        layout = QHBoxLayout(self)
        layout.addLayout(side, 1)
        right = QVBoxLayout()
        right.addWidget(self.note)
        right.addWidget(self.effective)
        right.addLayout(form)
        right.addWidget(self.save_button)
        layout.addLayout(right, 3)
        self.start_new()

    def refresh(self) -> None:
        def done(value: dict) -> None:
            keep = self.id.text() if not self.is_new else ""
            self.projects = value["projects"]
            self.listing.blockSignals(True)
            self.listing.clear()
            self.listing.addItems([p["id"] for p in self.projects])
            self.listing.blockSignals(False)
            for i, p in enumerate(self.projects):
                if p["id"] == keep:
                    self.listing.setCurrentRow(i)
                    self._show(p)

        self.call("Reading the projects", "project.list", None, done)

    def start_new(self) -> None:
        self.is_new = True
        self._show({"id": "", "data_class": "working", "profile": None, "internet": None, "internet_domains": [], "allow_paid": None,
                    "allowed_providers": [], "allowed_lanes": [], "may_write": False, "open_pr": False, "effective": None,
                    "agent": {"repo": None, "remote": None, "forge_repo": None, "base_branch": "main", "base_commit": None, "scope": []}})
        self.id.setEnabled(True)

    def _pick(self, row: int) -> None:
        if 0 <= row < len(self.projects):
            self.is_new = False
            self._show(self.projects[row])
            self.id.setEnabled(False)

    def _show(self, p: dict) -> None:
        agent = p["agent"]
        self.id.setText(p["id"])
        _pick(self.data_class, p["data_class"])
        _pick(self.profile, p["profile"])
        _pick(self.internet, p["internet"])
        self.domains.setPlainText("\n".join(p["internet_domains"]))
        _pick(self.allow_paid, None if p["allow_paid"] is None else "yes" if p["allow_paid"] else "no")
        self.providers.setPlainText("\n".join(p["allowed_providers"]))
        self.lanes.setPlainText("\n".join(p["allowed_lanes"]))
        self.may_write.setChecked(p["may_write"])
        self.open_pr.setChecked(p["open_pr"])
        self.repo.setText(agent.get("repo") or "")
        self.remote.setText(agent.get("remote") or "")
        self.forge_repo.setText(agent.get("forge_repo") or "")
        self.base_branch.setText(agent.get("base_branch") or "main")
        self.base_commit.setText(agent.get("base_commit") or "")
        self.scope.setPlainText("\n".join(agent.get("scope") or []))
        eff = p.get("effective")
        self.effective.setText("" if not eff else
                               f"What applies now: {eff['profile']}, internet {eff['internet']}, paid models {'allowed' if eff['allow_paid'] else 'not allowed'}.")

    def args(self) -> dict:
        blank = lambda s: s.strip() or None  # noqa: E731
        paid = self.allow_paid.currentData()
        return {
            "id": self.id.text().strip(), "data_class": self.data_class.currentData(),
            "profile": self.profile.currentData() or None, "internet": self.internet.currentData() or None,
            "internet_domains": lines(self.domains.toPlainText()), "allow_paid": None if not paid else paid == "yes",
            "allowed_providers": lines(self.providers.toPlainText()), "allowed_lanes": lines(self.lanes.toPlainText()),
            "may_write": self.may_write.isChecked(), "open_pr": self.open_pr.isChecked(),
            "repo": blank(self.repo.text()), "remote": blank(self.remote.text()), "forge_repo": blank(self.forge_repo.text()),
            "base_branch": self.base_branch.text().strip() or "main", "base_commit": blank(self.base_commit.text()),
            "scope": lines(self.scope.toPlainText()),
        }

    def save(self) -> None:
        args = self.args()
        if not args["id"]:
            self.page.status.setText("A project needs a name.")
            return

        def done(p: dict) -> None:
            self.is_new = False
            self.page.status.setText(f"Saved {p['id']}.")
            self.refresh()

        self.call("Saving the project", "project.set", args, done)


class LanesSection(_Section):
    def __init__(self, page):
        super().__init__(page)
        self.listing = QListWidget()
        self.listing.setAccessibleName("Lanes")
        self.listing.currentRowChanged.connect(self._pick)
        new = QPushButton("New lane")
        new.clicked.connect(self.start_new)
        self.remove_button = QPushButton("Remove lane")
        self.remove_button.clicked.connect(self.remove)
        self.id = _line("Lane id")
        self.binary = _line("Program")
        self.provider = _line("Provider")
        self.model = _line("Model")
        self.base_url_env = _line("Base URL variable")
        self.token_env = _line("Token variable")
        self.args = _text("Arguments", 70)
        self.env = _text("Environment")
        self.stdin = QCheckBox("Send the task's brief on the program's standard input")
        self.stdin.setAccessibleName("Brief on stdin")
        self.enabled = QCheckBox("Switched on")
        self.enabled.setAccessibleName("Lane on")
        self.save_button = QPushButton("Save lane")
        self.save_button.clicked.connect(self.save)
        # A confirmation before a lane is removed; a test replaces it.
        self.confirm: Callable[[str], bool] = lambda text: QMessageBox.question(self, "Remove lane", text) == QMessageBox.StandardButton.Yes
        self.lanes: list[dict] = []
        self.is_new = True

        form = QFormLayout()
        for label, widget in (
            ("Name", self.id), ("Program", self.binary), ("Provider", self.provider), ("Model", self.model),
            ("Variable that gets the model's address", self.base_url_env), ("Variable that gets the run token", self.token_env),
            ("Arguments (one per line; {model} is replaced)", self.args), ("Other variables (NAME=value, one per line)", self.env),
            ("", self.stdin), ("", self.enabled),
        ):
            form.addRow(label, widget)
        help_ = QLabel("A lane is a program that does the work of a task, with the model it uses. A new lane starts switched off. "
                       "A task runs only in a lane that is on, that its project allows, and whose provider may see the project's data.")
        help_.setWordWrap(True)
        side = QVBoxLayout()
        side.addWidget(new)
        side.addWidget(self.listing)
        side.addWidget(self.remove_button)
        layout = QHBoxLayout(self)
        layout.addLayout(side, 1)
        right = QVBoxLayout()
        right.addWidget(help_)
        right.addWidget(self.note)
        right.addLayout(form)
        right.addWidget(self.save_button)
        layout.addLayout(right, 3)
        self.start_new()

    def refresh(self) -> None:
        def done(value: dict) -> None:
            self.lanes = value["lanes"]
            self.listing.blockSignals(True)
            self.listing.clear()
            for lane in self.lanes:
                self.listing.addItem(f"{lane['id']}  ({'on' if lane['enabled'] else 'off'})  {lane['binary']}")
            self.listing.blockSignals(False)
            if not self.lanes:
                self.note.setText("No lanes yet. Tasks are refused with \"no lane\" until one is on.")
            else:
                self.note.setText("")

        self.call("Reading the lanes", "agents.lane.list", None, done)

    def start_new(self) -> None:
        self.is_new = True
        self._show({"id": "", "enabled": False, "binary": "", "args": [], "base_url_env": None, "token_env": None, "env": {},
                    "brief_on_stdin": True, "provider": None, "model": None})
        self.id.setEnabled(True)

    def _pick(self, row: int) -> None:
        if 0 <= row < len(self.lanes):
            self.is_new = False
            self._show(self.lanes[row])
            self.id.setEnabled(False)

    def _show(self, lane: dict) -> None:
        self.id.setText(lane["id"])
        self.binary.setText(lane["binary"])
        self.provider.setText(lane.get("provider") or "")
        self.model.setText(lane.get("model") or "")
        self.base_url_env.setText(lane.get("base_url_env") or "")
        self.token_env.setText(lane.get("token_env") or "")
        self.args.setPlainText("\n".join(lane["args"]))
        self.env.setPlainText("\n".join(f"{k}={v}" for k, v in lane["env"].items()))
        self.stdin.setChecked(lane["brief_on_stdin"])
        self.enabled.setChecked(lane["enabled"])

    def parse_env(self) -> tuple[dict, list[str]]:
        env: dict[str, str] = {}
        bad: list[str] = []
        for line in lines(self.env.toPlainText()):
            key, sep, value = line.partition("=")
            if not sep or not key.strip():
                bad.append(line)
            else:
                env[key.strip()] = value
        return env, bad

    def save(self) -> None:
        env, bad = self.parse_env()
        if not self.id.text().strip() or not self.binary.text().strip():
            self.page.status.setText("A lane needs a name and a program.")
            return
        if bad:
            self.page.status.setText("These lines need NAME=value: " + ", ".join(bad))
            return
        blank = lambda s: s.strip() or None  # noqa: E731
        args = {"id": self.id.text().strip(), "enabled": self.enabled.isChecked(), "binary": self.binary.text().strip(),
                "args": [a for a in self.args.toPlainText().splitlines() if a != ""], "base_url_env": blank(self.base_url_env.text()),
                "token_env": blank(self.token_env.text()), "env": env, "brief_on_stdin": self.stdin.isChecked(),
                "provider": blank(self.provider.text()), "model": blank(self.model.text())}

        def done(lane: dict) -> None:
            self.is_new = False
            self.page.status.setText(f"Saved {lane['id']}.")
            self.refresh()

        self.call("Saving the lane", "agents.lane.set", args, done)

    def remove(self) -> None:
        row = self.listing.currentRow()
        if not 0 <= row < len(self.lanes):
            return
        lane = self.lanes[row]["id"]
        if not self.confirm(f"{lane} is taken out of the list. You can switch a lane off instead, which keeps its settings."):
            return

        def done(_value: Any) -> None:
            self.start_new()
            self.page.status.setText(f"{lane} was removed.")
            self.refresh()

        self.call("Removing the lane", "agents.lane.remove", {"id": lane}, done)


class ProvidersSection(_Section):
    def __init__(self, page):
        super().__init__(page)
        # defaults: each control saves when the owner changes it
        self.default_profile = _combo([(p, f"{label}: {what}") for p, label, what in PROFILES], "Default profile")
        self.default_profile.activated.connect(lambda _i: self._default({"profile": self.default_profile.currentData()}))
        self.default_internet = _combo([(p, f"{label}: {what}") for p, label, what in INTERNET], "Default internet")
        self.default_internet.activated.connect(lambda _i: self._default({"internet": self.default_internet.currentData()}))
        self.default_paid = QCheckBox("Allow models that cost money")
        self.default_paid.setAccessibleName("Default allow paid")
        self.default_paid.clicked.connect(lambda on: self._default({"allow_paid": bool(on)}))
        self.tokenless = QCheckBox("Let a request with no credentials pass while a sandboxed task runs (off is safer)")
        self.tokenless.setAccessibleName("Tokenless during runs")
        self.tokenless.clicked.connect(lambda on: self._default({"tokenless_during_runs": bool(on)}))
        defaults = QGroupBox("Hub-wide defaults (every project starts from these; each change is saved at once)")
        dl = QFormLayout(defaults)
        dl.addRow("Which models may see a project", self.default_profile)
        dl.addRow("Internet for agents", self.default_internet)
        dl.addRow(self.default_paid)
        dl.addRow(self.tokenless)

        # one provider's policy
        self.provider = QComboBox()
        self.provider.setAccessibleName("Provider")
        leave = "leave as is"
        self.p_enabled = _combo([("yes", "on"), ("no", "off")], "Provider enabled", blank=leave)
        self.p_free = _combo([("yes", "free"), ("no", "paid")], "Provider free", blank=leave)
        self.p_locality = _combo([("this_machine", "this machine"), ("own_devices", "my own devices"), ("third_party", "a third party")],
                                 "Provider locality", blank=leave)
        self.p_class = _combo([("none", "none (covers no data)")] + [(v, label) for v, label in DATA_CLASSES], "Provider data class", blank=leave)
        self.p_trains = _combo([("no", "no"), ("yes", "yes"), ("unknown", "unknown")], "Provider trains", blank=leave)
        self.p_retention = _line("Provider retention days")
        self.p_retention.setPlaceholderText("blank: leave, -1: unknown")
        self.p_save = QPushButton("Save provider policy")
        self.p_save.clicked.connect(self.save_provider)
        self.p_saved = QPlainTextEdit()
        self.p_saved.setReadOnly(True)
        self.p_saved.setMaximumHeight(80)
        self.p_saved.setAccessibleName("Saved provider record")
        provider_box = QGroupBox("A provider's policy (only the fields you change are sent)")
        pl = QFormLayout(provider_box)
        for label, w in (("Provider", self.provider), ("Used for tasks", self.p_enabled), ("Costs nothing", self.p_free),
                         ("Where it runs", self.p_locality), ("Most sensitive data it may see", self.p_class),
                         ("Trains on your data", self.p_trains), ("Days it keeps data", self.p_retention)):
            pl.addRow(label, w)
        pl.addRow(self.p_save)
        pl.addRow(self.p_saved)

        # spend
        self.record_usage = QCheckBox("Record what calls use and cost (counts and dollars only, never text)")
        self.record_usage.setAccessibleName("Record usage")
        self.record_usage.clicked.connect(lambda on: self._spend({"record_usage": bool(on)}))
        self.limits_on = QCheckBox("Enforce the caps")
        self.limits_on.setAccessibleName("Limits on")
        self.limits_on.clicked.connect(lambda on: self._spend({"limits_enabled": bool(on)}))
        self.refuse_unpriced = QCheckBox("Refuse a paid model that has no price while a cap applies")
        self.refuse_unpriced.setAccessibleName("Refuse unpriced")
        self.refuse_unpriced.clicked.connect(lambda on: self._spend({"refuse_unpriced": bool(on)}))
        self.per_day = _line("Daily cap")
        self.per_day.setPlaceholderText("dollars per day; blank: no cap")
        self.per_day_save = QPushButton("Save daily cap")
        self.per_day_save.clicked.connect(self.save_daily)
        self.caps = _table(["Kind", "Name", "Dollars per day"], "Caps")
        self.cap_kind = _combo([("projects", "project"), ("providers", "provider")], "New cap kind")
        self.cap_name = _line("New cap name")
        self.cap_amount = _line("New cap amount")
        add_cap = QPushButton("Add cap")
        add_cap.clicked.connect(self.add_cap)
        remove_cap = QPushButton("Remove selected cap")
        remove_cap.clicked.connect(self.remove_cap)
        spend_box = QGroupBox("Spend limits (dollars per UTC day; at a cap new calls are refused until the next day)")
        sl = QVBoxLayout(spend_box)
        for w in (self.record_usage, self.limits_on, self.refuse_unpriced):
            sl.addWidget(w)
        row = QHBoxLayout()
        for w in (self.per_day, self.per_day_save):
            row.addWidget(w)
        sl.addLayout(row)
        sl.addWidget(self.caps)
        row = QHBoxLayout()
        for w in (self.cap_kind, self.cap_name, self.cap_amount, add_cap, remove_cap):
            row.addWidget(w)
        sl.addLayout(row)

        # prices
        self.prices = _table(["Model", "Input per million", "Output per million", "Reasoning per million"], "Prices")
        self.price_key = _line("Price model")
        self.price_key.setPlaceholderText("provider/model")
        self.price_in = _line("Price input")
        self.price_out = _line("Price output")
        self.price_reason = _line("Price reasoning")
        self.price_reason.setPlaceholderText("optional")
        save_price = QPushButton("Save price")
        save_price.clicked.connect(self.save_price)
        remove_price = QPushButton("Remove selected price")
        remove_price.clicked.connect(self.remove_price)
        price_box = QGroupBox("Prices (dollars per million tokens; a paid model with no price has an unknown cost, counted apart)")
        prl = QVBoxLayout(price_box)
        prl.addWidget(self.prices)
        row = QHBoxLayout()
        for w in (self.price_key, self.price_in, self.price_out, self.price_reason, save_price, remove_price):
            row.addWidget(w)
        prl.addLayout(row)

        # usage
        self.group = _combo([(g, g) for g in ("task", "project", "provider", "model", "day")], "Group by", blank="latest calls")
        _pick(self.group, "provider")
        self.u_project = _line("Usage project")
        self.u_provider = _line("Usage provider")
        self.u_from = _line("Usage from")
        self.u_from.setPlaceholderText("YYYY-MM-DD")
        self.u_to = _line("Usage to")
        self.u_to.setPlaceholderText("YYYY-MM-DD")
        show = QPushButton("Show usage")
        show.clicked.connect(self.load_usage)
        self.totals = QLabel()
        self.totals.setWordWrap(True)
        self.totals.setAccessibleName("Usage totals")
        self.usage = _table(["Name", "Calls", "In", "Out", "Cost", "Unknown cost", "Share"], "Usage")
        usage_box = QGroupBox("Usage")
        ul = QVBoxLayout(usage_box)
        row = QHBoxLayout()
        for w in (self.group, self.u_project, self.u_provider, self.u_from, self.u_to, show):
            row.addWidget(w)
        ul.addLayout(row)
        ul.addWidget(self.totals)
        ul.addWidget(self.usage)

        layout = QVBoxLayout(self)
        layout.addWidget(self.note)
        for box in (defaults, provider_box, spend_box, price_box, usage_box):
            layout.addWidget(box)
        self.spend: dict = {}
        self.price_rows: list[str] = []
        self.cap_rows: list[tuple[str, str]] = []

    def refresh(self) -> None:
        def defaults(d: dict) -> None:
            _pick(self.default_profile, d["profile"])
            _pick(self.default_internet, d["internet"])
            self.default_paid.setChecked(d["allow_paid"])
            self.tokenless.setChecked(d["tokenless_during_runs"])

        self.call("Reading the defaults", "provider.policy.defaults.get", None, defaults)
        self.call("Reading the limits", "provider.policy.limits.get", None, self._show_spend)
        self.call("Reading the prices", "provider.policy.prices.get", None, lambda v: self._show_prices(v["prices"]))
        self.call("Reading the providers", "provider.list", None, self._show_providers)
        self.load_usage()

    def _show_providers(self, value: dict) -> None:
        self.provider.clear()
        for p in value.get("providers", []):
            self.provider.addItem(p["name"], p["id"])

    def _default(self, patch: dict) -> None:
        def done(d: dict) -> None:
            self.page.status.setText("Saved.")

        self.call("Saving the default", "provider.policy.defaults.set", patch, done, self.refresh)

    def _show_spend(self, s: dict) -> None:
        self.spend = s
        self.record_usage.setChecked(s["record_usage"])
        self.limits_on.setChecked(s["limits_enabled"])
        self.refuse_unpriced.setChecked(s["refuse_unpriced"])
        self.per_day.setText("" if s["per_day"] is None else str(s["per_day"]))
        self.cap_rows = [("projects", n) for n in sorted(s["projects"])] + [("providers", n) for n in sorted(s["providers"])]
        _fill(self.caps, [[kind[:-1], name, dollars(s[kind][name])] for kind, name in self.cap_rows])

    def _spend(self, patch: dict) -> None:
        def done(s: dict) -> None:
            self._show_spend(s)
            self.page.status.setText("Saved.")

        self.call("Saving the limits", "provider.policy.limits.set", patch, done, self.refresh)

    def save_daily(self) -> None:
        text = self.per_day.text().strip()
        try:
            cap = None if not text else float(text)
        except ValueError:
            self.page.status.setText("The daily cap must be a number of dollars, or blank for no cap.")
            return
        self._spend({"per_day": cap})

    def add_cap(self) -> None:
        name = self.cap_name.text().strip()
        try:
            amount = float(self.cap_amount.text())
        except ValueError:
            amount = -1
        if not name or amount < 0:
            self.page.status.setText("A cap needs a name and a number of dollars, zero or more.")
            return
        self._spend({self.cap_kind.currentData(): {name: amount}})
        self.cap_name.clear()
        self.cap_amount.clear()

    def remove_cap(self) -> None:
        row = self.caps.currentRow()
        if 0 <= row < len(self.cap_rows):
            kind, name = self.cap_rows[row]
            self._spend({kind: {name: None}})

    def _show_prices(self, prices: dict) -> None:
        self.price_rows = sorted(prices)
        _fill(self.prices, [[k, dollars(prices[k]["input_per_mtok"]), dollars(prices[k]["output_per_mtok"]),
                             "as output" if prices[k].get("reasoning_per_mtok") is None else dollars(prices[k]["reasoning_per_mtok"])]
                            for k in self.price_rows])

    def save_price(self) -> None:
        try:
            price: dict = {"input_per_mtok": float(self.price_in.text()), "output_per_mtok": float(self.price_out.text())}
            if self.price_reason.text().strip():
                price["reasoning_per_mtok"] = float(self.price_reason.text())
        except ValueError:
            self.page.status.setText("A price needs numbers: dollars per million tokens for input and output.")
            return
        key = self.price_key.text().strip()
        if not key:
            self.page.status.setText("A price needs a model, as provider/model or a bare model name.")
            return

        def done(v: dict) -> None:
            self._show_prices(v["prices"])
            self.page.status.setText("Price saved.")

        self.call("Saving the price", "provider.policy.prices.set", {"key": key, "price": price}, done)

    def remove_price(self) -> None:
        row = self.prices.currentRow()
        if 0 <= row < len(self.price_rows):
            self.call("Removing the price", "provider.policy.prices.set", {"key": self.price_rows[row], "price": None},
                      lambda v: self._show_prices(v["prices"]))

    def save_provider(self) -> None:
        pid = self.provider.currentData()
        if not pid:
            self.page.status.setText("Choose a provider first.")
            return
        args: dict = {"id": pid}
        for key, box in (("enabled", self.p_enabled), ("free", self.p_free)):
            if box.currentData():
                args[key] = box.currentData() == "yes"
        if self.p_locality.currentData():
            args["locality"] = self.p_locality.currentData()
        if self.p_class.currentData():
            args["max_data_class"] = None if self.p_class.currentData() == "none" else self.p_class.currentData()
        if self.p_trains.currentData():
            args["trains_on_data"] = self.p_trains.currentData()
        if self.p_retention.text().strip():
            try:
                days = int(self.p_retention.text())
            except ValueError:
                self.page.status.setText("Days must be a whole number, or -1 for unknown.")
                return
            args["retention_days"] = None if days < 0 else days

        def done(record: dict) -> None:
            import json

            self.p_saved.setPlainText(json.dumps(record, indent=2))
            self.page.status.setText("Provider policy saved.")

        self.call("Saving the provider policy", "provider.policy.set", args, done)

    def load_usage(self) -> None:
        args: dict = {}
        for key, widget in (("group_by", None), ("project", self.u_project), ("provider", self.u_provider), ("from", self.u_from), ("to", self.u_to)):
            value = self.group.currentData() if widget is None else widget.text().strip()
            if value:
                args[key] = value

        def done(u: dict) -> None:
            t = u["totals"]
            unknown = f" ({t['unknown_cost_calls']} calls with unknown cost, counted apart)" if t.get("unknown_cost_calls") else ""
            self.totals.setText(f"{t.get('calls', 0)} calls, {t.get('input_tokens', 0)} tokens in, {t.get('output_tokens', 0)} out, "
                                f"{dollars(t.get('cost_usd', 0.0))}{unknown}")
            groups = u.get("groups")
            if groups is not None:
                top = max([g["cost_usd"] for g in groups.values()] or [0.0])
                rows = [[name, g["calls"], g["input_tokens"], g["output_tokens"], dollars(g["cost_usd"]), g["unknown_cost_calls"],
                         bar(g["cost_usd"] / top if top else 0)] for name, g in sorted(groups.items(), key=lambda kv: -kv[1]["cost_usd"])]
            else:
                rows = [[r.get("task", ""), 1, r.get("input_tokens", 0), r.get("output_tokens", 0),
                         "unknown" if r.get("cost_usd") is None else dollars(r["cost_usd"]), 0, ""] for r in u.get("records", [])]
            _fill(self.usage, rows)

        self.call("Reading the usage", "provider.policy.usage", args, done)


class SettingsSection(_Section):
    def __init__(self, page):
        super().__init__(page)
        self.settings: dict = {}
        self.fields: list[tuple[tuple[str, ...], str, QWidget]] = []
        self.enabled = QCheckBox("Orchestrator on")
        self.enabled.setToolTip("Off by default. Off: no task is accepted and nothing runs. A task that was running is queued again when you switch it on.")
        self.enabled.setAccessibleName("Orchestrator on")
        self.enabled.clicked.connect(lambda on: self.set(("enabled",), bool(on)))
        self.paused = QCheckBox("Queue paused")
        self.paused.setToolTip("No new task starts; running ones finish.")
        self.paused.setAccessibleName("Queue paused")
        self.paused.clicked.connect(lambda on: self.set(("paused",), bool(on)))
        self.publishing = QCheckBox("Publishing on")
        self.publishing.setToolTip("Off by default. On: a finished task's branch agent/<task-id> is pushed and a draft pull request opened. "
                                   "Off: the result stays on this machine as a bundle.")
        self.publishing.setAccessibleName("Publishing on")
        self.publishing.clicked.connect(lambda on: self.set(("publish", "enabled"), bool(on)))
        self.mode = _combo([(m, f"{label}: {what}") for m, label, what in MODES], "Default mode")
        self.mode.activated.connect(lambda _i: self.set(("default_mode",), self.mode.currentData()))
        self.watchdog_on = QCheckBox("Watchdog on")
        self.watchdog_on.setAccessibleName("Watchdog on")
        self.watchdog_on.clicked.connect(lambda on: self.set(("watchdog_secs",), 300 if on else None))
        self.watchdog = self._spin("Watchdog seconds", 1)
        self.watchdog.editingFinished.connect(lambda: self._changed(("watchdog_secs",), self.watchdog.value()))
        switches = QGroupBox("Switches")
        sl = QFormLayout(switches)
        for w in (self.enabled, self.paused, self.publishing):
            sl.addRow(w)
        sl.addRow("What a task does when it names no mode", self.mode)
        row = QHBoxLayout()
        row.addWidget(self.watchdog_on)
        row.addWidget(self.watchdog)
        sl.addRow(row)
        sl.addRow(QLabel("The watchdog stops an attempt that has gone quiet. For now the hub keeps it satisfied and the attempt is bounded by its time limit."))

        self.backend = _combo([(b, f"{label}: {what}") for b, label, what in BACKENDS], "Sandbox backend")
        self.backend.activated.connect(lambda _i: self._sandbox({"backend": self.backend.currentData()}))
        self.wsl_base = _line("WSL base image")
        self.wsl_base.editingFinished.connect(lambda: self._sandbox({"wsl_base": self.wsl_base.text().strip() or None}))
        self.wsl_root = _line("WSL folder")
        self.wsl_root.editingFinished.connect(lambda: self._sandbox({"wsl_root": self.wsl_root.text().strip() or None}))
        self.offered = QLabel()
        self.offered.setAccessibleName("Backends offered")
        self.probe_button = QPushButton("Test the sandbox")
        self.probe_button.setToolTip("Runs each backend's proofs. It starts no agent.")
        self.probe_button.clicked.connect(self.probe)
        self.probe_result = QPlainTextEdit()
        self.probe_result.setReadOnly(True)
        self.probe_result.setMaximumHeight(90)
        self.probe_result.setAccessibleName("Sandbox test")
        sandbox = QGroupBox("Sandbox (every attempt runs confined; there is no unconfined choice)")
        bl = QFormLayout(sandbox)
        bl.addRow("Backend", self.backend)
        bl.addRow(self.offered)
        bl.addRow("WSL base image", self.wsl_base)
        bl.addRow("Folder for the WSL distros", self.wsl_root)
        bl.addRow(self.probe_button)
        bl.addRow(self.probe_result)

        # named slot overrides
        self.slot_kind = _combo([("lanes", "lane"), ("projects", "project"), ("providers", "provider")], "Slot kind")
        self.slot_name = _line("New slot name")
        self.slot_n = QSpinBox()
        self.slot_n.setAccessibleName("New slot number")
        self.slot_n.setRange(1, 1_000_000)
        add_slot = QPushButton("Add or change")
        add_slot.clicked.connect(self.add_slot)
        remove_slot = QPushButton("Remove selected")
        remove_slot.clicked.connect(self.remove_slot)
        self.slot_table = _table(["Kind", "Name", "At once"], "Own slot numbers")
        self.slot_rows: list[tuple[str, str]] = []

        layout = QVBoxLayout(self)
        layout.addWidget(self.note)
        layout.addWidget(switches)
        layout.addWidget(sandbox)
        layout.addWidget(self._group("How many tasks at once", SLOTS))
        own = QGroupBox("Own number for a lane, project or provider")
        ol = QVBoxLayout(own)
        ol.addWidget(self.slot_table)
        row = QHBoxLayout()
        for w in (self.slot_kind, self.slot_name, self.slot_n, add_slot, remove_slot):
            row.addWidget(w)
        ol.addLayout(row)
        layout.addWidget(own)
        layout.addWidget(self._group("Timing and budgets", GENERAL))
        layout.addWidget(self._group("What an attempt does", RUN))
        layout.addWidget(self._group("Publishing (only when publishing is on; no token is read here, the hub uses the machine's own forge sign-in)", PUBLISH))

    def _spin(self, name: str, minimum: int) -> QSpinBox:
        s = QSpinBox()
        s.setAccessibleName(name)
        s.setRange(minimum, 2_000_000_000)
        return s

    def _group(self, title: str, specs: list) -> QGroupBox:
        box = QGroupBox(title)
        form = QFormLayout(box)
        for path, label, help_, kind, minimum in specs:
            if kind == "bool":
                w: QWidget = QCheckBox(label)
                w.clicked.connect(lambda on, p=path: self.set(p, bool(on)))
                form.addRow(w)
            elif kind == "int":
                w = self._spin(label, minimum)
                w.editingFinished.connect(lambda p=path, w=w: self._changed(p, w.value()))
                form.addRow(label, w)
            elif kind == "lines":
                w = _text(label)
                w.setProperty("path", "/".join(path))
                form.addRow(label, w)
                save = QPushButton("Save")
                save.setAccessibleName(f"Save {label}")
                save.clicked.connect(lambda _c=False, p=path, w=w: self.set(p, lines(w.toPlainText())))
                form.addRow(save)
            else:
                w = _line(label)
                w.editingFinished.connect(lambda p=path, w=w: self._changed(p, w.text().strip()))
                form.addRow(label, w)
            w.setAccessibleName(label)
            if help_:
                w.setToolTip(help_)
            self.fields.append((path, kind, w))
        return box

    def refresh(self) -> None:
        self.call("Reading the settings", "agents.settings.get", None, self._show)
        self.call("Reading the sandbox", "agents.sandbox.get", None,
                  lambda v: self.offered.setText("This machine can offer: " + (", ".join(v["offered_here"]) or "nothing") + "."))

    def _show(self, s: dict) -> None:
        self.settings = s
        for widget, value in ((self.enabled, s["enabled"]), (self.paused, s["paused"]), (self.publishing, s["publish"]["enabled"]),
                              (self.watchdog_on, s["watchdog_secs"] is not None)):
            widget.setChecked(bool(value))
        _pick(self.mode, s["default_mode"])
        self.watchdog.setEnabled(s["watchdog_secs"] is not None)
        if s["watchdog_secs"] is not None:
            self.watchdog.setValue(s["watchdog_secs"])
        _pick(self.backend, s["sandbox"]["backend"])
        self.wsl_base.setText(s["sandbox"].get("wsl_base") or "")
        self.wsl_root.setText(s["sandbox"].get("wsl_root") or "")
        for path, kind, w in self.fields:
            value = get_path(s, path)
            if kind == "bool":
                w.setChecked(bool(value))
            elif kind == "int":
                w.setValue(int(value))
            elif kind == "lines":
                w.setPlainText("\n".join(value))
            else:
                w.setText(value or "")
        self.slot_rows = [(k, n) for k in ("lanes", "projects", "providers") for n in sorted(s["slots"][k])]
        _fill(self.slot_table, [[k[:-1], n, s["slots"][k][n]] for k, n in self.slot_rows])

    def set(self, path: tuple[str, ...], value: Any) -> None:
        def done(s: dict) -> None:
            self._show(s)
            self.page.status.setText("Saved.")
            self.page.refresh_status_note()

        self.call("Saving the setting", "agents.settings.set", patch_for(path, value), done, self.refresh)

    def _changed(self, path: tuple[str, ...], value: Any) -> None:
        if value != get_path(self.settings, path) and value != "":
            self.set(path, value)

    def _sandbox(self, patch: dict) -> None:
        if all(self.settings.get("sandbox", {}).get(k) == v for k, v in patch.items()):
            return

        def done(sandbox: dict) -> None:
            self.settings["sandbox"] = sandbox
            self.page.status.setText("Saved.")

        self.call("Saving the sandbox", "agents.sandbox.set", patch, done, self.refresh)

    def probe(self) -> None:
        def done(p: dict) -> None:
            out = ["A backend passed." if p["usable"] else "No backend passed."] + ([p["note"]] if p.get("note") else [])
            for r in p["backends"]:
                yes = lambda b: "yes" if b else "NO"  # noqa: E731
                out.append(f"{r['backend']}: {'passed' if r['passed'] else 'failed'} (cannot read outside: {yes(r['read_outside_blocked'])}, "
                           f"cannot write outside: {yes(r['write_outside_blocked'])}, cannot connect elsewhere: {yes(r['connect_elsewhere_blocked'])})"
                           + (f" {r['detail']}" if r.get("detail") else ""))
            self.probe_result.setPlainText("\n".join(out))
            self.page.status.setText("The test finished.")

        self.call("Testing the sandbox", "agents.sandbox.probe", None, done)

    def add_slot(self) -> None:
        kind, name = self.slot_kind.currentData(), self.slot_name.text().strip()
        if not name:
            self.page.status.setText("Name the lane, project or provider first.")
            return
        self.set(("slots", kind), {**self.settings["slots"][kind], name: self.slot_n.value()})
        self.slot_name.clear()

    def remove_slot(self) -> None:
        row = self.slot_table.currentRow()
        if not 0 <= row < len(self.slot_rows):
            return
        kind, name = self.slot_rows[row]
        rest = {k: v for k, v in self.settings["slots"][kind].items() if k != name}
        self.set(("slots", kind), rest)


class AgentsPage(Page):
    def __init__(self):
        super().__init__("Agents")
        self.banner = QLabel()
        self.banner.setWordWrap(True)
        self.banner.setAccessibleName("Orchestrator state")
        self.tabs = QTabWidget()
        self.tabs.setAccessibleName("Agents sections")
        self.tasks = TasksSection(self)
        self.projects = ProjectsSection(self)
        self.lanes = LanesSection(self)
        self.providers = ProvidersSection(self)
        self.settings = SettingsSection(self)
        self.sections = [self.tasks, self.projects, self.lanes, self.providers, self.settings]
        for section, name in zip(self.sections, ["Tasks", "Projects", "Lanes", "Providers and spend", "Settings"]):
            # A scroll area keeps a tall section from forcing the whole window taller than the screen.
            area = QScrollArea()
            area.setWidgetResizable(True)
            area.setWidget(section)
            self.tabs.addTab(area, name)
        self.tabs.currentChanged.connect(lambda i: self.sections[i].refresh() if self.hub is not None else None)
        layout = QVBoxLayout(self)
        layout.addWidget(self.banner)
        layout.addWidget(self.tabs, 1)
        layout.addWidget(self.status)

    def attach(self, hub: Hub) -> None:
        self.hub = hub
        self.refresh()

    def refresh(self) -> None:
        self.refresh_status_note()
        self.sections[self.tabs.currentIndex()].refresh()

    def shown(self) -> None:
        self.refresh()

    def refresh_status_note(self) -> None:
        def done(s: dict) -> None:
            if not s["enabled"]:
                self.banner.setText("The orchestrator is off. Nothing runs and no task is accepted. Switch it on in the Settings tab.")
            else:
                self.banner.setText(f"On, queue {'paused' if s['paused'] else 'running' if s['running'] else 'stopped'}, "
                                    f"publishing {'on' if s['publishing'] else 'off'}, {s['lanes_enabled']} lane(s) on.")

        self.call("Reading the state", "agents.status", None, done, quiet=True)

    def call(self, what: str, op: str, args: dict | None, done: Callable[[Any], None] | None = None,
             failed: Callable[[], None] | None = None, quiet: bool = False) -> None:
        """Run one operation on a worker thread. A refusal is shown in plain words and `failed` runs after it."""
        hub = self.hub
        if hub is None:
            return
        if not quiet:
            self.status.setText(f"{what}...")

        def work() -> tuple:
            try:
                return ("ok", hub.call(op, args or {}))
            except HubError as e:
                return ("error", explain(e))

        def finish(result: tuple) -> None:
            kind, value = result
            if kind == "ok":
                if not quiet:
                    self.status.setText("")
                if done is not None:
                    done(value)
            else:
                self.status.setText(f"{what} failed: {value}")
                if failed is not None:
                    failed()

        run_task(work, finish, lambda message: self.status.setText(f"{what} failed: {message}"))
