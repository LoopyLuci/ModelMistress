# AgentSentinel and AgenticRoundTable inside ModelMistress

Both are the owner's own projects. This note says what each one is, where each of its features went in ModelMistress
(or why it did not), how the pieces work, and what was checked. Status words used everywhere below:

| word | meaning |
|---|---|
| **ported** | the logic was rewritten in Rust inside the hub; the Python or TypeScript original is not needed |
| **covered** | the hub already had it (or has it through another module), nothing was added |
| **bridged** | stays in the original project; the hub talks to it through a small, documented interface |
| **left out** | not brought over, with the reason |

The source projects were only read. Nothing was installed into, built in or run from `X:\Projects\AgentSentinel` or
`X:\Projects\AgenticRoundTable` (the round table's zip copy was compared with its folder first: 352 files, no
difference).

## Decisions

The owner was asked once and chose the recommended answer to each question:

1. **Round table: port to Rust, native.** A new `src/table/` module. No Python, no second process.
2. **AgentSentinel: Rust ports plus a trace bridge.** The pure parts are ported (command-safety guard, activity log,
   restorable overwrite). ModelMistress traces are pushed to the owner's own AgentSentinel daemon through its
   `/api/v1/telemetry` ingest. The daemon, the bus, the board and the dashboards stay AgentSentinel's; the hub does
   not start or supervise a Node process.
3. The work lives on the branch `feat/agent-sentinel-roundtable`, cut from `feat/misty` at `7e9a146`.

## The two projects

### AgenticRoundTable (Apache-2.0, Python 3.11+)

A multi-agent "round table": several model-backed agents with roles talk about a goal under a protocol, vote, and a
judge writes the outcome. Hexagonal layout under `packages/` (`core`, `providers`, `orchestrator`, `tools`, `memory`,
`eval`), a FastAPI app in `apps/api` with REST, WebSocket and SSE, a Next.js UI in `apps/web`, and a CLI
(`scripts/agentic`).

- Interfaces: REST (`/tables`, `/agents`, `/playbooks`, `/memory`, `/ops`, `/system`, SSE and WebSocket streams), CLI,
  environment variables for providers, JWT/API-key auth.
- Data: tables, agents, messages, turns, tasks, artifacts, votes, snapshots, child tables; SQLite or Postgres through
  SQLModel and Alembic; optional Redis Streams, Qdrant, pgvector.
- Dependencies: FastAPI, pydantic, SQLModel, httpx, optional Redis, Qdrant, Postgres.

### AgentSentinel (MIT, Node 22 and Python 3.10+)

An observability and control plane for autonomous agents. A TypeScript daemon (`agent-daemon`) with an HTTP API, a
Unix-socket span ingest, SQLite or ClickHouse, S3 snapshots and OTLP export; a Python SDK, gateway (48 `sentinel_*` MCP
tools), CLI and collectors (`agent_sentinel`); a React dashboard (`dashboard-ui`) and a PyQt desktop app (`desktop`).
Two planes: telemetry (spans, metrics, replay, alert rules, pause/step/redirect/kill) and operations (activity log,
approvals and quarantine for deletions, an agent bus with zero-copy attachments, a work board with leases, fences and
resource locks, per-agent tokens, retention, recovery forensics, command-safety rules).

- Interfaces: HTTP `/api/v1/*` with bearer tokens (operator, shared agent, per-agent), SSE stream, UDS ingest, CLI, MCP
  gateway. It is already an ABP module (`abp-module.toml`, `abp-ops.toml`).
- The owner's `VEIL-OF-AI-ARCHITECTURE.md` already names ModelMistress as the feed for its insight plane:
  `POST /api/v1/telemetry` takes ModelMistress traces (`feed: "traces"`), NLP-CLI decisions (`"decisions"`) and bus
  events (`"events"`). This is the interface the bridge uses. **That interface exists only in AgentSentinel's
  uncommitted work** (see "The telemetry contract" below): it is not in any commit of `X:\Projects\AgentSentinel`
  (HEAD `6f0f83d`), so it can still change.

## What was added

```
src/table/        the round table (ported)
  model.rs        agents, table, entries, votes, state machine
  presets.rs      the six agent presets, the judge, the four playbooks
  strategy.rs     who speaks when (moderator, round_robin, debate, pipeline, free_for_all)
  voting.rs       majority, unanimous, weighted, human_final
  engine.rs       the loop: turns, interjections, budget, judge, vote, conclusion
  store.rs        one JSON file per table under <home>/table/
  fence.rs        untrusted-text fencing and the injection scan
  ops.rs          table.* operations, /v1/table/* routes, the live stream
src/sentinel/     what came from AgentSentinel
  guard.rs        command-safety rules (ported from agent_sentinel/recovery/safety.py)
  activity.rs     the activity log (SQLite): tool calls, approvals, guard verdicts, table events
  quarantine.rs   restorable overwrite: the old file is kept before fs_write replaces it or fs_edit changes it
  bridge.rs       trace and decision push to an AgentSentinel daemon (/api/v1/telemetry)
  ops.rs          sentinel.* operations and /v1/sentinel/* routes
frontend/src/views/TableView.vue, SentinelView.vue
```

### Round table

A table is `{agents, goal, strategy, vote_rule, max_rounds, token_budget}`. `table.run` starts it as a background task
and returns at once; `table.get` shows progress; `/v1/table/stream` is the live feed. Every agent turn is an ordinary
hub chat request run through `trace::capture::run_traced`, so each turn has a trace with its tokens, probabilities and
reasoning, filed under `job = <table id>` (`trace.list {job}` lists a table's turns). An agent with `tools: true` runs
through the Misty agent instead (read-only tools by default, approvals refused), so file reads, the calculator, the
index and the datetime tool are available under Misty's own policy.

Protocol states: `created → running → voting → concluded`, with `paused`, `aborted`, `failed` and `interrupted` (a
table that was running when the hub stopped; `table.run` resumes it). A table is written to disk after every entry.

Strategies: `moderator` (the moderator opens each round and may name the next speakers with `NEXT: name`, and may end
with `DONE`), `round_robin`, `debate` (agents are split into for and against, rebuttals, then the judge), `pipeline`
(each agent builds on the last, once), `free_for_all` (every agent speaks at once from the same transcript).

Voting: after the discussion the judge writes a proposal; each agent answers `VOTE: approve|reject|abstain - reason`.
`majority` (more approve than reject; abstentions are not counted), `unanimous` (no reject, at least one approve),
`weighted` (agent weights) and `human_final` (the table waits in `voting` until `table.decide`).

Safety: text from other agents is fenced as data inside a `<transcript>` block with a header saying so; each entry is
scanned for instruction-override phrases and flagged (`flags: ["injection"]`); the fence and flag never block a turn,
they inform the next speaker and the person reading.

### Sentinel parts

- **guard**: `sentinel::guard::check(command, workspace, allowed, shell)` returns `ok`, `warn` or `block` with the rules
  that matched (the PowerShell read-only `$home` incident, deletes of home or a drive root, credential folders, deletes
  outside the workspace, `git reset --hard`, disk tools, registry, services, WSL, Docker volumes, ACLs, `robocopy /MIR`,
  package-cache purges). Hooks: `shell_run` refuses a `block` verdict whatever the policy says; a `warn` verdict makes an
  `auto` policy ask first. `sentinel.check` judges a command without running it.
- **activity**: every Misty run event that matters (tool calls and their outcome, approval requests and answers, guard
  verdicts) and every table state change is appended to `<home>/sentinel/activity.db`. `sentinel.activity` queries it,
  `sentinel.activity.prune` applies a retention in days.
- **quarantine**: before `fs_write` overwrites a file or `fs_edit` changes one, the old content is kept under `<home>/sentinel/quarantine/<id>`
  with a manifest. `sentinel.quarantine.list|restore|purge`.
- **bridge**: `sentinel.config.set {url, token, auto, send_text}` points the hub at the daemon; `sentinel.bridge.push`
  sends traces (and concluded tables as decisions) in batches; with `auto` on, a background task forwards what is new
  every few seconds. Already-sent ids are remembered, failures are reported by `sentinel.bridge.status` and retried on
  the next push. The token is never returned by any operation and is read from `AGENT_SENTINEL_TOKEN` when it is not
  stored. `send_text` (default on, because the owner points it at their own daemon) decides whether prompts, answers,
  reasoning, a table's goal and its transcript lines leave the hub; with it off those columns are sent empty.

Every operation is also an MCP tool (the hub's existing rule) and none is in the peer allowlist: only the owner's token
reaches `/v1/table/*` and `/v1/sentinel/*`.

### The telemetry contract

The bridge was matched to what AgentSentinel's own source accepts, read from its working tree on 2026-11-26. Every
file below is **uncommitted** there (`git status` of `X:\Projects\AgentSentinel`):

- untracked: `agent-daemon/src/store/insight.ts`, `agent_sentinel/agent_sentinel/insight_ingest.py`,
  `agent_sentinel/tests/test_insight_ingest.py`, `VEIL-OF-AI-ARCHITECTURE.md`
- modified: `agent-daemon/src/server.ts`, `agent-daemon/src/store/sqlite-store.ts`,
  `agent_sentinel/agent_sentinel/cli.py`, `agent_sentinel/agent_sentinel/recovery/forensics.py`

What those files accept, and what the bridge does about it:

| the daemon | the bridge |
|---|---|
| `POST /api/v1/telemetry`, bearer token; body `{version: 1, feed, records[]}`; answer `{version, accepted, errors: ["<id>: why"]}` | one POST per batch; the answer's `errors` are shown by `sentinel.bridge.status` and the records retried |
| a zod schema (`TelemetryIngestSchema`) with the length limits of every field; unknown fields are dropped; a field that is `null` is refused | text is cut to each limit in UTF-16 units (what zod counts); nothing is sent as `null` |
| a record goes to the traces, decisions or events table by `trace_id`, `step_id` or `event_id` | traces carry `trace_id`; a concluded table is one decision with `step_id = table:<id>` |
| the store binds every column of its `INSERT` with `node:sqlite` (`DatabaseSync`), and that throws `ERR_INVALID_ARG_TYPE` on a value that is `undefined`: a field left out of the record is a refused record, even where the schema says optional (checked with Node 24 against a scratch in-memory database; the daemon was not run) | every bound column is always sent, empty (`""`, `"{}"`, `"[]"`, `0`) when there is nothing, and `ended_ms` falls back to `started_ms` |
| the trace insert binds no `answer` column: the schema takes it, the daemon drops it | `answer` is still sent (harmless; it will be stored if the daemon starts binding it) |
| `kind`, `status` and `scope` are free strings with only a length limit (16 for `status`) | `status` is `OK`, `ERROR` or `ABORTED`; `scope` is the table or job id, else the configured scope; `agent_id` is `modelmistress` unless configured |

Because the contract is not committed upstream, a change there (a renamed field, a stricter schema) will show up as
refused records in `sentinel.bridge.status` rather than as a crash; the stand-in daemon in the bridge tests
(`conforms()` in `src/sentinel/bridge.rs`) is the place to update.

## Feature mapping

### AgenticRoundTable

| feature | status | where / why |
|---|---|---|
| Domain models: Agent, RoundTable, Message, Vote | ported | `table::model` |
| Domain models: Turn | ported | an entry of the table's transcript, plus its trace id |
| Domain models: Task, Artifact | left out | Misty runs, jobs and pipelines track work; an artifact is a file under Misty's roots |
| Protocol state machines | ported | `table::model::State::can_move` |
| Six agent presets (moderator, researcher, critic, engineer, scribe, analyst) | ported | `table::presets`, plus a judge |
| Four playbooks (security review, design review, incident response, research spike) | ported | `table::presets::playbooks`, `table.create {playbook}` |
| Moderator strategy, turn queue, human interjection | ported | `strategy::Moderator`, `table.say` |
| round_robin, debate, pipeline, free_for_all strategies | ported | `table::strategy` |
| Voting: majority, unanimous, weighted, human_final | ported | `table::voting`, `table.decide` |
| Judge synthesis | ported | `engine` (the judge writes the proposal that is voted on) |
| Structured speech parsing | ported | `VOTE:`, `NEXT:`, `DONE` lines in `table::strategy` and `table::voting` |
| Child tables | left out | a table can be run again; nesting is what Misty pipelines do |
| Snapshots and restart recovery | ported | the table file is rewritten after every entry; an interrupted table resumes |
| Token and cost accounting, budget | ported | tokens only (local models cost no money); `token_budget` stops the discussion |
| Worker pool, priority queue, backpressure | left out | the hub already limits concurrent model calls; `free_for_all` is bounded by the table's agent count |
| Event bus: in-memory | covered | the hub's own SSE streams; `/v1/table/stream` |
| Event bus: Redis Streams, NATS | left out | multi-pod scaling; the hub is one machine |
| Providers: OpenAI, Ollama, llama.cpp, Mock | covered | every model the hub serves (including its upstreams); the Mock provider is a test double in the table tests |
| Model router: scoring, fallback, circuit breaker | covered | Misty's router and the engine's own health handling |
| REST API | ported | `/v1/table/*` and `table.*` operations (and so MCP tools) |
| WebSocket | left out | the hub uses SSE |
| Persistence: SQLModel, SQLite, Postgres, Alembic | ported | one JSON file per table; Postgres and migrations left out (single owner, no schema to migrate) |
| Tool abstraction, allowlists, audit log | covered | Misty's toolbox, per-class policy and the new activity log |
| Built-in tools: calculator, datetime | covered | `calc`, `datetime` |
| Built-in tools: web_search, http_request | covered | `web_fetch` (class `net`, denied by default, private addresses never) |
| Built-in tools: code_exec | covered | `shell_run` (class `exec`, denied by default) and now the guard |
| Built-in tools: memory_note, recall | covered | Misty's index: `rag_*`, `misty.rag.ingest {uri, text}` |
| Vector memory, embeddings, compaction | covered | Misty's index (BM25 plus vectors) |
| Eval harness | left out | the hub has `bench` and the Factory's evaluations; the round table's own harness scores mock providers |
| JSON logs, Prometheus, spans, probes | covered | the hub's logging, `/metrics`, the trace module; each table turn is a trace |
| API keys (PBKDF2), JWT, RBAC, rate limit | covered | the owner's token and peer keys; table routes are owner only |
| Prompt-injection scan, untrusted fencing | ported | `table::fence` |
| PII redaction | left out | hub-wide redaction is the octopus-router work, not this change |
| Security audit log | ported | the activity log |
| Retention defaults | ported | `table.delete`; no timer (the owner decides what to keep) |
| Webhooks | left out | an outbound call to an address the owner did not name is the wrong default; the SSE stream and the bridge cover observers |
| Tenants, cost centres, feature flags, SLO | left out | one owner per hub |
| Next.js UI, static SPA | ported | `TableView.vue` in the hub's own Vue app |
| CLI (`agentic ...`) | covered | the hub's generic call interface reaches every `table.*` operation |
| Postgres, Redis, Qdrant, pgvector, Helm, load tests | left out | deployment machinery for a service; the hub is a desktop program |

### AgentSentinel

| feature | status | where / why |
|---|---|---|
| Command-safety rules (`recovery/safety.py`) | ported | `sentinel::guard`, hooked into `shell_run`, plus `sentinel.check` |
| Activity log (events) | ported | `sentinel::activity`, fed by Misty runs and tables |
| Approvals | covered | Misty already asks and records through `misty.approvals` / `misty.approve`; the answers now go to the activity log |
| Quarantine, restorable deletion | ported | `sentinel::quarantine`, for what Misty can do to a file that is already there: replace it (`fs_write`) or edit it (`fs_edit`) |
| Insight ingest (`/api/v1/telemetry`, `insight_ingest.py`) | bridged | `sentinel::bridge` is the ModelMistress side of the contract |
| Veil of AI layer A (traces) | bridged | traces pushed with `feed: "traces"` |
| Veil of AI layer B (decisions) | bridged | concluded table verdicts pushed with `feed: "decisions"`; Misty's router decisions are not pushed (a follow-up) |
| Veil of AI layer C (bus events) | left out | the bus is AgentSentinel's |
| Span and metric ingest over a Unix socket, SDK sessions | left out | the hub's own trace module records more (every token) and has its own store |
| Control plane: pause, step, redirect, kill | covered | `misty.run.cancel`, `table.stop`, the watchdog, `trace.rerun` for redirects |
| Replay workbench, snapshots | covered | `trace.rerun`, `trace.diff`, and the token-level store |
| SQLite, ClickHouse, S3, OTLP exporters | left out | the hub keeps its own SQLite; the daemon keeps what it is sent |
| Alert rules | covered | the watchdog and the hub's health checks; rules over pushed data stay in the daemon |
| Agent bus and zero-copy attachments | left out | agent-to-agent messaging between separate programs; it works with the daemon, which stays AgentSentinel's |
| Work board, leases, fences, resource locks, presence | left out | same: a coordination service for many agent programs; ModelMistress has jobs and Misty runs |
| Per-agent tokens | left out | tied to the bus; the hub has peer keys |
| Retention of bus, spans, metrics | left out | daemon-side; the hub's own retention is `trace.settings` and `sentinel.activity.prune` |
| Collectors (OpenCode, ABP, Hermes, Codex, Gemini) | left out | they read other agents' logs into the daemon; run them there |
| Recovery forensics (`recovery/`) | left out | the incident tooling for Windows; only the pure safety rules were taken |
| Python SDK, CLI, gateway MCP tools | covered | every hub operation is an MCP tool; the bridge is the SDK's counterpart |
| React dashboard, PyQt desktop app | left out | the hub has its own Vue app; `SentinelView.vue` shows the parts that live here |
| ABP module descriptors | covered | AgentSentinel is already an ABP module; ModelMistress is already one too |
| Helm, k8s, deploy | left out | not relevant to a desktop hub |

## Merge notes

The shared checkout had uncommitted edits by other sessions while this was written (`src/misty/agent.rs`,
`toolbox.rs`, `mod.rs`, `src/hub.rs`, `src/lib.rs`, a `misty/risk.rs` and `redact.rs`). This branch does not contain
them. The places this change touches in those files are small and listed here so a merge can be done by eye:

- `src/lib.rs`: `pub mod sentinel; pub mod table;`
- `src/hub.rs`: operation lists (`table`, `sentinel`), the `call` dispatch (`table.*`, `sentinel.*`), the two route
  merges, and one task started in `serve` (the bridge forwarder).
- `src/misty/toolbox.rs`: the `shell_run` arm asks the guard first; the `fs_write` arm keeps the old file first, and so does the `fs_edit` arm
  (octopus-router's tool, merged since: `edit_file` calls `sentinel::quarantine::keep` just before it writes).
- `src/misty/agent.rs`: `act` asks the guard and, on a `warn`, raises the `exec` policy of that one call to `ask`.
  The octopus-router work adds a `risk` label to the same approval; the two are independent and can both show.
- `src/misty/runs.rs`, `src/misty/ops.rs`: a tap on run events (`Runs::set_tap`, installed once by `ops::call`).

### With `feat/misty` (e27c9ca, server-log telemetry)

`feat/misty` moved on to e27c9ca (`src/loadlog.rs`, `model.telemetry`, changes in `engine.rs`, `serving.rs`, `catalog.rs`,
`hub.rs`, `lib.rs`, CHANGELOG, README, docs) after this branch was cut. A trial merge with `git merge-tree` (nothing was
merged, committed or pushed on either branch) has **one conflict, `CHANGELOG.md`**: both sides add an entry at the top of
"Unreleased"; keep both. `src/hub.rs`, `src/lib.rs` and `docs/HANDOVER.md` merge by themselves (the two sides add lines in
different places). The merged tree passed `cargo check -p model-mistress --all-targets` (tried before the CHANGELOG and
HANDOVER entries were added, which do not change the build); its tests were not run.

## Checked

Everything here was run on 2026-11-26 (Windows 10, the worktree `D:\ClaudeCodeTemp\ModelMistress\roundtable-wt`,
branch `feat/agent-sentinel-roundtable`). What was **not** run is listed after it.

### Compile, lint, tests

| what | result |
|---|---|
| `cargo test -p model-mistress --lib -- --test-threads=6` | **672 passed, 0 failed, 6 ignored (120 s)** (the `factory::` tests fail at the default thread count; that is not new) |
| `cargo clippy -p model-mistress --all-targets -- -D warnings` | clean (exit 0) |
| `rustfmt --check` on `src/sentinel/`, `src/table/` and the shared files touched (`hub.rs`, `testing.rs`, `misty/{agent,ops,runs,toolbox}.rs`) | clean |
| frontend `npm run check` (type check with `vue-tsc`, Vitest, production build) | **type check clean; Vitest 17 files, 156 tests passed; build ok (171 modules)** |

Build settings: MSVC `vcvars64`, `MM_CMAKE_GENERATOR=Ninja`, `CARGO_TARGET_DIR=D:/mmt` (the tests), a separate target
folder for the hub binary used in the real run, `CARGO_NET_OFFLINE=true`, `CARGO_BUILD_JOBS=2`.

### A real run on a scratch hub

The hub binary of this branch was started on port 7931 with its own home
(`D:\ClaudeCodeTemp\ModelMistress\scratch-home`, not the owner's), its own owner token, and one real model:
`Bonsai-1.7B-Q2_K` (a 596 MB GGUF) on the stock `llama-server` of the owner's `engines/bundled`, CPU only
(`-ngl 0 -np 2 -c 8192`; the speed test below used the server's default thread count, the tables after the
first stall used `-t 6`). The hub, the stand-in daemon and the model server were stopped afterwards and the
scratch home was deleted; the owner's own hubs (three `model-mistress.exe` processes) were not touched.

- **Speed**, so the model is known to work: 900 tokens generated (`completion_tokens` 900, `finish_reason` length) in
  20.3 s, 44.4 tokens/s by wall clock (the server reported 46.3 tokens/s). This was taken once, when the machine was
  quiet; see the stall note below.
- **A round table, end to end**: `table.create` (`critic`, `engineer`, `scribe`; `round_robin`, 2 rounds, `majority`)
  then `table.run`. Six turns, a judge proposal, three votes, a verdict: `approve 1, reject 0, abstain 2` so
  **approved**, 10 entries, 1612 tokens. One vote did not follow the `VOTE:` format and was kept as an abstention with
  the flag `unparsed`. The table was stopped while it voted (`table.stop`: state `paused`, the call in flight recorded as
  an `aborted` trace) and resumed with `table.run` to the end. The 11 traces are filed under `job = <table id>`
  (`trace.list {job}`): 10 `ok`, 1 `aborted`.
- **`human_final` and the live stream**: a two-agent `pipeline` table went to `voting` with `awaiting: decision`;
  `table.decide` concluded it (`decided_by: human`, the agents' own votes shown but not binding). The server-sent stream
  `/v1/table/stream` delivered `hello, state, entry, entry, state, entry, entry, entry, awaiting, concluded`.
  A table written before a hub restart was still listed after it.
- **Access**: with `allow_loopback_no_token = false`, `/v1/table/list` answered 401 without a token and with a wrong
  one, 200 with the owner token. A peer key got 200 on `/v1/models` and **403** on `/v1/table/*`, `/v1/sentinel/*` and on
  `/v1/call/table.*` and `/v1/call/sentinel.*`.
- **The guard, with no model choosing the call** (Misty pipeline steps of kind `tool`, which run the real tool code):
  `shell_run` of a delete outside the working folder is refused with `BLOCK delete-outside-workspace`; a delete inside a
  `.ssh` folder with `BLOCK delete-credentials`; `echo` ran (exit 0). `sentinel.check` (not run) judged
  `Remove-Item -Recurse -Force $HOME` as `block` (`delete-home-or-root`) and `git reset --hard HEAD~3` as `warn`
  (`git-destructive`). The two delete commands used in the run named folders that do not exist, so nothing could have been
  lost if the guard had failed.
- **The guard, with the model choosing the call**: Bonsai made real `shell_run` calls through `misty.ask`: `echo` ran;
  a delete command whose path the model garbled (backslash escapes) was refused by the guard as a drive-root delete and
  appears in the activity log as `guard.block refused`. Misty's own check refused a first call with `cwd: /`
  before the guard ("outside the folders Misty may use").
- **Restorable overwrite**: `fs_write` with `overwrite` twice on the same file kept the first version (id, size,
  SHA-256, reason `fs_write overwrite`). `sentinel.quarantine.restore` without `overwrite` refused because the file
  exists (as designed); with `overwrite: true` the original came back and the replacement was kept first; restoring after
  the file was deleted worked.
- **The activity log** held, in order, the table events, the bridge pushes, `guard.block`, `quarantine.keep`,
  `quarantine.restore` and the model-driven `tool` calls (`sentinel.activity`).
- **The bridge, against a stand-in** (`standin-daemon.mjs`, a Node script written for this run, **not** the real
  AgentSentinel daemon): it checks each record against AgentSentinel's zod schema (length limits, unknown fields dropped,
  `null` refused) and stores it with the daemon's own `CREATE TABLE` and `INSERT` text on `node:sqlite` (Node 24.11.1).
  `sentinel.bridge.push` sent 12 records (11 traces, 1 decision) in one batch; all 12 were accepted and stored; a second
  push sent nothing (12 already sent). A trace left without its optional fields (the shape this bridge sent before it
  was corrected) was refused by the stand-in with `Provided value cannot be bound to SQLite parameter 4`; a wrong token
  gave 401.

**One problem seen, not in this code.** Twice, the model server of the CPU-only `Bonsai-1.7B-Q2_K` slowed to a crawl in
the middle of a table (down to 0.01 to 1 token/s, using about two cores) although the machine was at 20 to 30 % load,
and a 40-token request sent through the hub at the same time did not finish in 90 s. Stopping the table, reloading
the model and resuming it fixed it each time (a table can be resumed, which is what the stop and resume are for). The
model file is reached through `D:\cold\...`; whether memory-mapped weights were being paged out, or something else, was
not found out. `--no-mmap` is not accepted by this `llama-server` build (it has `--load-mode`). Treat any speed figure other than the 900-token one above as
unmeasured.

### Not run

- **The real AgentSentinel daemon** (Node), its zod, its dashboard, its database: nothing of AgentSentinel was run or
  installed (the projects are read-only). The bridge is matched to the daemon's source, and checked against a stand-in
  that copies that source's schema and SQL. The contract itself is uncommitted upstream (see above).
- The **automatic forwarder** (`auto: true`) in a real hub: only `sentinel.bridge.push` was used; the forwarder is
  covered by unit tests against the stand-in only.
- An agent with **`tools: true` inside a round table** (the Misty path): unit tests only; every table in the run used
  plain turns.
- The **frontend in a browser**: `TableView` and `SentinelView` were type-checked, unit-tested (jsdom) and built, but
  not opened or looked at.
- **PowerShell-specific guard rules through `shell_run`**: on this machine `shell_run` ran the command with `cmd`
  (`Write-Output` was "not recognized"), so the PowerShell rules were exercised through `sentinel.check` and the unit
  tests, not by running PowerShell.
- A model on the **GPU**, a **Prism** model, **`weighted`** and **`unanimous`** voting, and the **`moderator`**, **`debate`**
  and **`free_for_all`** strategies with a real model (unit tests only).
- The **desktop app** (Tauri) build.
- A merge with `feat/misty`: see "Merge notes".
