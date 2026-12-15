"""The Agents page, offscreen, against an in-memory hub that answers the orchestrator's operations."""

from __future__ import annotations

import os

os.environ.setdefault("QT_QPA_PLATFORM", "offscreen")

import pytest  # noqa: E402
from PySide6.QtWidgets import QApplication  # noqa: E402

from mm_gui.agents_page import AgentsPage, bar, explain, get_path, patch_for  # noqa: E402
from mm_gui.app import Window  # noqa: E402
from mm_gui.hub import Hub, HubError  # noqa: E402
from test_pages import wait_for  # noqa: E402


@pytest.fixture(scope="module")
def app():
    return QApplication.instance() or QApplication([])


def _usage(cost, unknown=0):
    return {"calls": 2, "input_tokens": 20, "output_tokens": 4, "reasoning_tokens": 0, "cost_usd": cost, "unknown_cost_calls": unknown}


def _settings():
    return {
        "enabled": False, "paused": False, "slots": {"global": 4, "per_lane": 2, "per_project": 2, "per_provider": 2, "lanes": {"x": 1}, "projects": {}, "providers": {}},
        "watchdog_secs": 300, "lease_secs": 60, "backoff_secs": 30, "backoff_max_secs": 1800, "quota_wait_secs": 3600, "poll_ms": 2000,
        "default_mode": "work", "token_max_requests": 500, "token_max_tokens": 2000000,
        "sandbox": {"backend": "auto", "wsl_base": None, "wsl_root": None},
        "run": {"scope_check": True, "verify": True, "bundle": True, "audit_readonly_files": True, "probe_cache": True, "probe_cache_secs": 600,
                "memory_mib": 4096, "max_processes": 256, "cpu_percent": 100, "verify_timeout_secs": 900, "max_report_bytes": 262144,
                "max_log_bytes": 65536, "shell": ["/bin/sh", "-c"], "exclude": []},
        "publish": {"enabled": False, "scope_check": True, "secret_scan": True, "flag_check": True, "open_pr": True, "draft": True,
                    "max_bundle_bytes": 50, "max_file_bytes": 5, "max_total_bytes": 20, "max_files": 2000, "max_commits": 500,
                    "author_name": "mm-agent", "author_email": "mm-agent@localhost"},
        "lanes": [],
    }


class AgentsHub(Hub):
    """Answers the orchestrator's operations from memory; every call is recorded in `calls`."""

    def __init__(self):
        super().__init__("http://127.0.0.1:9", "token")
        self.calls: list[tuple[str, dict]] = []
        self.fail: dict[str, HubError] = {}
        self.settings = _settings()
        self.paused = False
        self.tasks = [
            {"id": "t1", "project": "repo", "state": "needs_owner", "attempts": 1, "max_attempts": 3, "lane": "l", "provider": "p", "reason": None, "brief": "touch ci"},
            {"id": "t2", "project": "repo", "state": "running", "attempts": 0, "max_attempts": 3, "lane": "l", "provider": "p", "reason": None, "brief": "work"},
        ]
        self.lanes = [{"id": "l", "enabled": True, "binary": "tool", "args": [], "base_url_env": None, "token_env": None, "env": {}, "brief_on_stdin": True, "provider": "p", "model": "m"}]
        self.project = {"id": "repo", "data_class": "working", "profile": None, "internet": None, "internet_domains": [], "allow_paid": None,
                        "allowed_providers": [], "allowed_lanes": [], "may_write": False, "open_pr": False,
                        "effective": {"profile": "local_only", "internet": "none", "allow_paid": False},
                        "agent": {"repo": None, "remote": None, "forge_repo": None, "base_branch": "main", "base_commit": None, "scope": []}}
        self.defaults = {"profile": "local_only", "internet": "none", "allow_paid": False, "tokenless_during_runs": False}
        self.spend = {"record_usage": True, "limits_enabled": True, "refuse_unpriced": False, "per_day": None, "projects": {}, "providers": {}}
        self.prices = {"prices": {"p/m": {"input_per_mtok": 1.0, "output_per_mtok": 2.0, "reasoning_per_mtok": None}}}

    def sent(self, op: str) -> list[dict]:
        return [a for o, a in self.calls if o == op]

    def call(self, op, args=None, timeout=None):
        args = dict(args or {})
        self.calls.append((op, args))
        if op in self.fail:
            raise self.fail[op]
        s = self.settings
        if op == "agents.status":
            return {"enabled": s["enabled"], "running": s["enabled"], "paused": self.paused, "publishing": s["publish"]["enabled"],
                    "sandbox": "auto", "lanes_enabled": 1, "tasks": {"needs_owner": 1, "running": 1}}
        if op == "agents.settings.get":
            return s
        if op == "agents.settings.set":
            for key, value in args.items():
                if isinstance(value, dict) and key in ("run", "publish") and isinstance(s[key], dict):
                    s[key] = {**s[key], **value}
                elif isinstance(value, dict) and key == "slots":
                    s[key] = {**s[key], **value}
                else:
                    s[key] = value
            return s
        if op == "agents.sandbox.get":
            return {"sandbox": s["sandbox"], "backends": ["wsl", "linux", "appcontainer"], "offered_here": ["appcontainer"]}
        if op == "agents.sandbox.set":
            s["sandbox"] = {**s["sandbox"], **args}
            return s["sandbox"]
        if op == "agents.sandbox.probe":
            return {"usable": True, "note": "", "backends": [{"backend": "appcontainer", "carries_model_route": True, "passed": True, "read_outside_blocked": True,
                                                              "write_outside_blocked": True, "connect_elsewhere_blocked": True, "detail": ""}]}
        if op == "agents.lane.list":
            return {"lanes": self.lanes}
        if op == "agents.lane.set":
            lane = next((x for x in self.lanes if x["id"] == args["id"]), None)
            if lane is None:
                lane = {"id": args["id"]}
                self.lanes.append(lane)
            lane.update(args)
            return lane
        if op == "agents.lane.remove":
            self.lanes = [x for x in self.lanes if x["id"] != args["id"]]
            return {"removed": args["id"]}
        if op == "task.list":
            return {"tasks": [t for t in self.tasks if not args.get("state") or t["state"] == args["state"]]}
        if op == "task.get":
            t = next(x for x in self.tasks if x["id"] == args["id"])
            return {"task": {"task": {"id": t["id"], "project": t["project"], "brief": t["brief"], "max_attempts": 3}, "state": t["state"],
                             "attempts": t["attempts"], "lane": t["lane"], "provider": t["provider"], "reason": t["reason"], "report": "all good"}, "result": {}}
        if op == "task.bundle":
            return {"id": args["id"], "state": "needs_owner", "bundle": {"present": True, "bytes": 2048, "path": "x"}, "changed": ["src/a.rs", ".github/ci.yml"],
                    "out_of_scope": [], "flagged": [".github/ci.yml"], "approved": False, "published": None, "not_published_because": "flagged paths wait for the owner"}
        if op == "task.approve":
            self.tasks[0]["state"] = "succeeded"
            return {"id": args["id"], "approved": [".github/ci.yml"]}
        if op in ("task.cancel", "task.retry"):
            return {"id": args["id"], "state": "x"}
        if op == "task.pause":
            self.paused = True
            return {"paused": True}
        if op == "task.resume":
            self.paused = False
            return {"paused": False}
        if op == "task.submit":
            return {"id": "new1", "state": "queued"}
        if op == "project.list":
            return {"projects": [self.project]}
        if op == "project.set":
            self.project = {**self.project, "id": args["id"], "profile": args["profile"], "internet": args["internet"], "allow_paid": args["allow_paid"],
                            "internet_domains": args["internet_domains"], "agent": {**self.project["agent"], "scope": args["scope"]}}
            return self.project
        if op == "provider.policy.defaults.get":
            return self.defaults
        if op == "provider.policy.defaults.set":
            self.defaults.update(args)
            return self.defaults
        if op == "provider.policy.limits.get":
            return self.spend
        if op == "provider.policy.limits.set":
            self.spend.update(args)
            return self.spend
        if op == "provider.policy.prices.get":
            return self.prices
        if op == "provider.policy.prices.set":
            if args["price"] is None:
                self.prices["prices"].pop(args["key"], None)
            else:
                self.prices["prices"][args["key"]] = {"reasoning_per_mtok": None, **args["price"]}
            return self.prices
        if op == "provider.policy.set":
            return {"enabled": args.get("enabled", False), "free": False, "locality": "third_party", "policy": {}}
        if op == "provider.policy.usage":
            if args.get("group_by"):
                return {"totals": _usage(0.5, 1), "groups": {"alpha": _usage(0.5), "beta": _usage(0.0, 1)}}
            return {"totals": _usage(0.0), "records": []}
        if op == "provider.list":
            return {"providers": [{"id": "p", "name": "Provider P"}]}
        raise HubError(f"no operation {op}", 404)


def _page(app, hub=None) -> tuple[AgentsPage, AgentsHub]:
    hub = hub or AgentsHub()
    page = AgentsPage()
    page.attach(hub)
    wait_for(app, lambda: page.tasks.table.rowCount() == 2 and page.banner.text() != "")
    return page, hub


def _settle(app, page, hub, op, count=1):
    wait_for(app, lambda: len(hub.sent(op)) >= count)
    wait_for(app, lambda: not page.status.text().endswith("..."))


def test_the_window_has_an_agents_page_and_keeps_the_others_in_place(app, tmp_path):
    from PySide6.QtCore import QSettings

    from mm_gui.prefs import Appearance, Preferences

    hub = AgentsHub()
    window = Window(tmp_path, finder=lambda _home: hub, appearance=Appearance(app, Preferences(QSettings(str(tmp_path / "l.ini"), QSettings.Format.IniFormat))))
    assert [p.title for p in window.pages][:5] == ["Status", "Models", "Chat", "Misty", "Settings"]
    assert "Agents" in [p.title for p in window.pages]
    wait_for(app, lambda: hub.sent("agents.status") != [])
    window.close()


def test_the_page_says_the_orchestrator_is_off(app):
    page, hub = _page(app)
    assert "orchestrator is off" in page.banner.text()
    wait_for(app, lambda: "Switch it on" in page.tasks.note.text())
    assert hub.settings["enabled"] is False


def test_tasks_are_listed_filtered_and_approved(app):
    page, hub = _page(app)
    assert page.tasks.table.item(0, 2).text() == "needs_owner"
    assert not page.tasks.approve_button.isEnabled()
    page.tasks.table.selectRow(0)
    wait_for(app, lambda: "Flagged" in page.tasks.detail.toPlainText())
    text = page.tasks.detail.toPlainText()
    assert ".github/ci.yml" in text and "kept, 2.0 KB" in text and "all good" in text
    assert page.tasks.approve_button.isEnabled()
    page.tasks.approve_button.click()
    _settle(app, page, hub, "task.approve")
    assert hub.sent("task.approve") == [{"id": "t1"}]
    wait_for(app, lambda: page.tasks.table.item(0, 2).text() == "succeeded")

    page.tasks.state_filter.setCurrentIndex(page.tasks.state_filter.findData("running"))
    page.tasks.state_filter.activated.emit(page.tasks.state_filter.currentIndex())
    wait_for(app, lambda: page.tasks.table.rowCount() == 1)
    assert hub.sent("task.list")[-1] == {"state": "running"}


def test_only_the_right_buttons_are_enabled_for_a_task(app):
    page, _hub = _page(app)
    page.tasks.table.selectRow(1)  # running
    assert not page.tasks.approve_button.isEnabled()
    assert not page.tasks.retry_button.isEnabled()
    assert page.tasks.cancel_button.isEnabled()


def test_cancel_pause_and_resume(app):
    page, hub = _page(app)
    page.tasks.table.selectRow(1)
    page.tasks.cancel_button.click()
    _settle(app, page, hub, "task.cancel")
    assert hub.sent("task.cancel") == [{"id": "t2"}]
    page.tasks.pause_button.click()
    _settle(app, page, hub, "task.pause")
    wait_for(app, lambda: "paused" in page.tasks.queue_state.text() and page.tasks.resume_button.isEnabled())
    page.tasks.resume_button.click()
    _settle(app, page, hub, "task.resume")
    wait_for(app, lambda: page.tasks.pause_button.isEnabled())


def test_a_refused_task_shows_plain_words(app):
    page, hub = _page(app)
    hub.fail["task.submit"] = HubError("the orchestrator is off: switch it on", 409, "orchestrator_off")
    page.tasks.project.setText("repo")
    page.tasks.brief.setPlainText("do it")
    page.tasks.checks.setPlainText("cargo test\n\nnpm test")
    page.tasks.queue_button.click()
    wait_for(app, lambda: "failed" in page.status.text())
    assert "The orchestrator is off, so no task is accepted" in page.status.text()
    assert hub.sent("task.submit") == [{"project": "repo", "brief": "do it", "verify": ["cargo test", "npm test"]}]


def test_a_task_is_queued(app):
    page, hub = _page(app)
    page.tasks.project.setText("repo")
    page.tasks.brief.setPlainText("do it")
    page.tasks.queue_button.click()
    wait_for(app, lambda: "new1" in page.status.text())
    assert page.tasks.brief.toPlainText() == ""


def test_a_project_is_saved_with_privacy_choices_and_defaults_as_null(app):
    page, hub = _page(app)
    p = page.projects
    p.refresh()
    wait_for(app, lambda: p.listing.count() == 1)
    p.listing.setCurrentRow(0)
    assert p.id.text() == "repo" and not p.id.isEnabled()
    p.profile.setCurrentIndex(p.profile.findData("trusted"))
    p.internet.setCurrentIndex(p.internet.findData("allowlist"))
    p.domains.setPlainText("docs.rs")
    p.allow_paid.setCurrentIndex(p.allow_paid.findData("yes"))
    p.scope.setPlainText("src/\ndocs/")
    p.save_button.click()
    wait_for(app, lambda: hub.sent("project.set") != [])
    args = hub.sent("project.set")[0]
    assert args["profile"] == "trusted" and args["internet"] == "allowlist" and args["internet_domains"] == ["docs.rs"]
    assert args["allow_paid"] is True and args["scope"] == ["src/", "docs/"]

    p.start_new()
    p.id.setText("fresh")
    p.save_button.click()
    wait_for(app, lambda: len(hub.sent("project.set")) == 2)
    fresh = hub.sent("project.set")[1]
    assert fresh["profile"] is None and fresh["internet"] is None and fresh["allow_paid"] is None
    assert fresh["allowed_providers"] == [] and fresh["allowed_lanes"] == [] and fresh["may_write"] is False


def test_a_lane_is_switched_added_and_removed(app):
    page, hub = _page(app)
    lanes = page.lanes
    lanes.refresh()
    wait_for(app, lambda: lanes.listing.count() == 1)
    lanes.listing.setCurrentRow(0)
    lanes.enabled.setChecked(False)
    lanes.save_button.click()
    wait_for(app, lambda: hub.sent("agents.lane.set") != [])
    assert hub.sent("agents.lane.set")[0]["enabled"] is False

    lanes.start_new()
    lanes.id.setText("n")
    lanes.binary.setText("prog")
    lanes.env.setPlainText("A=1\nbad")
    lanes.save_button.click()
    assert "NAME=value" in page.status.text() and len(hub.sent("agents.lane.set")) == 1
    lanes.env.setPlainText("A=1")
    lanes.save_button.click()
    wait_for(app, lambda: len(hub.sent("agents.lane.set")) == 2)
    assert hub.sent("agents.lane.set")[1]["enabled"] is False and hub.sent("agents.lane.set")[1]["env"] == {"A": "1"}

    lanes.confirm = lambda _text: False
    lanes.listing.setCurrentRow(0)
    lanes.remove_button.click()
    assert hub.sent("agents.lane.remove") == []
    lanes.confirm = lambda _text: True
    lanes.remove_button.click()
    wait_for(app, lambda: hub.sent("agents.lane.remove") == [{"id": "l"}])


def test_defaults_spend_prices_and_provider_policy(app):
    page, hub = _page(app)
    pr = page.providers
    pr.refresh()
    wait_for(app, lambda: pr.provider.count() == 1 and pr.prices.rowCount() == 1)
    pr.default_profile.setCurrentIndex(pr.default_profile.findData("trusted"))
    pr.default_profile.activated.emit(pr.default_profile.currentIndex())
    wait_for(app, lambda: hub.sent("provider.policy.defaults.set") == [{"profile": "trusted"}])
    pr.default_paid.click()
    wait_for(app, lambda: hub.sent("provider.policy.defaults.set")[-1] == {"allow_paid": True})

    pr.per_day.setText("5")
    pr.per_day_save.click()
    wait_for(app, lambda: hub.sent("provider.policy.limits.set") == [{"per_day": 5.0}])
    pr.limits_on.click()
    wait_for(app, lambda: hub.sent("provider.policy.limits.set")[-1] == {"limits_enabled": False})
    pr.cap_name.setText("repo")
    pr.cap_amount.setText("2")
    pr.cap_kind.setCurrentIndex(pr.cap_kind.findData("projects"))
    pr.add_cap()
    wait_for(app, lambda: hub.sent("provider.policy.limits.set")[-1] == {"projects": {"repo": 2.0}})
    wait_for(app, lambda: pr.caps.rowCount() == 1)
    pr.caps.selectRow(0)
    pr.remove_cap()
    wait_for(app, lambda: hub.sent("provider.policy.limits.set")[-1] == {"projects": {"repo": None}})

    pr.price_key.setText("p/n")
    pr.price_in.setText("3")
    pr.price_out.setText("4")
    pr.save_price()
    wait_for(app, lambda: pr.prices.rowCount() == 2)
    assert hub.sent("provider.policy.prices.set")[0] == {"key": "p/n", "price": {"input_per_mtok": 3.0, "output_per_mtok": 4.0}}
    pr.prices.selectRow(0)
    pr.remove_price()
    wait_for(app, lambda: pr.prices.rowCount() == 1)
    assert hub.sent("provider.policy.prices.set")[1]["price"] is None

    pr.p_enabled.setCurrentIndex(pr.p_enabled.findData("yes"))
    pr.p_class.setCurrentIndex(pr.p_class.findData("none"))
    pr.save_provider()
    wait_for(app, lambda: hub.sent("provider.policy.set") != [])
    assert hub.sent("provider.policy.set") == [{"id": "p", "enabled": True, "max_data_class": None}]


def test_usage_chart_and_table(app):
    page, hub = _page(app)
    pr = page.providers
    pr.load_usage()
    wait_for(app, lambda: pr.usage.rowCount() == 2)
    assert hub.sent("provider.policy.usage")[-1] == {"group_by": "provider"}
    assert pr.usage.item(0, 0).text() == "alpha" and pr.usage.item(0, 6).text() == bar(1.0)
    assert "1 calls with unknown cost" in pr.totals.text()


def test_the_master_and_publishing_switches_are_off_and_each_setting_has_a_control(app):
    page, hub = _page(app)
    st = page.settings
    st.refresh()
    wait_for(app, lambda: st.settings != {})
    assert not st.enabled.isChecked() and not st.publishing.isChecked()
    st.enabled.click()
    wait_for(app, lambda: hub.sent("agents.settings.set") == [{"enabled": True}])
    wait_for(app, lambda: st.enabled.isChecked())
    st.publishing.click()
    wait_for(app, lambda: hub.sent("agents.settings.set")[-1] == {"publish": {"enabled": True}})
    # every plain setting of the hub has a control
    settings_paths = {("lease_secs",), ("backoff_secs",), ("backoff_max_secs",), ("quota_wait_secs",), ("poll_ms",), ("token_max_requests",), ("token_max_tokens",)}
    settings_paths |= {("slots", k) for k in ("global", "per_lane", "per_project", "per_provider")}
    settings_paths |= {("run", k) for k in _settings()["run"]} | {("publish", k) for k in _settings()["publish"] if k != "enabled"}
    assert settings_paths <= {path for path, _kind, _w in st.fields}


def test_a_number_a_mode_and_the_watchdog_are_saved_as_partial_changes(app):
    page, hub = _page(app)
    st = page.settings
    st.refresh()
    wait_for(app, lambda: st.settings != {})
    field = next(w for path, _k, w in st.fields if path == ("slots", "global"))
    field.setValue(6)
    field.editingFinished.emit()
    wait_for(app, lambda: hub.sent("agents.settings.set") == [{"slots": {"global": 6}}])
    verify = next(w for path, _k, w in st.fields if path == ("run", "verify"))
    verify.click()
    wait_for(app, lambda: hub.sent("agents.settings.set")[-1] == {"run": {"verify": False}})
    st.mode.setCurrentIndex(st.mode.findData("audit"))
    st.mode.activated.emit(st.mode.currentIndex())
    wait_for(app, lambda: hub.sent("agents.settings.set")[-1] == {"default_mode": "audit"})
    st.watchdog_on.click()
    wait_for(app, lambda: hub.sent("agents.settings.set")[-1] == {"watchdog_secs": None})
    wait_for(app, lambda: not st.watchdog.isEnabled())


def test_named_slot_numbers_are_added_and_removed(app):
    page, hub = _page(app)
    st = page.settings
    st.refresh()
    wait_for(app, lambda: st.slot_table.rowCount() == 1)
    st.slot_kind.setCurrentIndex(st.slot_kind.findData("projects"))
    st.slot_name.setText("repo")
    st.slot_n.setValue(2)
    st.add_slot()
    wait_for(app, lambda: hub.sent("agents.settings.set") == [{"slots": {"projects": {"repo": 2}}}])
    st.slot_table.selectRow(0)
    st.remove_slot()
    wait_for(app, lambda: hub.sent("agents.settings.set")[-1] == {"slots": {"lanes": {}}})


def test_the_sandbox_backend_is_chosen_and_probed(app):
    page, hub = _page(app)
    st = page.settings
    st.refresh()
    wait_for(app, lambda: st.settings != {})
    st.backend.setCurrentIndex(st.backend.findData("wsl"))
    st.backend.activated.emit(st.backend.currentIndex())
    wait_for(app, lambda: hub.sent("agents.sandbox.set") == [{"backend": "wsl"}])
    st.probe_button.click()
    wait_for(app, lambda: "A backend passed" in st.probe_result.toPlainText())
    assert "appcontainer: passed" in st.probe_result.toPlainText()
    assert "appcontainer" in st.offered.text()


def test_a_refused_setting_shows_why_and_reloads_what_the_hub_holds(app):
    page, hub = _page(app)
    st = page.settings
    st.refresh()
    wait_for(app, lambda: st.settings != {})
    hub.fail["agents.settings.set"] = HubError("poll_ms must be at least 20", 400, "invalid")
    st.enabled.click()
    wait_for(app, lambda: "failed" in page.status.text())
    assert "Nothing was changed" in page.status.text()
    wait_for(app, lambda: not st.enabled.isChecked())


def test_explain_and_helpers():
    assert "orchestrator is off" in explain(HubError("x", 409, "orchestrator_off"))
    assert "No lane can take" in explain("no_lane: nothing")
    assert explain("the hub is not answering") == "the hub is not answering"
    assert patch_for(("run", "verify"), False) == {"run": {"verify": False}}
    assert get_path({"a": {"b": 1}}, ("a", "b")) == 1 and get_path({}, ("a", "b")) is None
    assert bar(0.5, 10) == "#####" and bar(2) == "#" * 20
