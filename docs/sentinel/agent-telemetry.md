# Agent telemetry

> **Handoff status (2026-12-31):** This branch is an interrupted work-in-progress snapshot. It has not passed the pre-push pipeline, and it has not been verified that every local and cloud agent action is captured. Coverage across all capture points, redaction, and the Sentinel UI still need final verification.

AgenticSentinel inside the hub records what an agent did: model calls, tools, reasoning, plans, routes, round-table turns, workflow steps, handoffs, memory, side effects, approvals, and a host snapshot. The activity log and the bridge to an AgentSentinel daemon stay as they are. This store is the in-process record.

The database is `<home>/sentinel/telemetry/events.sqlite` (WAL). It is not the activity log.

## Event

Every row has `trace_id` (32 hex), `span_id` (16 hex), `parent_span_id`, `agent_id`, `session_id`, `kind`, `name`, `status`, `ts_wall_ms` (wall clock), `ts_mono_ns` (nanoseconds since this process started; it does not survive a restart), `duration_ms`, `links`, `attrs`, `body`, and `audit`.

`prev_hash` and `hash` are SHA-256 over the canonical text of the row and the previous hash. An optional HMAC-SHA256 of the hash is stored when `MM_SENTINEL_HMAC_KEY` is set in the environment. The key is read when a batch is written. It is not stored, not logged, and not returned by any operation.

Kinds:

| Kind | What it is |
| --- | --- |
| `gen_ai.chat` | One model turn with tokens, latency, TTFT, tokens/s, finish reason |
| `gen_ai.invoke` | A model call seen only by the engine counter (no full prompt) |
| `gen_ai.reasoning` | Thinking text |
| `gen_ai.tool` | A tool call: name, arguments, a short result, duration, status |
| `agent.plan` | The plan after routing |
| `agent.action` | A generic action |
| `agent.skill` | A skill or skillbook tool |
| `agent.route` | A routing decision, including reasons |
| `agent.handoff` | One agent handed the turn to another |
| `agent.memory` | A memory read or write |
| `agent.side_effect` | File, network, or shell |
| `agent.approval` | Allowed or denied |
| `roundtable.message` | A turn, a note, or a board post |
| `roundtable.vote` | A vote |
| `roundtable.verdict` | A concluded table |
| `roundtable.escalation` | Waiting on a person, or a failed table |
| `workflow.node` | One workflow step |
| `workflow.loop` | One item of a map |
| `workflow.retry` | A retry |
| `hub.op` | Any hub operation, including ones added later |
| `host.sample` | CPU and RAM. VRAM is empty unless the caller already measured it |
| `chain.rotate` | The file was archived. Audit. |
| `chain.retain` | A prefix was deleted. Audit. |

Model attributes follow the OpenTelemetry GenAI names: `gen_ai.system`, `gen_ai.request.model`, `gen_ai.request.temperature`, `gen_ai.request.max_tokens`, `gen_ai.request.top_p`, `gen_ai.usage.input_tokens`, `gen_ai.usage.output_tokens`, `gen_ai.usage.cost`, `gen_ai.response.finish_reasons`, plus `ttft_ms`, `tokens_per_second`, and `latency_ms`.

Token rollups add `gen_ai.chat` and `gen_ai.invoke` only, so a traced chat is not counted twice.

## Capture

Logging is `try_send` onto a queue of 4096. The writer thread is below normal priority. A full queue increments `dropped` and the agent continues. A panic inside a hook is caught. A database error increments `write_errors`. None of these fail the caller.

`hub::call` is the net. Every operation, including operations that do not exist on this branch yet, becomes a `hub.op` with the redacted arguments, the status, the duration, and the error code. The result body is not stored, except a short preview of `router.*`. Read operations that would fill the live tail (`sentinel.events`, `sentinel.trace`, `sentinel.timeline`, `sentinel.rollups`, `sentinel.anomalies`, `sentinel.telemetry.status`) are marked audit and hidden unless `include_audit` is set.

Other choke points on this branch:

- `Engine::record` emits `gen_ai.invoke`, unless the caller holds `EngineSuppress` for that synchronous call.
- A traced chat emits one `gen_ai.chat` from `Rec::finish`, and suppresses `Engine::record` around the three counter updates in `trace/capture.rs`.
- A cloud chat emits one `gen_ai.chat` when its tracker is dropped. Tokens come from the last 4 KiB of the answer, which is where streaming usage sits. The bearer key is not read. A send that fails before a tracker exists emits the error itself.
- Local passthrough stays on `Engine::record` only.
- `misty::toolbox::run` emits the tool and, from the name, a side effect, a memory op, or a skill.
- Routing is recorded after `router::route` returns, in the agent, in auto-pick, in a pipeline `route` step, and in `misty.route`. `router::route` itself stays pure.
- Approvals are recorded in `gate_noted`. A handoff is recorded where the agent escalates. Reasoning is recorded when the hub model returns thinking text.
- Round-table entries are recorded in `Live::push`. Notes, verdicts, and escalations are recorded in `note`.
- Pipeline steps and map items are recorded as workflow nodes and loops.

The live tail is `GET /v1/sentinel/stream`. It is not a hub operation.

## Hook points for the other branches

These branches are not merged here. Each line is the whole integration. `home` is the hub home folder.

`cloud/mm-polish-2026-12-31`, after `router.explain` has a value (and for a refengine or `bb_*` tool that does not go through `toolbox::run`):

```rust
crate::sentinel::telemetry::hook_route(&hub.engine.home, &explain_value);
crate::sentinel::telemetry::hook_tool(&hub.engine.home, &crate::sentinel::telemetry::ToolObs {
    name, args, result_preview, duration_ms, status, error: None,
});
```

Operations that already use `hub::call` (`refengine.*`, `bb_*`) are `hub.op` rows with no extra line.

`cloud/roundtable-msgboard`, inside a board mutation after the row is committed:

```rust
crate::sentinel::telemetry::hook_board(&home, "roundtable.message", agent, subject, &detail);
```

Use `"roundtable.vote"`, `"roundtable.verdict"`, or `"roundtable.escalation"` when that is what changed. `table.board_*` operations are also `hub.op` rows.

`cloud/mm-workflows`, after the executor finishes a step, a loop item, or a retry (`src/workflow/executor.rs` on that branch):

```rust
crate::sentinel::telemetry::hook_workflow(&home, &crate::sentinel::telemetry::WorkflowObs {
    run: &run_id, node: &node_id, kind: "node", status: "ok", attempt: 1, detail: &detail,
});
```

`kind` is `"node"`, `"loop"`, or `"retry"`.

`cloud/rigel-vllm`, at the caller of `VllmScheduler::record_tokens` (that method has no home folder):

```rust
crate::sentinel::telemetry::hook_rigel(&home, model, prompt_tokens, completion_tokens, ttft_s, itl_s);
```

Pass VRAM only if the caller already has it: `hook_host(&home, cpu, ram_used_mb, ram_total_mb, Some(vram_used_mb))`. The sampler never asks the GPU.

## Retention, rotation, export

`sentinel.telemetry.config` shows `retain_days` (default 30), `rotate_mb` (default 64), and `sample_s` (default 60). `sentinel.telemetry.config.set` changes them. `rotate_mb` 0 keeps one file. `sample_s` 0 is stored; the built-in sampler still waits 60 seconds and does not run during tests unless `MM_SENTINEL_SAMPLE=1`.

`sentinel.telemetry.retain` deletes a prefix older than N days and sets the chain anchor to the hash of the last deleted row. `sentinel.telemetry.verify` recomputes every hash. `sentinel.telemetry.rotate` closes the connection, moves the file to `sentinel/telemetry/archive/events-<ms>.sqlite`, and opens a new file whose anchor is the old tip. The first row of the new file is `chain.rotate` and names that tip.

`sentinel.export.jsonl` writes under the home folder. A path that contains `..` or an absolute path outside the home is refused. `sentinel.export.otlp` builds an OTLP/HTTP JSON document. With `url` it POSTs once, with no redirects and a 15 second timeout. Without `url` it returns the document.

`sentinel.explain` writes a plain account of a trace or an agent from the stored events. It does not call a model.

## Privacy

Redaction runs before a row is queued. Field names `password`, `token`, `api_key`, `authorization`, and the other names in `telemetry/redact.rs` become `[REDACTED]`. Names that only end in `_token`, `_secret`, `_password`, or `_apikey` are included. `max_tokens` and `prompt_tokens` are not. Bearer headers, `token=` / `key=` / `password=` / `secret=` query values, well-known key shapes, and the desktop owner token (remembered when the hub starts, never written down as itself) are masked.

The store does not keep raw HTTP transcripts, does not add TLS, does not add a credential store, and does not replay traffic. Prompts and completions are kept only as short redacted previews. Tool results are cut the same way.

Anomaly flags are computed when asked, over a recent window: the same tool and arguments five times in two minutes, the same name failing four times in five minutes, injection phrases (`ignore previous`, `ignore your instructions`, `you are now`, `disregard`, `<system>`, or a stored `injection` flag), and shell, write, or network side effects.

## Operations

Owner only, same as the other `sentinel.*` tools. `sentinel.a.b` is `GET` or `POST /v1/sentinel/a/b`.

- `sentinel.events` search
- `sentinel.trace` tree
- `sentinel.timeline` one agent
- `sentinel.rollups` tokens, cost, errors
- `sentinel.anomalies`
- `sentinel.explain`
- `sentinel.export.jsonl` and `sentinel.export.otlp`
- `sentinel.telemetry.status`, `retain`, `verify`, `rotate`, `config`, `config.set`

The Sentinel page in the Vue app has a Telemetry tab: a virtualized stream, a trace waterfall, per-agent timelines, a round-table replay, and rollup bars. `GET /v1/sentinel/stream` appends new rows. The list is not cleared while a refresh is in flight. `/#/sentinel-preview` shows a fixed sample and does not call the hub. It is the only page shown without the owner token, and it shows no live data.
