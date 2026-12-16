### P3a: one attempt

- `crates/agent-run/src/`: `attempt` (`run_attempt`: never errors, every failure is a run class), `lane` (the
  `LaneAttempt` trait the attempt calls, `SandboxedLane` over a core `Lane`, and `ConfiguredLane` driven by a lane
  settings file), `select` (the sandbox is the first backend whose probes pass; none gives `sandbox_unavailable`, no
  lane, no token, no folders; a backend with no relay is skipped for a lane that needs the broker), `workspace` (copy
  without links or `.git/hooks`, snapshot by hash, scope check), `tools`, `redact`, `settings`, `doctor`.
- Flow: sandbox picked -> folders and workspace copy -> brief file in scratch -> lane tools from the broker -> admission
  -> run token -> lane -> token revoked -> changed paths against the task's scope -> expectation -> verify commands in
  the sandbox (no network, no stdin) -> bundle made inside the sandbox -> bundle copied to the result folder -> the
  attempt's folders removed. The host never runs git or anything else in the copy.
- Route: a broker route's `base_url` is always `http://127.0.0.1:8800` (the guest relay port, changes/P2b.md). The run
  token reaches the lane only through its launch plan; it is redacted from report, warnings and logs.
- Lane tools (changes/P2e.md): `ToolsSource` is the answer of `broker.lane.tools`. Hosted web search is on only if the
  broker says so; code execution and remote MCP are off whatever it says; safe mode turns all off; an unreadable answer
  is all off with a warning. The sandbox gets it as `MM_LANE_TOOLS` (JSON).
- Modes: `work` (scope, verify, bundle), `audit` (any change to the workspace is `policy_denied`; files read-only
  first; effort at least `high`; no verify or bundle), `safe` (no hosted tools, no bundle, effort at least `medium`).
- Switches (`--on` / `--off`, or the settings file): `scope-check`, `verify`, `bundle`, `audit-readonly-files`,
  `probe-cache`; limits, report and log sizes, shell and copy exclusions are values in the same file.
- `mm-agent run`, `mm-agent sandbox probe`, `mm-agent doctor` (`crates/agent-cli/src/{run,sandbox,doctor}.rs`); `main`
  calls `linux::init_if_requested()` first and gained the three commands. Exit code of `run` is the run class's.
  The hub hands over the run token (an environment variable) and the tools answer (a file).
- Tests: `cargo test -p mm-agent-run -p mm-agent-cli` (stub sandbox, lane, tokens and admission: no sandbox, good run,
  out-of-scope write, audit write, safe mode, hostile output, timeout, refusal and denial counts, verify and
  expectation failures, admission and token refusal, sandbox errors, hardened bundle command; the program refuses to
  start a lane with no backend). No model, WSL or live run.

Open:

- Not run live: no local-model lane, no WSL attempt. The `linux` backend has no relay yet, so on Linux only `wsl` can
  carry a lane's model route; the `appcontainer` backend runs verify-only.
- `ConfiguredLane` knows no vendor flags: the lane settings file names the program, arguments and environment
  variables. Translating `MM_LANE_TOOLS` into each harness's own config, per-lane default templates and the `mcp`
  transport are not done. `own_login` routes are refused. No sandbox-run `doctor --run` canary or version check
  (doctor finds programs on the path, it does not run them).
- Bundle and verify use `/bin/sh` and git inside the sandbox image; the base image has to provide both. Time and
  output watchdogs (growth check) are the queue's (P2c) and are not called from here.
- Out-of-scope detection is by comparing hashes after the lane ends; an attempt that writes and restores a file is
  not seen. Audit read-only is that comparison plus read-only file flags, not a read-only mount (the backends mount
  the workspace writable).
