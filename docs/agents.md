# ModelMistress for agents: what exists, what this changed, what is still open

This answers a list of suggestions from an agent that used the hub for a long summary pass. Each item says where it
stands now. "Done" means it works and was checked on this machine; "partly" names what is missing.

| # | Suggestion | Status |
|---|---|---|
| 1 | Find the hub somewhere Windows does not redirect; say which URL and file were checked | **Done.** `MODELMISTRESS_URL` with `MODELMISTRESS_TOKEN` names the hub directly, with no file needed. `MM_HOME` (or `--home`) moves the control file to any folder, for example one on another drive. Every error names the URL, the file and the variable that would fix it. A fixed port is `serve --port N`, used with `MODELMISTRESS_URL`. |
| 2 | Scoped agent tokens: chat and models, no load, unload, pull or settings; revocable; usage counted | **Partly.** Peer keys already exist (`keys create`): they reach the model routes only (`/v1/models`, chat, completions, embeddings, rerank, audio) and every other route answers `403 forbidden`. Revocation (`keys revoke`) and usage (`usage`) exist, and the key log (`keys log`) records every key change with
whether the hub or an offline command made it. **Done now:** an MCP server that uses a peer key, `mcp --peer` with the key in `MODELMISTRESS_KEY`, which exposes `models_list`, `chat_complete`, `model_request` and `request_status` only. **Missing:** named scopes (`--scope chat,models`) and a `token` alias; today a key is all model routes. |
| 3 | Work without ABP; ABP's relay as an optional extra | **Done, checked.** The hub ran with a minimal environment (no PATH, no Python, no ABP or MM variables). ABP's own client found the hub through `MM_HOME` and authenticated. ABP's relay lives in ABP's repository, not here. |
| 4 | Batch jobs: submit prompts, get a job ID, run in order at a set concurrency, survive disconnects and crashes, check progress and fetch results | **Partly (owner only).** `batch.submit` runs a list of prompts with one model at a set concurrency, and writes each answer to `<home>/batches/<id>/results.jsonl` as it finishes, so a crash loses only the items in progress; a restart runs the rest. `batch.get`, `batch.list`, `batch.results` and `batch.cancel` read and stop it. These are in `mcp --all-tools`, not the core set. **Missing:** peer keys cannot submit a batch, there is no per-key quota, and there is no page in `/ui`. Not run: a batch of real answers from a loaded model. |
| 5 | A status call that shows loaded models, context size, GPU memory, queue depth and uptime | **Partly.** `service.status` (MCP `service_status`, CLI `status`) reports uptime, memory and loaded models; `model.loaded` reports context, slots, KV cache, VRAM and uptime per model. **Missing:** queue depth and aliases in that report. |
| 6 | Short, stable model aliases such as `coder` | **Partly.** Presets (`create` from a Modelfile, `cp`) already give a stable name for a GGUF file. **Missing:** a documented alias list and a `model_list` column that shows it. |
| 7 | Clear error codes: `model_not_loaded`, `busy` with a retry time, `unauthorized`, `context_exceeded` with the limit | **Mostly done.** Every MCP and CLI error reads `code: message`. Chat, completions, embeddings and rerank map llama-server's own errors to stable codes: a prompt over the context window is `context_exceeded` (400, with `n_prompt_tokens` and `n_ctx`), a server still loading is `loading`, and one that reports itself unavailable is `busy` (both 503, with `retry_after_s` and a `Retry-After` header). The `embeddings.create` and `rerank.run` operations and the Ollama shim's chat, generate and embed routes answer the same codes (the shim's `{"error"}` body adds `code`). **Fail-fast is an opt-in:** `fail_fast_busy` (dashboard Settings, or `config.set`) answers `busy` at once when a model's server has no idle slot. It is off by default, so a request still waits in the queue unless the owner turns it on. The check happens just before the request, so a slot that frees up in between is still queued. `not_loaded` stays the name for a model that is not loaded, because renaming it would break clients. Most other failures are still a generic `500 io`. |
| 8 | Structured output (JSON schema or grammar) on chat | **Not verified.** The hub passes chat bodies through to llama-server, which supports JSON schema, but no chat model is installed on the machine used here, so it was not run. |
| 9 | Embeddings with a named default model, for search | **Partly.** `/v1/embeddings` and `embeddings.create` exist and load the model on demand. **Missing:** a default embedding model setting and an MCP tool for it. |
| 10 | Loads and unloads that the owner approves in the dashboard | **Partly.** A peer key asks with `model_request` (`POST /v1/requests`), which loads nothing; the owner lists the queue (`request.list`) and approves (`request.approve`, which loads the model) or denies (`request.deny`), over MCP or `model-mistress call`. The queue is in `<home>/requests.json`. Peer keys still cannot unload. **Missing:** the approval page in `/ui` and a badge for pending requests. Not run: a real approve that loads a model. |
| 11 | Limit CPU threads, and refuse batch work while the machine shows hardware errors | **Not done.** Threads can be set per load (`threads`), but there is no global cap, and no hardware-error check exists. |

## Other gaps found while checking

- **Owner folds.** REA (`rea_`) and ARTEX (`artex_`) are not hub operations, so they are not part of `CORE_OPS` and the
  core set does not hide them. `mcp --with-rea` and `mcp --with-artex` append them on the owner's session, whether or
  not `--all-tools` is set. A peer MCP session gets neither, including through `model_request`. When the hub was
  started with `serve --with-rea` / `serve --with-artex`, Misty offers them under the existing classes. See
  [rea-integration.md](rea-integration.md), [artex-integration.md](artex-integration.md) and
  [HANDOVER.md](../HANDOVER.md).
- **MCP stdio hang (fixed).** A hub started by `mcp --start` inherited the MCP process's stdout pipe, so an MCP client
  would have waited for the hub to exit. The standard handles are now made non-inheritable before the hub starts.
- **Tool count (done).** The MCP server offers the thirteen core tools by default (`CORE_OPS` in `src/client.rs`). Every hub
  operation (about 94) needs `mcp --all-tools`. A tool outside the core set is refused by name, as a tool that does not
  exist.
- **Stale skill.** `skills/mcp-server-development/SKILL.md` describes a `McpServer` struct that the working server does
  not use; it should be rewritten from `src/client.rs`.
- **Smoke test model.** The pipeline's live-chat check picks the smallest chat model of 2 GB or less (never an embedding
  or reranking model), loads it on the CPU with a 2,048-token context, and sends a real chat and a streamed one. It runs
  on the CPU so that another hub holding the GPU's memory does not fail it. The owner's own config lists no model folder,
  so the default run reports the check as skipped; `MM_SMOKE_CONFIG` names a config copy that adds one.

## Using a scoped key

```bash
model-mistress keys create claude-code --requests-per-min 60
```

The command prints the key once (it starts with `mmk_`). Keep it in the environment of the agent, not in a file that
is committed:

```bash
export MODELMISTRESS_KEY=mmk_...
model-mistress mcp --peer
```

To reach a hub that is not in this machine's home folder, also set `MODELMISTRESS_URL` to its address.

To see who changed the keys and when, run `model-mistress keys log`. Each line gives the time, the change, the key id,
the peer, and `hub` or `offline`.

## The orchestrator's operations (P4a, frozen)

The hub runs agent tasks through a queue, each attempt in a sandbox. It is **off by default**: nothing runs, and
`task.submit` is refused with `orchestrator_off`, until the owner sets `agents.settings.set {"enabled": true}`. Switching
it off stops the queue; a task that was running keeps its row and is queued again (an attempt counted) when it is on
again. Publishing (push of `agent/<task-id>` and a draft pull request) is a second switch, `publish.enabled`, also off.

All of these are the owner's, and a peer key the owner ticked "May manage this hub" (`key.manage`) may run them from this machine, over Tailscale or the Transferd overlay, except lane changes, the sandbox's paths and a project's repository fields (see `changes/P4c.md`). Any other peer key reaches the model routes only (`403 forbidden`), and the owner's token is
accepted from this machine only (`403 owner_token_local_only`): the same gate the `key.*` operations pass. They are
listed in `GET /v1/operations`, called with `POST /v1/call/<id>` and offered by `mcp --all-tools`. Every setting has a
get and a set. A bad value is refused and changes nothing. Settings are in `<home>/agents/settings.json`, the queue in
`<home>/agents/queue.db`, and what an attempt left behind in `<home>/agents/tasks/<id>.json`.

| Operation | Does |
|---|---|
| `agents.status` | on or off, queue running, paused, publishing on, task counts per state |
| `agents.settings.get` / `.set` | master switch `enabled`, `paused`, `slots` (global, per lane, project, provider, named overrides), `watchdog_secs` (null: off), `lease_secs`, `backoff_secs`, `backoff_max_secs`, `quota_wait_secs`, `poll_ms`, `default_mode` (work, audit, safe), `token_max_requests`, `token_max_tokens`, `run` (the attempt's switches and limits), `publish` (the publisher's switches and limits); `run`, `publish` and `slots` are partial objects; an unknown name is refused |
| `agents.sandbox.get` / `.set` / `.probe` | backend choice (`auto`, `wsl`, `linux`, `appcontainer`), WSL base image and distro folder; `probe` runs each backend's proofs (starts no agent) |
| `agents.lane.list` / `.set` / `.remove` | lanes: id, enabled, binary, args, `base_url_env`, `token_env`, env, `brief_on_stdin`, provider, model; a new lane starts off |
| `task.submit` | queue a task (project and brief; id, idempotency key, class, role, lane, model, effort, data class, scope, deps, verify, expect, max attempts, timeout optional) |
| `task.list` / `task.get` | list (filter by state or project, newest first) / one task with its result |
| `task.approve` | the owner's yes for flagged paths of a `needs_owner` task; the stored bundle is published, the agent does not run again |
| `task.cancel` / `task.retry` | cancel a task that has not finished / queue a waiting or stopped one again |
| `task.pause` / `task.resume` | pause or resume the whole queue (the same switch as `paused`) |
| `task.bundle` | bundle present and size, changed, out-of-scope and flagged paths, approval, publication, or why there is none |
| `project.list` / `.get` / `.set` | privacy record (profile, internet, domains, allow_paid, allowed providers, class, `allowed_lanes`, `may_write`, `open_pr`) with what applies after the defaults, plus the agent record (`repo`, `remote`, `forge_repo`, `base_branch`, `base_commit`, default `scope`) |
| `provider.policy.defaults.get` / `.set` | the broker's `broker.defaults.get` / `.set` |
| `provider.policy.limits.get` / `.set` | `broker.limits.get` / `.set` |
| `provider.policy.prices.get` / `.set` | `broker.prices.get` / `.set` |
| `provider.policy.usage` | `broker.usage.query` |
| `provider.policy.set` | `broker.provider.set` |

Task states: `queued`, `blocked`, `leased`, `running`, `verifying`, `publishing`, `succeeded`, `failed`, `cancelled`,
`needs_owner`. Error codes the GUI should expect: `orchestrator_off` (409), `no_lane` (409: no enabled lane the project
allows has a provider that may see the data), `nothing_to_approve` (409), `refused` (409: the queue's own refusal),
`not_found` (404), `invalid` (400).

Notes for builders of screens:

- The publishing token comes from a vault the hub does not have yet; until the secrets store exists no token is read
  (the forge falls back to the machine's own `gh` sign-in). Tokens are never returned, logged or stored in a task file.
- The output watchdog cannot see a real attempt's output growth; the hub keeps it satisfied and the attempt is bounded by
  the task's timeout. `fallback` (a different lane after quota or unavailable) is not wired yet: such a task waits.
- `task.pause` and `task.resume` act on the whole queue; there is no per-task hold.
