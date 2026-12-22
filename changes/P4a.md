### P4a: hub operations and MCP

- New `src/agents_ops.rs`, wired into `src/hub.rs` (`Hub.agents`, operation list, dispatch, start at `serve`),
  `src/lib.rs` and `src/Cargo.toml` (the queue, run, publish and sandbox crates, `async-trait`).
- Operations (29, frozen in `docs/agents.md`): `agents.status`, `agents.settings.get/set`, `agents.sandbox.get/set/probe`,
  `agents.lane.list/set/remove`; `task.submit/list/get/approve/cancel/retry/pause/resume/bundle`;
  `project.list/get/set`; `provider.policy.*` (eight wrappers that call the broker's operations of P2e and P2g and take
  their schemas from them). Owner only, by the hub's existing gate (peer keys: model routes only; owner token: this
  machine only). They appear in `/v1/operations` and so in MCP (`--all-tools`).
- The orchestrator is off by default. The dispatcher (`mm-agent-queue`) starts only when `enabled` is on, at
  `agents.settings.set` or at `serve`. The attempt function checks the lane and the broker's policy, then calls
  `run_attempt` (run token minted from the hub's keys, tools from `policy::lane_tools`, the broker's gate as admission)
  and publishing calls `mm_agent_publish::publish`. Publishing is off by default; flagged paths put the task in
  `needs_owner` and `task.approve` publishes the same stored bundle (the agent is not run again).
- The vault is a trait (`Vault`) with a stub that has no token; seams for the runner, forges and publisher (`Hooks`)
  are what the tests replace. Tokens are scrubbed from publish errors and never stored.
- Tests (14, `cargo test -p model-mistress --lib agents_ops`): off by default and refused submit, frozen list, settings
  round trip with bad values, sandbox, lanes, projects, provider policy wrappers, a run to success with publishing off,
  refusals at submit, flagged path approval with a fake forge and a canary token, cancel/pause/resume/retry, restart
  recovery (a dead dispatcher's task queued again), switch on/off, and the owner-only gate through the router.

Open:

- Not run live (no model, WSL or QEMU). The `linux` backend needs the `mm-agent` program next to the hub.
- Lane fallback is not wired (`Attempt::fallback` returns none); a quota or unavailable task waits. No `agents.route`
  operation yet (route suggestion of core::route). No per-task pause; `task.pause`/`task.resume` are the queue's.
- The vault has no real store: the forge uses the machine's `gh` sign-in. The watchdog sees a heartbeat, not output.
- Accepting management only over this machine: Tailscale is not an owner transport in this hub (peers use keys).
