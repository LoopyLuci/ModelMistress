# Orchestrator: agent launcher, sandbox and task queue

Status: design, no code. It covers ModelMistress (MM), AgenticBotPlatform (ABP) and ComputeFabric (CF), and
reimplements the features of [model-orchestrator](https://github.com/aunysillyme/model-orchestrator) (MIT, read at its
1.1.x line in December 2026) in our own design. No code or template text is copied from it.

## 0. Owner decisions (these override anything below that differs)

1. MM, CF and ABP work together and alone, with local and cloud models, set up as easily as possible.
2. A sandboxed agent never has direct access to anything: no key, no sign-in, no network but the broker.
3. Secrets and subscription sign-ins live in a separate, hardened secrets-only store derived from PEVV that agents are
   never given to work on. Until it exists, the hub's sealed key store is used.
4. WSL2 and QEMU are allowed as sandbox backends.
5. Free models are the default. Spend, tokens and run metrics are tracked, and which agents and models are used, how,
   and when is fully configurable.
6. Projects are gated by privacy profile, with defaults to choose from and per-project overrides.
   - **Local only** (default): models on the owner's own machines. Local models may see everything because nothing
     leaves: a task with private context has no outbound network.
   - **Trusted**: plus providers the owner approved, with zero data retention.
   - **Open**: any enabled provider, free tiers included; for public code.
7. Internet access is set per project and per task: none (default), allow-listed domains, read-only fetch through the
   broker with a log, or open (public context only).

Phases added by these decisions:

- **P2e** privacy profiles and internet settings in the broker policy (local models allowed by default).
- **P2f** QEMU sandbox backend.
- **P2g** usage and spend records per task, project, provider and model.
- **V** the secrets store: waits for the owner's answer on who may build it.

## 1. Goals and rules

- Run coding agents on any provider API and any model, cloud or local: through OpenAI Chat, OpenAI Responses,
  Anthropic Messages or a local engine, and through CLI agents (Claude Code, Codex, OpenCode and others) as lanes.
- Every agent is confined by the OS, deny by default. If confinement cannot be proved, the task does not run.
- A sandbox reaches only the provider chosen for its task.
- Keys live in a vault. They never appear in a prompt, an argument list, a log or a sandbox.
- Each provider has a data policy. Each project lists the providers that may see its code. Unknown means no.
- A durable queue with retries, and concurrency and rate limits per provider.
- Agents end at a pull request. Nothing here merges or deploys.
- Every setting has an on/off (or value) control in a GUI, behind an audited operation.
- No existing feature, screen or command is removed.
- One implementation of each thing. The other programs call it.

## 2. What already exists (build on it, do not rebuild it)

| Program | Already there | Use it for |
|---|---|---|
| MM | `src/hub.rs` control API, every operation also an MCP tool | the orchestrator's operations |
| MM | `src/cloud.rs` provider registry, `cloud/<provider>/<model>`, presets; `src/secretbox.rs` sealed keys in the OS credential store | the provider registry and the vault |
| MM | `src/hosting.rs` hashed per-peer keys with quotas and model allow-lists | short-lived run tokens and limits |
| MM | `src/anthropic_api.rs` (Messages inbound), `/v1/chat/completions`, `src/tool_shim.rs` (tool calls for any model) | two of the three inbound protocols |
| MM | `src/redact.rs`, `src/loop_guard.rs`, `src/savings.rs`, `src/trace/`, `src/observability/` | redaction, loop steering, cost, records |
| MM | `src/batch.rs`, `src/requests.rs` | the pattern for durable work and owner approval |
| MM | `src/misty/` (agent, approval policy, router), `src/table/`, `src/a2a.rs`, `src/acp.rs`, `src/artex.rs` | unchanged; they may submit tasks |
| MM | `src/router/`, `src/plugins/`, `src/server/` (an older server path), `src/mcp/client.rs` | not the hub's live path; not extended, not removed here |
| CF (private) | `cf-core` jobs, tasks, attempts, leases, `max_attempts`, write-ahead log, scheduler; `exec` behind `exec_allow` (documented as not a sandbox); `cf-agents` MCP and ACP; its own vault for job variables; an MM gate and router across nodes | placement and retries across machines |
| ABP | `bot/agent_runtime/`: native tool loop, transports for Chat, Responses and Messages, `sandbox.py`, `appcontainer.py`, `wsl_vm.py`, `win_job.py`, `net_allowlist.py`, `grok_vm.py`, hooks, subagents, agent definitions, output schema, usage limits, traces | the reference for sandbox and adapters; a lane |
| ABP | `bot/sandbox_ns/` (every process contained and cleaned up) | stays the process layer for everything ABP starts |
| ABP | `bot/conductor/` (plan, scoped board tasks, review, proof, integration, approval-gated push), `bot/swarm/` | the planning and review workflow |
| ABP | `bot/backends/` (API, CLI, desktop, Hermes, OpenCode, OpenClaw, Grok, native), `providers.py`, `model_router.py`, `vault.py` (site logins), `privacy.py`, `scheduler.py`, dashboard, desktop app, MCP server, approvals | user surfaces; existing paths keep working |
| ABP | `native/` Rust crates built into the bundle | precedent for shipping a Rust helper |

## 3. Ownership

Shared code must be public, because MM and ABP are public and CF is private. So the shared Rust lives in the MM
repository (Apache-2.0). Dependencies go one way: CF and ABP use MM; MM never depends on them.

| Thing | Single owner | How the others use it |
|---|---|---|
| Provider registry, protocol adapters, keys, data policy, provider limits, usage, run tokens (the **broker**) | MM hub | ABP and CF over the hub's HTTP API (CF also through its existing gate) |
| Lanes, judges, run classes, routing, roles, contracts, briefs, protocols, subagent definitions | MM `crates/agent-core` | CF links it; ABP calls the `mm-agent` helper or a hub operation |
| Confinement and launch | MM `crates/agent-sandbox` | CF links it; ABP runs `mm-agent sandbox ...` |
| One attempt, start to finish | MM `crates/agent-run` | hub queue, CF executor and ABP all call the same function |
| Opening the pull request | MM `crates/agent-publish` | host side only, never inside a sandbox |
| Queue for this machine | MM `crates/agent-queue`, run by the hub | ABP and the CLIs submit to it |
| Placement and retry across machines | CF jobs (existing), a new task kind `agent` | submitted to CF; MM and ABP show its state |
| Planning, review, integration, chat commands, approvals, hooks, the user workflow | ABP | MM and CF offer the submit, watch and approve operations only |

Two queues do not mean two implementations of a task. A task is owned by exactly one queue: the hub's for "this
machine", a CF job for "the cluster". Both call the same attempt function, read the same run class to decide a retry,
and ask the same broker for admission. CF's queue already exists and stays.

`mm-agent` is one small binary (`crates/agent-cli`) with JSON in and out. It lets ABP, hooks and scripts use the shared
code without a running hub for offline work (route, checks, hooks, sandbox). Anything that calls a model needs a hub.
ABP's chat, backends and shell sandboxes keep working without MM; only orchestrator tasks need it.

## 4. Design

### 4.1 Providers and protocols

A provider record extends today's `cloud.rs` record:

```
id, name, base_url, key_ref, protocols: [openai_chat | openai_responses | anthropic_messages]
kind: cloud | local_engine | local_server | peer
locality: this_machine | own_devices | third_party
policy:  max_data_class, trains_on_data (yes|no|unknown), retention_days, region, note
limits:  concurrent, requests_per_min, tokens_per_min, tokens_per_day, spend_per_day
enabled
```

- Local engines (llama.cpp, Rigel, Ollama passthrough, any loopback OpenAI server) are providers too. Locality is per
  model: an Ollama cloud model is `third_party` although the server is local.
- The hub accepts all three protocols from clients. Messages and Chat exist; Responses is added. Outbound it gains
  native Messages and Responses next to Chat.
- Translation goes through one internal form (text, images, tool calls and results, reasoning, usage, stop reason).
  When a request uses something the target cannot express, it is refused with a named error, never silently dropped.
- Effort words map per provider in one table.
- ABP's transports stay as they are: they are clients. Pointed at the hub they need no new code.
- ABP's `providers.yaml` can be imported into the hub (keys go to the vault). ABP's provider screens then edit the hub
  when one is present and the file when not.

### 4.2 Keys

- One vault: the hub's sealed `provider-keys.json` with its master key in the OS credential store.
- Only the broker decrypts a key, and only to put it on an outbound request. No operation returns one.
- A sandbox gets a **run token**: random, hashed at rest, loopback only, expiring with the attempt, bound to one task,
  project, provider and model set, with its own token and request budget. It is a `hosting.rs` key of a new kind.
- Prompts and briefs go to lanes by file or stdin, never as arguments.
- Every stored or shown text passes `redact.rs`. A test plants canary secrets and searches every log, record and
  bundle for them.

### 4.3 Data policy

A project is a repository identity plus: `data_class` (public, working, confidential, personal), `allowed_providers`
(empty by default), `allowed_lanes`, `may_write`, and `open_pr`.

A call is allowed only if the provider is enabled, listed by the project, and its `max_data_class` covers the project's.
The check runs at submit, at routing, on every broker request, and again for every fallback. Privacy mode (ABP's, or the
hub setting) removes every `third_party` provider. A refusal is its own run class and is never retried.

### 4.4 Lanes

A lane is a way to do work: a harness plus a provider route.

| Lane | Harness | Model route |
|---|---|---|
| `claude` | Claude Code, print mode, JSON | broker (Messages), or its own subscription sign-in |
| `codex` | `codex exec --json` | broker (Responses), or its own sign-in |
| `opencode` | `opencode run --format json` | broker (Chat) |
| `openclaw`, `grok`, `agy`, `hermes`, `qwen` | their headless modes | broker where the tool allows a base URL, else own sign-in |
| `abp` | ABP's headless native agent | broker, any of the three protocols |
| `text` | no tools: one completion (covers `ollama` and any model without tool use) | broker |
| chat apps | a text block the user pastes | none |

`abp`, `opencode` and `codex` make "any model" work: whatever the hub can serve, they can drive.

Lane settings: enabled, binary, default model, effort, provider, auth mode (`broker` or `own_login`), timeout. An
unreadable lane file refuses every lane. Each lane records the version it was tested against and keeps a captured output
fixture; `doctor` reports presence, version and sign-in without a prompt, and `doctor --run` sends a small live one.

`own_login` uses a config folder per lane that only that lane's sandbox sees, never the user's home. The agent can read
its own sign-in file there. It is therefore off by default (see open questions).

### 4.5 Sandbox

| Backend | Where | Network |
|---|---|---|
| `linux` | bubblewrap, a new network namespace, Landlock, cgroup limits | loopback only, plus a relay |
| `wsl_vm` | Windows: a throw-away WSL2 distro per attempt, automount and interop off; the `linux` backend inside | the same, relay over stdio |
| `appcontainer` | Windows, commands that need no network (verify, checks) | none at all |
| `container` | Docker on an internal network | proxy only |

Rules:

- Read and write only: a copy of the repository at the base commit, a scratch folder and an output folder. No host
  drive, no home, no credential store, no SSH agent, no Docker socket, no environment beyond an allow-list.
- The relay is the only way out. It listens on loopback inside the sandbox and forwards to one place: the broker, or for
  `own_login` lanes a CONNECT proxy with that provider's host list. On Linux it crosses the boundary by a Unix socket; on
  WSL2 by the launcher's stdio pipes, so nothing new listens on the machine and no firewall rule changes.
- Before a backend is used, probes prove it: read outside the workspace fails, write outside fails, a connection
  elsewhere fails. A failed or missing probe gives `sandbox_unavailable`. There is no unconfined fallback.
- Memory, process count, CPU share and wall clock are capped; the whole tree dies with the attempt.
- ABP's `local`, `ssh`, `wsl` and `windows_job` shell backends stay for interactive use. They are not offered to
  orchestrator tasks.
- macOS has no backend yet, so it refuses agent tasks.

### 4.6 Tasks, queue and results

```
task: id, idempotency_key, project, brief, class | role | lane, model?, effort?, data_class,
      scope (write paths), deps, verify[], expect (file | json | schema), max_attempts, timeout, target (local | cluster)
states: queued, blocked, leased, running, verifying, publishing, succeeded, failed, cancelled, needs_owner
```

- SQLite in the hub home, written before anything starts. After a restart, a `running` task whose process is gone goes
  back to `queued` and counts an attempt.
- The dispatcher takes a slot only when the global, lane, project and provider limits all allow it. Tasks whose write
  scopes overlap do not run together.
- Provider `Retry-After` and quota reset times delay the task without using an attempt.
- A watchdog checks output growth every five minutes (setting). Two checks with none stop the attempt.
- Recurring tasks (the scheduled review) are rows with a schedule, in the same queue.

Run classes, with the exit codes `mm-agent run` returns:

| Code | Class | Queue action |
|---|---|---|
| 0 | `ok` | verify, then publish |
| 2 | usage error | fail |
| 10 | `empty` (or an unmet expectation) | retry with backoff |
| 11 | `no_output` | retry |
| 12 | `timeout` | retry once, then `needs_owner` |
| 13 | `unavailable` | next eligible lane, else fail |
| 14 | `auth` | `needs_owner` |
| 15 | `quota` | fallback in an unused billing pool, else wait for reset |
| 16 | `rejected` (bad model or flag, prompt too large) | fail |
| 17 | `refused` (a tool or permission was denied) | `needs_owner` |
| 18 | `cut_short` | retry |
| 19 | `policy_denied` | fail |
| 20 | `sandbox_unavailable` | `blocked` until a probe passes |
| 24 | `verify` | one repair attempt with the output, then `needs_owner` |
| 130, 143 | `interrupted` | requeue |

Results are judged from the harness's structured end event and error fields, never from model prose. A readable answer
with denied tool calls is `ok` with a warning and a count.

### 4.7 From sandbox to pull request

1. The sandbox returns a git bundle, the report and artifacts. The host never runs git inside the agent's folder.
2. The publisher fetches the bundle into its own bare mirror, which has no hooks and no checkout.
3. It checks: commits descend from the base, paths are inside the task's scope, no secrets. Changes to CI workflows,
   hooks, agent rules or pipeline scripts are flagged and need the owner's yes first.
4. It pushes only `agent/<task-id>`, never forced, and opens a draft pull request. It has no merge, tag, release or
   deploy call.

Working from a separate mirror matters for ABP, where a push from the development checkout deploys: agent branches never
run that hook. The publishing token is in the vault and is used only here.

### 4.8 Routing, roles and effort

One function in `agent-core`, explained in words:

- Classes `frontier`, `fast`, `swarm`: an ordered candidate list each, filtered by two eligibility lists (who may see the
  data: the policy of 4.3; who may change files). The first installed lane on both wins, and each skipped candidate says
  why.
- Roles: plan, build, review, attack review, verify a finding, verify done, research (needs live web), bulk, read,
  private (needs a local model), fan-out, long context. Assignment uses recorded capability facts, then billing order
  (local, free, subscription, per token), then the user's order. An unknown fact never satisfies a role. Review needs a
  different model family from the builder, or the report says the audit is pending.
- Decision order: bulk or mechanical, read many, parallel units, current data, review, findings, done check, ambiguity
  or unknown cause (plan), then build.
- Effort follows complexity, the model and reviewer follow stakes. `auto` effort means medium under 4,000 prompt
  characters and high above, never higher; audits are high; xhigh is only ever explicit.
- Within a class the hub's existing model pick chooses the concrete model. ABP's `model_router` keeps serving chat
  `/route` and may pass its learned preference as a hint; it does not route orchestrator tasks.

### 4.9 Settings (each with a GUI control and an audited operation)

Orchestrator on/off; queue paused; each provider (enabled, policy, limits, spend cap); each lane (enabled, auth mode,
model, effort, timeout); each project (class, allowed providers and lanes, may write, open PR); each sandbox backend;
fallbacks; verify commands; watchdog and its interval; scheduled review and its schedule; hooks (route table,
subagent context, metrics) per project; project rule files writing; companions; model snapshot refresh; privacy mode.

MM shows them in the dashboard and the Python window. ABP shows them in its Settings hub and desktop app, reading and
writing the hub. CF's console shows cluster placement settings only. A value has one store: the hub's, or CF's for
placement.

## 5. Every model-orchestrator feature and where it lives

Modules: `core` = `crates/agent-core`, `sbx` = `crates/agent-sandbox`, `run` = `crates/agent-run`, `q` =
`crates/agent-queue`, `hub` = MM hub and GUIs. "ABP" and "CF" name their surface. The phase is from section 6.

| Feature | Lives in | ABP and CF surface | Phase |
|---|---|---|---|
| Lanes and tiers (planning, working, cheap) | `core::catalog` | ABP agents panel, CF node capabilities | P1a |
| One catalog that docs, tables and installer are generated from | `core::catalog` | same | P1a |
| Classes frontier, fast, swarm; public, private, read, write eligibility; skip reasons | `core::route` | ABP `/route-task`, MCP | P1a |
| Decision tree, role, complexity and stakes, effort table, `auto` effort | `core::route`, `core::effort` | ABP conductor | P1a |
| Stack and role assignment, independent reviewer, private role, gaps stated | `core::roles` | ABP conductor reviewer choice | P1a |
| Route suggestion by keywords, class query, JSON output | `core::route`; op `agents.route` | ABP chat command and MCP | P1a, P4a |
| Subscription plans and headroom | `core::catalog` | settings | P1a |
| Current-model snapshots: probe, check, approve new family or price rise, expiry | `core::snapshot` over the provider model list | settings | P1a, P2a |
| Lane runner, per-lane invocation, completion judges, refusal and denial counts | `run` | CF executor, ABP backends | P3a |
| Exit classes | `core::class` | all | P0 |
| `--expect-file`, `--expect-json`, output cap, timeout, tree kill, signals | `core::contract`, `sbx` | all | P1b, P1d |
| Verify commands from the brief or flags, own timeout, redacted log | `core::contract`; run inside the sandbox | ABP conductor proof | P1b, P3a |
| Audit (read-only) and safe modes, effort floor | `run` (read-only mount for every lane) | ABP review | P3a |
| Windows command shims without a shell; prompt length limit | gone by design: Linux sandbox, prompt by file | none | P2b |
| Quota fallback by billing pool, the lane that ran named, off switch | `core::fallback`, `q` | same record | P1a, P2c |
| Run log: requested model, effort and their source, hashes, no text; route line; quiet | `core::runlog`, `q` | ABP traces | P1b |
| Doctor, live canary, pinned versions, output fixtures | `run::doctor` | ABP setup wizard | P3a |
| Claude worker over a connected MCP service (session, poll, cancel) preferred over CLI | `run` transport `mcp` | ABP MCP client | P3a |
| Task brief | `core::brief`, op `agents.brief` | ABP conductor tasks | P1b |
| Context file, decision log | `core::brief` templates | ABP project context | P1b |
| Acceptance checks file and runner (PASS/FAIL, exit 1) | `core::checks`; commands run in the sandbox | ABP proof | P1b |
| Protocols: build (frame, order, research, context, assign, build, split and merge, one audit, ship, record), checks, context, decisions, research, docs-then-prove, gap analysis, memory and record, numbers, propagate | `core` assets, one copy | ABP skills; MM agent skills | P2d |
| Research triage: several engines, CONFIRMED, DISAGREEMENT, REPORTED, UNVERIFIED | `core` asset and a fan-out task template | ABP conductor | P2d |
| Delegation matrix and cost guidance | generated by `core::project` | same | P2d |
| Privacy gates and data classes | broker policy (4.3), enforced rather than instructed | ABP privacy mode | P1c |
| Eight subagents (planner, builder, reviewer, finding verifier, researcher, bulk, done verifier, reader) with tool lists; per-host variants | `core` assets | ABP `agent_defs` | P2d |
| Route-gate hook (table injected on each prompt), session-start notice, subagent context hook; fail-open, bounded, read-only | `mm-agent hook ...` | ABP native hooks | P2d, P5c |
| Route metrics: turns, dispatches, start and end, durations, tokens, models, route marker, invalid count, summary since a date, rotation, no prompt text | `core::metrics`, `mm-agent metrics` | ABP usage panel, MM dashboard | P1b, P4b |
| Installer: detection, one confirmation or edit, three levels, headless flags, dry run | `core::project`; `mm-agent project apply`, hub wizard | ABP setup wizard | P2d |
| Installer: marked blocks in rules files, hook and MCP merges, backups, manifest hashes, update docs or runtime, uninstall, refuses home-level config | `core::project` | same | P2d |
| Post-install health and sign-in check; "what is left for you" | `core::project` | same | P2d |
| Chat-app paste block | `core::project` | ABP chat | P2d |
| Plugin and marketplace layout, standalone skill packs | `mm-agent export`; publishing is the owner's step | ABP plugins and skills | P2d |
| Companions: codecalc, reliquary-tc, Context7 (opt-in) | `core::project` MCP entries | ABP MCP manager | P2d |
| Model gateway (LiteLLM in the original), loopback, key names only | the hub itself | CF gate | P2a |
| Always-on machine setup and box rules | `core` assets; hub on Linux, existing Docker and k8s files; installers are printed, not run | CF node join | P2d |
| Scheduled weekly review: bounded, read-only, keeps the last good report, environment allow-list, names what watches it | recurring task in `q` | ABP routines, CF job | P2c, P5c |
| Jobs table ("ran, watched by, on failure") | hub Tasks page | ABP, CF console | P4b |
| Guarantees list and dated measurements | `docs/`, tests that fail on expired measurements | none | P7 |
| Catalog advisory checks (OSV, image scan, exceptions with expiry) | `ci/pipeline.py` stage for pinned lane versions | none | P7 |

## 6. Build phases

Phases with the same number can run in parallel: their files do not overlap (P5c is the exception: it follows P5a). Each agent works in its own worktree,
writes its notes to `changes/<phase>.md` (the conductor folds these into `CHANGELOG.md`), and does not push.
Shared generated files are regenerated by the conductor after a wave, not inside a phase. MM commands run at the MM
repository root, ABP commands at the ABP root, CF commands at the CF root.

### P0 (alone, first): skeleton and shared types

- Files: `Cargo.toml` (add `crates/*`), `src/Cargo.toml`, `src/lib.rs`, empty `src/broker/*.rs`, `crates/{agent-core,agent-sandbox,agent-run,agent-queue,agent-publish,agent-cli}/`
  with every module file declared and empty, `crates/agent-core/src/{task,class,record,traits}.rs`.
- Behaviour: the task, run record and run class types; traits `Sandbox`, `Lane`, `Admission`. Later phases add no
  workspace members and do not edit another crate's manifest. P0 also declares every dependency, the `broker` module files
  and their `mod` lines in `src/`, and the dependency of `src/Cargo.toml` on `agent-core`.
- Verify: `cargo test -p mm-agent-core && cargo clippy --workspace --all-targets -- -D warnings`

### P1a: catalog and routing

- Files: `crates/agent-core/src/{catalog,route,effort,roles,fallback,snapshot}.rs`, `crates/agent-core/assets/catalog.toml`,
  `.../classes.toml`, `.../fallbacks.toml`.
- Behaviour: section 4.8 and the lane table; table tests for every decision branch, eligibility and skip reason.
- Verify: `cargo test -p mm-agent-core -- route roles effort fallback snapshot catalog`

### P1b: judges, contracts, records, briefs

- Files: `crates/agent-core/src/{judge,contract,checks,brief,runlog,metrics}.rs`, `crates/agent-core/tests/fixtures/lanes/`.
- Behaviour: one judge per lane from captured output, each with a failing fixture first; expectations; checks file;
  brief fields (ask, scope, non-goals, class, capabilities, denied, checks, verify, report, exit limits); logs with no
  prompt text.
- Verify: `cargo test -p mm-agent-core -- judge contract checks brief runlog metrics`

### P1c: providers, vault reuse, policy, limits

- Files: `src/cloud.rs`, `src/hosting.rs`, new `src/broker/{policy,limits,token}.rs`.
- Behaviour: provider and project records (4.1, 4.3); run tokens; per-provider limits; deny by default. Existing
  `cloud.*` operations and peer keys behave as before; old state files load.
- Verify: `cargo test -p model-mistress --lib -- cloud hosting broker`

### P1d: Linux and AppContainer sandbox

- Files: `crates/agent-sandbox/src/{lib,linux,appcontainer,probe,limits}.rs`, `crates/agent-sandbox/tests/`.
- Behaviour: 4.5 for both, ported from ABP's `appcontainer.py` and `conductor/confine.py` probes; fail closed.
- Verify: `cargo test -p mm-agent-sandbox` on Windows and on Linux; the escape tests must fail when confinement is
  switched off by the test.

### P2a: protocol adapters and the broker's model path

- Files: `src/broker/{ir,chat,messages,responses,forward}.rs`, `src/anthropic_api.rs`, `src/hub.rs` (routes only).
- Behaviour: `/v1/responses` inbound; native Messages and Responses outbound; translation and refusals; run token,
  policy and limits on every request; redaction; streaming.
- Verify: `cargo test -p model-mistress --lib -- broker anthropic` with recorded exchanges from ABP's transport tests.
- Needs P1c.

### P2b: WSL2 backend and relay

- Files: `crates/agent-sandbox/src/{wsl,relay}.rs`, `crates/agent-sandbox/guest/` (base image build and guest helper).
- Behaviour: ephemeral distro (port of ABP's `wsl_vm.py` and the image half of `grok_vm.py`), stdio relay, host
  allow-list proxy. No firewall change.
- Verify: `cargo test -p mm-agent-sandbox -- wsl relay` (live tests behind `MM_LIVE_WSL=1`)
- Needs P1d.

### P2c: queue

- Files: `crates/agent-queue/src/`.
- Behaviour: 4.6 states, leases, restart recovery, slots, scope locks, schedules, class-to-action table. The attempt
  function is a trait, faked in tests.
- Verify: `cargo test -p mm-agent-queue` (includes kill-and-reopen)

### P2d: project setup, protocols, subagents, hooks

- Files: `crates/agent-core/src/project/`, `crates/agent-core/assets/{protocols,agents,rules}/`,
  `crates/agent-cli/src/{main,hook,project,export,metrics}.rs`.
- Behaviour: the installer, hooks, protocols and exports rows of section 5, in our own wording.
- Verify: `cargo test -p mm-agent-core project && cargo test -p mm-agent-cli` (install, edit, update, uninstall in a
  temporary folder)

### P3a: one attempt

- Files: `crates/agent-run/src/`, `crates/agent-cli/src/{run,sandbox,doctor}.rs` (the file list in `main.rs` is made
  by P2d).
- Behaviour: workspace copy, sandbox, run token, lane start, judge, verify inside the sandbox, bundle out.
- Verify: `cargo test -p mm-agent-run` with stub lanes; one live `local` lane against a small model, by hand.
- Needs P1b, P1d, P2a, P2b.

### P3b: publisher

- Files: `crates/agent-publish/src/`.
- Behaviour: 4.7 against a local bare remote; the forge call behind a trait (GitHub first).
- Verify: `cargo test -p mm-agent-publish` (hostile bundle, out-of-scope path, secret, workflow change, no hooks run,
  no merge API in the trait)

### P4a: hub operations and MCP

- Files: `src/hub.rs`, new `src/agents_ops.rs`, `src/lib.rs`, `src/Cargo.toml`, `docs/agents.md`.
- Behaviour: `agents.*`, `task.*`, `project.*`, `provider.policy.*` operations (owner only; MCP follows), queue started by
  the hub, orchestrator off by default.
- Verify: `python ci/pipeline.py`
- Needs P2c, P3a, P3b.

### P4b: MM screens

- Files: `frontend/src/` (Tasks, Projects, Lanes, provider policy, settings), `gui/mm_gui/agents_page.py` and its tests,
  menu entries in `gui/mm_gui/app.py`.
- Behaviour: every setting of 4.9 and the task list, detail, approve, cancel, pause. Built against P4a's operation list,
  which the conductor freezes first, so the two run in parallel.
- Verify: `npm --prefix frontend test && python ci/pipeline.py --only gui`

### P5a: ABP client, sandbox and provider bridge

- Files: ABP `bot/orchestrator/{__init__,client,binary,providers_sync}.py`, `bot/agent_runtime/confined.py`,
  `bot/hotreload.py` (classify the new modules), `scripts/stage_bundle.py` (ship `mm-agent`),
  `tests/test_orchestrator_client.py`, `tests/test_confined.py`.
- Behaviour: submit, watch, cancel through the hub; a `confined` shell backend that calls `mm-agent sandbox exec`;
  import of ABP providers. Every existing backend and sandbox choice stays.
- Verify: `python -m pytest tests/test_orchestrator_client.py tests/test_confined.py tests/test_hotreload*.py -q && python -m ruff check .`
- Needs P4a.

### P5b: ABP headless lane

- Files: ABP `abp_cli/agent_lane.py`, `abp_cli/__main__.py`, `tests/test_agent_lane.py`.
- Behaviour: a headless native-agent run inside the sandbox, with a structured end event the `abp` judge reads; base URL
  and token from the launcher; approvals answered by the task's policy.
- Verify: `python -m pytest tests/test_agent_lane.py -q`

### P5c: ABP surfaces (after P5a)

- Files: ABP `bot/dashboard/orchestrator_api.py`, `bot/dashboard/static/orchestrator-panel.js`, the area registration in
  `bot/dashboard/server.py`, Settings hub entries, `bot/mcp_server.py` tools, slash commands,
  `bot/conductor/orchestrator_worker.py`, `bot/hotreload.py`, desktop app entry.
- Behaviour: tasks, projects, policies and settings screens over the hub; MCP and chat commands; the conductor may
  choose "orchestrator" as a worker (its current workers stay); approvals appear in ABP's approvals view; native hooks
  apply the route table and record metrics.
- Verify: `python -m pytest tests/test_orchestrator_api.py -q && python -m ruff check .`; then the conductor runs
  `scripts/export_openapi.py`, the SDK generation and `scripts/gen_capabilities.py` and `tests/test_capabilities.py`.
- Never push ABP from a phase: its push deploys.

### P6a: CF task kind and executor

- Files: CF `crates/cf-core/src/{model,executor,config}.rs`, new `crates/cf-core/src/agent.rs`, manifests (git dependency
  on MM at a pinned revision).
- Behaviour: task kind `agent` calls `agent-run`; retry and `permanent` follow the run class; a node advertises its
  proven sandbox backends and lanes and only such a node is chosen. `exec` is unchanged.
- Verify: `cargo test -p cf-core agent && cargo clippy --workspace -- -D warnings`
- Needs P3a. Coordinate with whoever is working on CF first.

### P6b: CF network and agent surfaces (with P6a, different files)

- Files: CF `crates/cf-net/src/models.rs` (gate allows run-token model routes from paired nodes, off by default),
  `crates/cf-api/src/catalog.rs` and the console screen for agent tasks.
- Behaviour: a remote attempt uses the submitting machine's broker through the gate, so keys never travel. Publishing
  happens on the submitting machine.
- Verify: `cargo test -p cf-net -p cf-api`

### P7: proof

- Files: `docs/ORCHESTRATOR.md`, `docs/measurements/`, `ci/pipeline.py` (advisory stage), `tests/`.
- Behaviour: what code enforces and what is only instructed; end-to-end runs per lane and provider protocol; canary
  secret sweep; dated measurements.
- Verify: `python ci/pipeline.py`

## 7. Open questions for the owner

1. Subscription sign-ins (Claude, ChatGPT, SuperGrok and so on) inside a sandbox: the agent can read its own sign-in,
   and each vendor's terms apply. Allow `own_login` lanes, or API keys and local models only?
2. On Windows, agent lanes need WSL2 (an AppContainer cannot reach a local broker without an elevated change). Is
   that acceptable as a requirement?
3. CF is private and this document is public. It names CF's role and a few file paths, as other MM docs name CF. Keep
   that detail here, or move P6 into CF's own docs?
4. Which providers may see which projects, and each provider's data class, spend cap and limits? Nothing is allowed
   until you say.
5. After parity, may ABP's Python AppContainer and WSL VM code be replaced by the shared Rust? Until then there are two,
   and only the Rust one runs orchestrator tasks.
6. ABP's approval-gated pusher can push an integration branch to the base branch. It is an existing feature, so it
   stays for your own use and is not reachable from orchestrator tasks. Confirm.
7. MM's unused `router/`, `plugins/` and `server/` path: leave as is, or remove in a separate change?
8. Publish a plugin or skill packs to any marketplace, or only export them locally?
