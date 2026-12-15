# Handover

Read this before changing the REA proxy or the ARTEX fold. The hub's measurements stay in [docs/STATUS.md](docs/STATUS.md). This file is only the custom fold on `RechargedIdeas/ModelMistress`.

The branch is LoopyLuci `main` (Misty, 0.4.2) plus this fold. It is not the old orphan history. Do not replay `src/engine.rs`, `src/hub.rs`, `src/serving.rs`, or `src/build.rs` from the orphan commits onto this tree. Those files moved in upstream and copying them drops Misty.

## Orchestrator (branch `feat/orchestrator`)

A shared launcher, sandbox and task queue for MM, ComputeFabric and ABP. Read [docs/ORCHESTRATOR-DESIGN.md](docs/ORCHESTRATOR-DESIGN.md)
for the design and phases, and [docs/agents.md](docs/agents.md) for the frozen list of 29 operations (`agents.*`, `task.*`,
`provider.policy.*`, `project.*`). Each phase left a note in `changes/P*.md`.

- **Merged on the branch:** P1 to P4 (core catalog, sandbox, run, queue, publish, CLI, provider policy, project gating, hub
  operations, Agents screens on the dashboard, desktop window and phone). Off by default: `agents.status` reports
  `enabled: false`. Privacy profiles are Local only (default), Trusted and Open; internet levels are none, allowlist,
  read_only_fetch and open.
- **Not done:** WSL2 and QEMU base images (recipes only; nothing was booted), P5 (ABP client, provider bridge, skills), P6 (CF
  side, kept in CF's private docs), P7 (proof and measurements), the secrets-only store, the `mm-agent` binary next to the hub
  for the Linux backend, QEMU in `mm-agent sandbox`, a swarm engine, lane fallback and per-task pause. Nothing was run live
  against a model or a VM.
- **Tests on the merged tree:** `cargo test --workspace` (without the desktop crate) 1506 passed; frontend 336 passed. The
  older Python GUI tests `test_look`, `test_pages` and `test_audio_clean` fail on a machine with PySide6 6.7.2 instead of the
  pinned 6.12.0; that baseline was not proven.
- **Checkout traps:** `.gitattributes` forces LF for `crates/agent-core/assets/**` (CRLF broke three tests). The Android
  build needs `engines/llama.cpp`, `engines/stable-diffusion.cpp` and the nested `ggml` of the latter checked out
  (`git submodule update --init --depth 1`; point the URL at GitHub if a local path is recorded).
- **Pushing:** the pre-push pipeline takes about 15 minutes; use SSH keepalives and a short `CARGO_TARGET_DIR`.

## Qwen4 Tarkh Mobile on the phone

`Qwen4-35B-A3B-Tarkh-Mobile-96E-Turbo-Q4Core-Q2-PV` (10.8 GB, architecture `qwen4exp`, tensor types 2, 0 and 42) now loads in
the Android app, but its output is garbage and the screen stutters. Findings, in order:

1. The load failed with the generic "could not load this GGUF file" because llama.cpp's log is invisible on Android. The JNI
   now forwards the log to logcat (tag `mm-llama`, load-time lines only) and puts the last warning or error in the message.
2. The real reason was `unknown pre-tokenizer type: 'qwen4'`. `engines/patches/mm-qwen4-pretok.patch` reads it as the Qwen3.5
   splitting rule (as Rigel does); the Android CMake applies it.
3. After that it generates, wrongly. Reading the 2-bit codes as symmetric levels did not fix it (reverted). The file has no
   `hadamard` keys, unlike the 256E file. No description of the format from the maker was found.
4. Wrong output sends the router across all 96 experts, so the 10.8 GB file is paged through about 3 GB of free RAM; that, not
   heat, is the stutter. A correct decode needs about 1 GB per token.
5. The Android app runs plain llama.cpp, not Rigel. Rigel's paged experts use GPU slots. Open work: a CPU-only expert pager in
   the app, and the maker's decoding rules.

## Do this next, in this order

1. **Run the sequence against a real ARTEX process.** This repository was not proven against the Go binary. The sandbox that wrote the fold had no Go and no PostgreSQL, so it could not start the engine. Do not add another mock in place of this run. On a machine that already has ARTEX and its database:

   ```bash
   export MM_ARTEX_URL=http://127.0.0.1:8787
   export MM_ARTEX_TOKEN=<session token>
   model-mistress artex status
   model-mistress artex bind <model> --key <peer> --context-k <n> --task <id>
   model-mistress artex task-create "<description>" "<goal of at least 80 bytes that names the allowed host>"
   model-mistress artex scope <id>
   model-mistress artex findings --task <id>
   ```

   Success looks like this: `status` reports `ready` and `llm_configured` and does not treat `/api/health` as proof. `bind` returns an id, `active: true`, and when `--task` is set, `pinned: true`, with no API key in the JSON. `task-create` returns the task plus `scope_empty`. If that is true, the next command is `scope-add`, not a second create. `findings --task` must send `task_id`, not `task`.

   If the token is refused, stop and fix the header. If bind returns an id but the task still uses another profile, the `PUT /api/tasks/{id}/llm` body is wrong. If create's id is not a string of digits, scope was not read. Paste the response that is not the shape above, and change only the client that was wrong.

2. **Stop.** The MCP session test is `folded_tools_reach_the_owner_session_and_never_a_peer` in `src/client.rs`. It already checks that `artex_` is absent until a link is passed, that `tools/call` reaches `ArtexLink::dispatch`, and that a peer session gets neither `rea_` nor `artex_`. Do not add a second crate that `include!`s `artex.rs`.

Do not add TLS, a console that calls the engine, more tools, credentials, traffic replay, or a switch that turns `target_gate` off.

## Misty

Misty runs inside the hub process. `mcp --with-rea` and `mcp --with-artex` set the variables for that MCP process only. The hub has to be started with them:

```bash
MM_ARTEX_URL=http://127.0.0.1:8787 MM_ARTEX_TOKEN=<token> model-mistress serve --with-artex --with-rea
```

`MM_ARTEX=1` and `MM_REA_PROXY=1` in the hub's environment are the same switches. The default MCP list is the thirteen
core tools, including `system_status`. The folds are appended on that owner session; they are not hidden behind `mcp --all-tools`. A peer session
gets `models_list`, `chat_complete`, `model_request` and `request_status`, and never the folds. Misty offers a fold
only when the question names it. That turn also offers file reads, the model list, and the other fold if it is
attached. Needle is shown at most eight read-only tools from that offer, ranked by shared words, and may run one
when the question is a single lookup. A tool that changes something, and a plan, stay with the chat model. A tool
added later is ranked the same way. The system note says the two do not authorize each other. A question that does not name a fold does not
see those definitions. Classes, not a new policy:

| Tool | Class | Default |
|---|---|---|
| read-only `artex_` and read-only static `rea_` | `read` | auto |
| `artex_` that changes a task, other static `rea_` | `hub` | ask |
| runtime `rea_` (`MM_REA_RUNTIME=1`) | `exec` | deny, so not offered |

`offered` keeps them off the unfocused list. ARTEX is offered when the text mentions ARTEX, scope, or findings. REA is offered for reverse engineering, decompilation, disassembly, firmware, Ghidra, or `evidence_id`. A peer chat sets `no_tools`, so it still gets neither.

One REA child for the hub, created on the first tool list (`OnceLock` in `src/misty/toolbox.rs`). Do not restart it after it dies. MCP still has its own child, one per `model-mistress mcp` process, and that child's evidence ids die with the process.

## The phone

The full app's chat and the router's `/v1/chat/completions` can call the nine `artex_` tools when Misty is on and the phone has the engine URL and token (`android/core/.../fold/ServedFold.kt`, `ModelRuntime.servedChat`). The router does not give that request the file tools. A hub-class call on the router waits for Allow or Refuse on the server screen. Do not add `rea_` tools to either app, and do not store the desktop owner token on the phone.

## Where the code is

| Piece | Path |
|---|---|
| ARTEX HTTP client, gates, tools | `src/artex.rs` |
| MCP attach (`MM_ARTEX=1`, `spawn_blocking` around `dispatch`) | `src/client.rs` |
| CLI `artex`, `mcp --with-rea`, `mcp --with-artex`, `serve --with-rea`, `serve --with-artex` | `src/bin/model-mistress/main.rs` |
| Misty tool list, classes, and `run` | `src/misty/toolbox.rs`, `src/misty/agent.rs` (`focus`, `rea_request`) |
| REA stdio proxy | `src/mcp/rea_proxy.rs` |
| REA session fixture | `src/mcp/testdata/rea_fixture.mjs` |
| Operator docs | `docs/artex-integration.md`, `docs/rea-integration.md`, `docs/rea-proxy-design.md`, `docs/misty/USER_GUIDE.md` |
| Skills | `skills/artex-local-model/SKILL.md`, `skills/rea-reverse-engineering/SKILL.md` |

The preview page that only checks the goal gate is not this repository. It does not post to ARTEX.

## Invariants

- ARTEX is AGPL-3.0. This hub is Apache-2.0. Do not copy ARTEX's source into this tree. The engine keeps its database, recording proxy, and tool sandbox.
- REA stays a Node child. Do not vendor it, and do not install Ghidra, Hopper, JADX, or Kuna from this repo.
- Peer sessions do not get `rea_` or `artex_`.
- `MM_ARTEX_URL` is `http://` only. Redirects are refused. A token or host that cannot go in a header is refused.
- `artex_status` is `GET /api/ready` and `GET /api/stats`. `GET /api/health` answers ok with no token. Do not switch back to it.
- A goal under 80 bytes, or one that names no URL, host, IP, `localhost:port`, or absolute path, is refused before the POST. `[targetless]` is the only opt-out. `target_gate` is always true. `seed_first_intent` is always false. Credentials are refused, not stored.
- After create, the hub reads `GET /api/tasks/{id}/scope`. `scope_empty: true` means call `artex_scope_add`. Creating again makes a second task.
- `artex_scope_add` accepts only `root_domain`, `subdomain`, `ip`, or `cidr`, and it requires a reason.
- `artex_findings` sends `task_id`. The query parameter `task` switches ARTEX onto an unpaged list.
- Profile insert ignores `is_default`. Bind updates the profile named `ModelMistress`, then `POST /api/llm/profiles/active`. `--task` / `task_id` then pins that one profile with `llm_rotate: false`. The response does not contain the key. The key is a peer key, not the owner token. The provider is `openai` at `{hub}/v1`. Ollama mode would drop the bearer token. `openai-responses` calls `/responses`, which this hub does not serve.
- A body over 48,000 bytes is refused whole. Chunked responses are decoded. Gzip is refused.
- `rea_` is static evidence about software the operator may examine. `artex_` is an authorized task. One does not authorize the other. Do not restart a dead REA child to keep old evidence ids. Those ids died with the child.

## Build notes

`Cargo.toml` members are `src`, `cli`, and `desktop-app`. If `desktop-app` is not checked out, cargo will not load the workspace. Check out `src` before testing. The default feature is `cpu-backend`, not `bundled-engine`. `openssl-sys` needs OpenSSL headers.

Do not commit a `Cargo.toml` that drops `cli` or `desktop-app`, and do not commit a `Cargo.lock` that was regenerated from a narrower workspace.

`cargo test -p model-mistress --lib artex::` is the contract test (chunked HTTP, not the binary). `cargo test -p model-mistress --lib client::tests::folded_tools_reach_the_owner_session_and_never_a_peer` is the session test. `cargo test -p model-mistress --lib misty::` covers the agent offer and the class map.
