### P4b: MM screens for the orchestrator

Built against the frozen operation list in `docs/agents.md` (29 operations). Nothing existing was removed or renamed.

- Dashboard (`frontend/src/`): new group "Agents" in the page bar with five pages.
  - `views/AgentsTasksView.vue`: queue (pause, resume, counts per state), task list with a state and project filter,
    detail with the result bundle (changed, flagged, out-of-scope paths, size, published or why not) and the last
    report, approve flagged paths, cancel, retry, and a form to queue a task (project, brief, lane, checks).
  - `views/AgentsProjectsView.vue`: per project privacy profile (Local only, Trusted, Open or the hub default), internet
    level and listed sites, paid models (allow, forbid, default), allowed providers and lanes, may write, open PR,
    repository, remote, forge repository, base branch and commit, scope. Shows what applies after the defaults.
  - `views/AgentsLanesView.vue`: list with an on/off box per lane, edit and add (a new lane starts off), remove with a
    confirmation.
  - `views/AgentsPolicyView.vue`: hub-wide defaults, a provider's policy (only changed fields are sent), spend switches
    and caps (all together, per project, per provider), prices, usage with filters, a bar chart and tables; calls with an
    unknown cost are shown apart.
  - `views/AgentsSettingsView.vue`: master switch and publishing switch (both off by default, shown as read from the
    hub), queue paused, default mode, watchdog on/off and seconds, sandbox backend choice with WSL image and folder and
    a "Test the sandbox" button (`agents.sandbox.probe`), slots (global, per lane, project, provider, and named overrides),
    timing, run budgets, every `run` and `publish` setting. Each control saves at once as a partial change; a refusal
    reloads what the hub holds.
  - `agents.ts`: typed shapes, plain-language texts, error codes turned into words (`orchestrator_off`, `no_lane`,
    `nothing_to_approve`, `refused`, `not_found`, `invalid`), the table that drives the settings screen.
  - `components/AgentsBar.vue`: tab links and a line saying the orchestrator is off (or its state).
  - `transport.ts`: the error from an operation now also carries the hub's error `code` (additive).
- Desktop window (`gui/mm_gui/`): new `agents_page.py` with the same five tabs; `pages.py` re-exports `AgentsPage`;
  `app.py` adds the page last, so the shortcuts Ctrl+1 to Ctrl+5 stay and Agents is Ctrl+6. `hub.py`: `HubError` has an
  optional `code` (the hub's error code), default empty.
- Tests: `frontend/src/agents.test.ts`, `frontend/src/views/AgentsViews.test.ts`, `gui/tests/test_agents_page.py`.

Open:

- Not run against a live hub: the screens are tested against in-memory answers shaped like `src/agents_ops.rs`.
- Provider policy has no "get" operation, so the form starts at "leave as is" and shows the record the hub returns after a
  save. The provider list comes from `provider.list`.
- Not in the screens because the operations do not exist yet: fallbacks, scheduled review, hooks per project, project rule
  files, companions, model snapshot refresh (design 4.9). Per-task pause does not exist (the queue's pause is shown).
- The page is not in the desktop app's own Tauri shell list; the app loads the same dashboard.
