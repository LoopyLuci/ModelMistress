### P4c: managing the orchestrator from the phone

- `src/remote_control.rs`: the 29 operations of P4a (`agents.*`, `task.*`, `project.*`, `provider.policy.*`) are now also
  open to a peer key the owner ticked "May manage this hub" (`key.manage`), by the same rules as model management: over
  this machine (which includes the Transferd overlay and a TLS proxy run here) or Tailscale only, never plain HTTP from
  another network (`403 private_link_needed`), and never for a key without `key.manage` (`403 forbidden`; a key without it
  also stays out of `/v1/call` altogether). The branch merges `origin/main` for this (`key.manage` is from there).
- Kept local on purpose (`403 not_allowed_remotely`): `agents.lane.set` and `.remove` (a lane names a program and its
  arguments), `agents.sandbox.set` with anything but `backend` (WSL image and folder paths), and `project.set` with
  `repo`, `remote`, `forge_repo` or `base_commit` (paths and addresses on the hub's machine). The phone reads lanes.
- Tests: `cargo test -p model-mistress --lib agents_ops remote_control` (17): key without `key.manage` refused 403 from
  every address; managing key allowed from loopback and Tailscale, refused from 192.0.2.7 over plain HTTP; settings
  change and task list work; lane set, repo path and `key.list` refused; the `check` table of allowed and refused calls.
- Android: Manage > Agents beside Models, for each paired desktop (`AgentsPanel.kt`, `core/remote/AgentsAdmin.kt`).
  Controls: master switch, queue pause, publishing and its sub-switches (all read from the hub, off by default there),
  run switches, default mode, every number setting (timing, run token budget, sandbox limits), sandbox backend choice and
  probe, hub privacy defaults, per-project profile / internet / paid (with "default" = null), spend switches, all-together,
  provider and project caps, price table, usage totals, and the task list with approve / retry / cancel and queue
  pause / resume. Nothing is stored on the phone; the key is never shown.
- JVM tests: `AgentsAdminTest` (7): parsing of status, settings by path, sandbox and probe, projects (null = default),
  limits, prices and usage, tasks and which actions a state allows; nested setting patches; every control maps to a
  setting the hub has; what is sent.

Open:

- Not run against a live hub or on a phone. `assembleDebug` fails in this worktree because the git submodules under
  `engines/` are not checked out (the native sd.cpp and llama.cpp builds need them); `:runtime:compileDebugKotlin`,
  `:core:test` and `:server:test` pass.
- The desktop GUI and `frontend/` are untouched (another branch). `task.submit` is not offered on the phone, nor are
  lanes, slots maps, and the publisher's author fields.
