# ModelMistress Agent Workflow Engine — Architecture & Handoff Design

> **Handoff status (2026-12-31):** The durable workflow engine, studio panel, and screenshots are committed. Workflow tests, frontend type checking, frontend tests, and the production build passed locally before the interruption. The full pre-push pipeline, including Clippy, still needs to run on this branch. The branch is not merged into main.

Branch: `cloud/mm-workflows` (based on `cloud/wip-2026-12-31` at `a27260e`)
Worktree: `D:\worktrees\mm-workflows`

## Reference Research Summary
- **Primary reference:** `@thedelost`, *"Harness, Loops and Graphs: How to Build AI Agents That Actually Finish the Job (full guide)"* (https://x.com/thedelost/status/2130631025994629299).
  - Access note: X API returned only the article title and WebFetch returned HTTP 403 on `x.com`. WebSearch returned excerpts of sections 01–03 plus companion analyses (TensorFolk & DEV Community) confirming the three-layer architecture:
    1. **Harness** — execution environment, permissions, run contract, narrow tools, external state/memory, and hard limits outside the conversation.
    2. **Loop** — repeated attempts, structured failure feedback/transitions between attempts, and explicit termination conditions.
    3. **Graph** — explicit dependencies, branching, parallel fan-out/fan-in, subgraphs, handoffs, and durable workflow lifecycle.
- **Additional patterns synthesized:** LangGraph (typed state graphs, reducers, checkpointing, HITL interrupts, subgraphs, time travel), Temporal (durable execution, crash-safe resume, idempotent activity/tool calls with retry/backoff, timeouts), OpenAI Agents SDK / Swarm (handoffs), Anthropic *"Building effective agents"* (chaining, routing, parallelization, orchestrator-workers, evaluator-optimizer), Truthful AI `HardConstraintEnforcer` (external budget caps), and ModelMistress's `src/loop_guard.rs`.

## Codebase Integration Points (Clean Merge with Parallel Streams)
- Existing dependencies already in `src/Cargo.toml` (zero new crates needed): `tokio`, `axum`, `rusqlite` (bundled), `serde`, `serde_json`, `serde_yaml`, `chrono`, `uuid`, `regex`, `parking_lot`, `thiserror`, `anyhow`, `tracing`.
- **Backend module:** `src/workflow/`
  - `types.rs` — `WorkflowGraph`, `WorkflowState` + `StateReducer`, `NodeKind` (LlmCall, ToolCall, SubAgent, Code, HumanApproval, ParallelFanOut, Subgraph, AgentHandoff, Evaluator, Router, Compactor), `EdgeCondition`, `LoopSpec`, `BudgetLimits`, `SafetyPolicy`, YAML/JSON import/export + static `validate()`.
  - `builder.rs` — fluent Rust `WorkflowBuilder` API.
  - `store.rs` — SQLite durable store (`home/workflows/workflows.db`, WAL mode): `workflows`, `runs`, `checkpoints`, `step_executions` (idempotency cache), `approvals`, `audit_log`, `schedules`, `run_memory`, plus `fork_from_checkpoint` for time-travel replay.
  - `harness.rs` — external `BudgetEnforcer` (tokens, wall time, cost, steps, tool calls), `LoopGuard` wrapper, ModelMistress Do-Not policy enforcer (no TLS changes, no disabling target gate, no accepting credentials, no replaying network traffic, no ARTEX code, no restarting dead REA children), risky-tool HITL gate, audit trail, per-run `PLAN.md` + `PROGRESS.md` files, and context compaction/summarization.
  - `executor.rs` — async `LlmProvider` / `ToolProvider` / `AgentProvider` trait hooks (plus `HubProviders` and `MockProviders`), step-by-step checkpointed execution, parallel fan-out/fan-in, subgraphs, handoffs, retries/backoff, timeouts, pause/resume/cancel, crash-safe resume, time-travel replay, and `broadcast` SSE events.
  - `templates.rs` — built-in templates: `prompt_chaining`, `routing`, `parallelization`, `orchestrator_workers`, `evaluator_optimizer`, `long_horizon_harness`.
  - `scheduler.rs` — interval/cron-like/one-shot schedules & webhook/event triggers backed by SQLite.
  - `api.rs` — Axum routes under `/v1/workflows/...` including SSE `GET /v1/workflows/runs/:run_id/stream`.
  - `tests.rs` — unit, integration, crash/resume, time-travel, HITL, policy/budget, and 100+ step soak tests (mock models / 50mb tier only).
- **Minimal hub wiring (`src/lib.rs` & `src/hub.rs`):**
  - `pub mod workflow;` in `src/lib.rs`
  - `pub workflows: Arc<crate::workflow::WorkflowService>` on `Hub`
  - `.merge(crate::workflow::api::routes())` in `hub::router`
  - `crate::workflow::start_background(&hub)` in `hub::serve`
- **Self-contained Frontend (`frontend/src/`):**
  - `frontend/src/workflows.ts` — typed API + SSE client using `hubFetch` and `sse` from `@/transport`.
  - `frontend/src/views/WorkflowsView.vue` — production-grade workflow studio (Templates, Visual SVG DAG/Graph Builder & YAML/JSON editor, Live Run Monitor with SSE timeline + PLAN.md/PROGRESS.md + Budget gauges, Time-Travel Checkpoint Inspector & Fork, HITL Approval Queue, Schedules/Triggers) using existing `global.css` design tokens (light & dark themes).
  - `frontend/src/views/WorkflowsView.test.ts` — Vitest unit tests.
  - Minimal 1-line route/nav additions in `frontend/src/router/index.ts` and `frontend/src/App.vue`.
- **Screenshots** (headless, no visible window): `docs/screenshots/workflows-studio-dark.png`, `docs/screenshots/workflows-run-monitor.png`, `docs/screenshots/workflows-light.png`.
