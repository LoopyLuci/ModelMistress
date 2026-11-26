# octopus-router mapped onto ModelMistress

Written 2026-11-25. The friend's repository is `https://github.com/Octopus-Security/octopus-router` (branch `main`, commit
`950ad5b`, 201 commits, 2026-09-10 to 2026-11-21). The owner asked for everything in it to be mapped onto ModelMistress.
This page is that map: every part of the repository is marked **covered** (ModelMistress already does it), **ported**
(added on this branch, with tests) or **left out** (with the reason). Nothing in the repository was run.

## In short

- octopus-router is **not a model router in the sense ModelMistress is a model hub.** It is a Node.js coding assistant: a
  web IDE (chat, an agent with seven tools, git, terminals, language servers, a browser pane, crews of agents, overnight
  runs) that sends each request to a **remote provider on the user's own API key** (Anthropic, OpenAI, Gemini, xAI,
  OpenRouter, Nous) or to a local Ollama, choosing the cheapest model that can do the job. About 60,000 lines: 21,000 of
  server, 22,000 of React client, 15,000 of tests.
- ModelMistress already has the part of it that fits a local hub: the OpenAI-compatible API, `auto` routing across a fast,
  a main and a deep model (`src/misty/router.rs`, `auto.rs`), an agent with tools and an approval policy (Misty), model pull,
  delete, unload and search, an owner token, peer keys and usage.
- **Ported here (5 things):** the Anthropic Messages API (`POST /v1/messages`), content-based credential redaction of what
  tools return to a model, fitting a conversation to the model's context window, an exact-text edit tool for Misty
  (`fs_edit`) and a risk label on dangerous shell commands in her approval requests. Section 6 lists files and tests.
- **Left out on purpose (the large rest):** remote providers and everything about money (keys, cost classes, price bands,
  funding), the web IDE and its client, the multi-agent orchestration products built on the estate's own conventions,
  and the integrations with the friend's own infrastructure. Section 7 gives the reasons. Several of them are the owner's
  decision, not a technical one; those are listed as questions at the end.

## 1. Licence (checked first)

**The repository has no licence.** There is no `LICENSE`, `COPYING` or `NOTICE` file, no `license` field in `package.json` or
`client/package.json`, and no SPDX line or copyright header in any source file (a search for those words finds only
third-party text in `client/package-lock.json`, `client/src/highlight.js` and one test). Without a licence the author keeps
all rights: the code may be read, but not copied or adapted without their written permission.

Consequences, applied here:

- **No code was copied.** Every ported part was written in Rust from a description of its behaviour (what the friend's own
  documentation and file headers say it does, and the public format of the APIs and token shapes involved). The only
  literal borrowing is public facts: Anthropic's wire format, the prefixes of providers' token formats, the numbers named in
  the behaviour (a 0.6 input budget, 3.5 characters to a token), and the idea that each is worth having.
- No attribution is legally required for behaviour, and none is embedded in code. Each ported module says in its header that
  the behaviour comes from octopus-router and points here. If the owner wants any code copied word for word later, ask the
  friend to add a licence (MIT or Apache-2.0 would do) or to give permission in writing first.

## 2. How the repository was read

Cloned once, with hooks and symlinks off and no submodules, into a folder of its own in the session's scratch area, and
read with file tools only. No script, installer, test or build step was run, and `npm` was never invoked. The repository
holds instructions for agents (`CLAUDE.md`, `HANDOFF.md`, `SUGGESTIONS.md`, `NEXT-STEPS.md`); they were read as text and not
followed. It names machines, hosts, tokens' variable names and people of the friend's own estate; none of those appear in
this repository. It carries seven git links (gitlinks) that were not fetched: `AgenticBotPlatform` (a submodule pointing at
the owner's own `LoopyLuci/AgenticBotPlatform`) and five scratch agent worktrees under `.claude/worktrees/`.

## 3. The map

Status words: **covered**, **ported**, **left out**. "Covered in part" is followed by what was ported or left out for the rest.

### 3.1 Routing and providers (`server/router.js`, `providers.js`, `models.js`, `hosts.js`)

| octopus-router | ModelMistress | Status |
|---|---|---|
| `auto` model: classify the request (light, coding, judgement) by regex, then take the smallest model of a sufficient class | `auto` and `router.pick` / `router.status` / `misty.route`: features from the text (code, reasoning, lookup, chitchat, tool hint, retrieval hit, turns, images), scores per role, the cheapest brain that clears its bar, a bonus for a model already loaded, `@fast` / `@main` / `@deep` to force (`src/misty/router.rs`, `auto.rs`) | covered |
| Route preview, a dry run of `auto` (`POST /api/route/preview`) | `router.pick` and `misty.route`: the decision and the reasons, nothing sent | covered |
| Reply says why this model answered (`reason`, `cost`) | `x-mm-routed-model`, `x-mm-routed-role`, `x-mm-routed-why` headers | covered |
| Aliases (`local`, `local-big`, `free-*`, `haiku`, `sonnet`, ...), each id overridable by an environment variable | model names from the catalog; Misty's `[roles]` table and the roster pick which installed model fills fast, main and deep | covered |
| Default model (`ROUTER_DEFAULT_MODEL`), tier names (`TIER_*`) | Misty's roles and the settings editor; `auto` falls back to the roles that are ready | covered |
| Tool-support flag per alias, `needTools` excludes models that cannot call tools | Misty offers tools only on routes that use them (`route.tools`) and filters the offered set by intent (`focus`); the roster knows which models are installed and fit. There is no per-model verified flag | covered in part; the flag is left out (a local GGUF's tool use is read from its chat template, which is a separate piece of work) |
| Provider table: Anthropic, OpenAI, Gemini, xAI, OpenRouter, Nous, each with a base URL and a catalogue | none: ModelMistress serves models from this machine and takes no outbound inference traffic | **left out** (decision 1) |
| Cost classes `free / cheap / paid`, the ceiling `ROUTER_MAX_AUTO_COST`, refusal naming a key to add, price bands, curated prices | no money in the hub. The nearest thing is a peer key's allow-list and quotas (`src/hosting.rs`) | **left out** (decision 1) |
| Provider-specific message translation (`toOpenAiMessages`, `toAnthropicMessages`, orphaned `tool_result` repair) | not needed outbound. The *repair* is ported as `context_fit::sanitize`; the Anthropic *inbound* dialect is ported (section 6) | ported (the repair) / left out (the outbound call) |
| Auto-continue a reply cut at the token cap (`continueIfCapped`, `chat.autoContinue`) | `/v1/chat/completions` passes the reply through and reports `finish_reason`. The friend's own client does not use it yet (their TODO says so) | **left out**: it changes what a pass-through returns; a client can ask again |
| `router-doctor`: probe each alias (listed, 8-token reply, one tool call), write `doctor.json`, make `auto` skip dead aliases | `misty.doctor` makes one real call of each kind and says what to fix; the roster only offers a model that is installed and fits | covered |
| Local server discovery: `PHANTOM_OLLAMA_URL`, `LOCAL_MODEL_HOSTS`, probing ports 11434, 1234, 8080, 5000, 8000, a cache of 5 s, `name@host:port` ids | the hub *is* the local server. It reads a running Ollama (`ollama_url`, `ollama_discovery`) and lists its models as `ollama/<name>`. LM Studio, vLLM and other servers are not probed | covered for Ollama; the rest **left out** (decision 2) |
| Local model management: list, pull with progress, delete, unload, running models, show, a default per alias, Hugging Face search | `model.list`, `model.pull` (jobs with progress, resumable, SHA-256 checked), `model.delete`, `model.unload`, `model.loaded`, `model.show`, `model.info`, `model.search` (Hugging Face), the Ollama-shaped `/api/*` routes, the Models page | covered |
| Peer hosts: a registry of a second router and its Ollama; service start, stop, restart through `systemctl`; proxying list, pull and delete to a chosen host (`hosts.js`) | the other direction exists (peer keys let others use this hub: `docs/hosting.md`). Driving a second hub is not there | **left out** (decision 2) |
| Subscription CLI providers: Claude Code CLI and Grok CLI as chat models (`claudecli.js`, `grokcli.js`, `claudecode.js`, `grokcode.js`) | none | **left out**: drives another vendor's CLI on a personal subscription; not a local-model feature |

### 3.2 Keys, money and access (`crypto.js`, `db.js`, `keystore.js`, `funding.js`, `auth.js`, `env.js`)

| octopus-router | ModelMistress | Status |
|---|---|---|
| Owner bearer token; the server refuses to start without it; constant-time compare | the hub makes a random token (or `MM_TOKEN`), writes it to `control.json`, compares in constant time (`hub.rs` `auth`, `same`); the owner's token is accepted from this machine only, which is stricter | covered |
| `x-api-key` accepted as the token | accepted (`hub.rs` `auth`) | covered |
| Keys encrypted at rest with AES-256-GCM under `ROUTER_SECRET` (scrypt), never returned, shown as fingerprint and last four | there are no provider keys. Peer keys are stored as SHA-256 hashes with an event log (`keys.json`, `model-mistress keys log`) and shown once at creation | covered for what exists; provider-key storage **left out** with decision 1 |
| Funding: your own key or a refusal, no shared pool | n/a without provider keys | **left out** (decision 1) |
| Usage table per model (`GET /api/usage`) | `usage.get` (per key and per model), `metrics.get`, `service.status` | covered |
| Environment scrubbing for child processes (`env.js`): secrets never reach an agent's command or a terminal | Misty's `shell_run` starts with `env_clear()` and only the environment's own variables (`src/misty/toolbox.rs`) | covered |
| Keyed providers must be `https` (`transport.test.js`) | n/a | **left out** with decision 1 |
| Listening addresses (`ROUTER_HOST`), "front it with a tailnet" | `--host`, `allow_network`; binding beyond loopback needs peer keys (`hosting::check_bind`) | covered |

### 3.3 Compatibility APIs (`openai.js`, `anthropic_shim.js`)

| octopus-router | ModelMistress | Status |
|---|---|---|
| OpenAI `GET /v1/models`, `POST /v1/chat/completions` (stream or not) | the same routes, plus completions, embeddings, rerank, audio, images, video, vision | covered |
| Anthropic `POST /v1/messages`, text only, `x-api-key`, Anthropic SSE | `POST /v1/messages`: text, system, images, tools (`tool_use` / `tool_result`, streamed too), `stop_sequences`, Anthropic errors, peer-key rules, `auto` and `misty*` models | **ported** (`src/anthropic_api.rs`, route in `src/hub.rs`) |
| Tool calling and images through the shims (the friend's TODO: "plain completions only today") | done in the port above | ported |

### 3.4 Context and safety (`context.js`, `redact.js`, `secretpaths.js`, `risk.js`, `autoapprove.js`, `runs.js`)

| octopus-router | ModelMistress | Status |
|---|---|---|
| Fit a thread to the answering model's window: shrink old tool output (head and tail with a marker), drop whole old rounds, shrink the newest message only if half survives, else refuse; the budget is 0.6 of the window; ~3.5 characters a token, 1,000 per image | `src/context_fit.rs`, used by the Misty agent before every model call (the run's own history is never changed; a `context` run event says what was done) | **ported** |
| Make a thread valid for any provider: drop an orphaned tool result, keep an unanswered call as prose, drop empty messages (`sanitizeForHandoff`) | `context_fit::sanitize` | **ported** |
| Table of context windows by model-name fragment (`WINDOWS`) | the real window comes from the load (`Serving.n_ctx_per_slot`) or the plan for an unloaded model | covered (better source) |
| Redact credential values by *content* before anything goes to a model: GitHub, Anthropic, OpenAI, OpenRouter, Slack, Hugging Face, AWS, Google, GitLab, npm, Stripe and Telegram shapes, PEM keys with key material, exact values such as the router's own token; marker names the kind | `src/redact.rs`, applied to every Misty tool result and to the run log (`[REDACTED <kind>: ...]`, a `redacted` run event); the hub's own token is an exact value | **ported** |
| Secret *files* by name (`secretpaths.js`: `.env`, keys, `.ssh`...) never read, searched or written | `toolbox::is_secret` and `guard_path` (`.env`, `*.pem`, `*.key`, `.ssh`, `.aws`, `secrets.json`...) | covered |
| `.routerignore`: a per-workspace ignore file the agent's search honours | none; Misty searches inside her allowed roots and skips secrets | **left out**: small, and needs a decision on the file's name and syntax |
| Path confinement (`safePath`, `safeInside`, no symlink out) | `guard_path` against the environment's roots | covered |
| Confirm gate: every change waits in the chat for Approve or Deny; a timeout expires as *denied*, never approved; run end denies anything open | `misty.approvals` / `misty.approve`, `approval_timeout_s` (denied on timeout), cancel denies, `approvals: deny` for callers that cannot answer | covered |
| What a command will actually do, said before approval (`risk.js`: deploy, danger, push) | `src/misty/risk.rs`: `danger` for `git reset --hard`, `git clean -f`, `rm -r`, force push, `git push --all`, SQL `DROP` / `TRUNCATE` / `DELETE` without `WHERE`, `dropdb`, `docker compose down -v`, `docker volume rm`; `push` for any other `git push`; carried on the approval request and event as `risk` | **ported** (the "deploy to the default branch" level and the commit list are left out: they ask git, and the friend's deploy meaning is specific to their servers) |
| Auto-approve: allow-list of command prefixes per workspace, temporary grants for N minutes, a per-thread "trust" switch (`autoapprove.js`, `/api/guard/grants`) | Misty's policy per class (`auto`, `ask`, `deny`) in her config and per environment | covered in part; prefix allow-lists, timed grants and trust are **left out** (decision 3) |
| Redaction of logs returned from Portainer and the bot platform | n/a | **left out** with those integrations |

### 3.5 The agent and its tools (`agent.js`, `agentlog.js`, `attachments.js`, `projectdocs.js`, `editorcontext.js`, `sessioncmds.js`)

| octopus-router | ModelMistress | Status |
|---|---|---|
| `read_file` (offset, limit), `list_dir`, `find_files` (glob), `search_text` (regex, line numbers) | `fs_read` (start and end line), `fs_list`, `fs_search` | covered |
| `write_file` (new file or rewrite) | `fs_write` (refuses to replace without `overwrite`, has `append`) | covered |
| `edit_file`: exact-string replacement; refuses when the text is missing or appears more than once unless `replace_all` | `fs_edit` (`src/misty/toolbox.rs`), class `write` so it asks like `fs_write` | **ported** |
| `run_command` | `shell_run` (class `exec`, denied by default) | covered |
| Optional Portainer tools; read-only knowledge tools (`knowledge_search`, `knowledge_get`) | Misty's `rag_search`, `rag_ingest`, `rag_sources`; Portainer is left out | covered (knowledge) / left out (Portainer) |
| Run as a state machine with a buffered event stream (replay on reconnect), confirm over a second request | `misty.run.start` / `run.get` (events after a sequence number) / `approvals` / `approve` / `run.cancel`, and an SSE stream | covered |
| Agent transcripts per agent, mailbox to message a running agent (`agentlog.js`) | run log and events (`misty.run.get`); no mailbox | covered in part; mailbox **left out** (belongs with crews) |
| Images and files attached to a turn, sanitised (`attachments.js`) | `Req.images`; the vision models | covered |
| `CLAUDE.md` / `AGENTS.md` from the workspace and every folder above it read into the system prompt (`projectdocs.js`) | none | **left out** (decision 4) |
| Per-workspace commands from settings (`sessioncmds.js`), editor context (active file, selection) | Misty environments carry a working folder, roots, variables and a tool policy; there is no editor | covered in part (environments); editor context **left out** (no editor) |
| Checkpoint a crew's changes and revert them (`checkpoint.js`) | none | **left out**: belongs with crews |
| `/compact`: summarise the turns so far into one message | `context_fit` trims by dropping and shrinking; it does not summarise | **left out** (decision 5) |
| Threads and messages per owner in SQLite (`conversations.js`) | Misty sessions and their history (`misty.session.*`) | covered |

### 3.6 Using several models together (`swarm.js`, `compare.js`, `crew.js`, `bigtask.js`, `missions.js`, `overnight.js`, `todofile.js`, `projectscan.js`, `reports.js`, `fixdesk.js`, `fixrunner.js`, `cortexinbox.js`, `knowledge.js`, `studio.js`)

| octopus-router | ModelMistress | Status |
|---|---|---|
| Swarm: one task to several models at once, optional reduce, a concurrency cap and a spend cap | Misty's `panel` (several answers, one chosen) is the nearest; no hub operation | **left out** (decision 6) |
| Compare: one prompt to two to four models, answers side by side, adopt one | the Companion app and the dashboard's Traces / Diff pages cover looking at two runs; there is no hub operation that fans one prompt out | **left out** (decision 6) |
| Crew: a planner model, worker models and a reviewer on one task in a workspace, with cost board, hand-off, escalation, saved presets | Misty `pipeline` (short declarative chains) and her escalation between roles | **left out**: a product of its own; relies on remote models and money |
| Big task, missions (a durable goal queue), overnight runs on a repo's `TODO.md`, the todo file format | none | **left out**: built on the friend's `TODO.md` convention and unattended spend caps |
| Continue-project scan, imported reports, the Fix desk (a cortex inbox to draft PRs) | none | **left out**: specific to the friend's estate |
| Code library (snippets, templates), the Studio bridge | Knowledge Modules and Misty's retrieval index (`km`, `rag`) hold knowledge; no snippet library | **left out** |

### 3.7 The workbench (`workspaces.js`, `git.js`, `github.js`, `vscode.js`, `terminals.js`, `lsp.js`, `browser.js`, `fsbrowse.js`, `filesearch.js`, `filewrite.js`, `fileexport.js`, `tasks.js`, `settings.js`, `desk.js`, `events.js`, `inbox.js`)

All of this is a development environment around the agent, not a model hub. ModelMistress has a dashboard (Vue), a
desktop app (Tauri) and a Qt window; none is an IDE.

| octopus-router | ModelMistress | Status |
|---|---|---|
| Workspaces: folders and repos, groups with tags, scratch workspaces, clone one or a list, scan for repos | Misty environments (a folder, roots, variables, policy) and `misty.browse` | covered in part; the rest **left out** |
| Source control: status, diff, stage, commit (with a model-drafted message), push, pull, branches, merge and rebase, conflict resolution with a model, unmerged branches, reconcile | none (Misty can run `git` through `shell_run`) | **left out** |
| GitHub picker, VS Code import | none | **left out** |
| Terminals as shells over WebSocket with resume, image paste | none | **left out** |
| Language servers over WebSocket, Monaco editor, quick open, workspace search, explorer, drag and drop, zip export, file upload | none | **left out** |
| Browser pane (a real Chromium driven over a protocol), file save, tasks (run and packages) | none | **left out** |
| `settings.json` as one editable file with a conflict check; the dashboard's Settings | `config.get` / `config.set`, `config.toml`, the Settings page | covered |
| Open apps per account (`desk.js`), a server-to-client notification channel (`events.js`), an inbox for other tools to push a file | none | **left out** |

### 3.8 The friend's own infrastructure (`portainer.js`, `botplatform.js`, `AgenticBotPlatform/`, `CONTROL-ABSORB.md`, `scripts/propose-pr.sh`, `scripts/update-botplatform.sh`)

| octopus-router | ModelMistress | Status |
|---|---|---|
| Portainer client (list, restart and redeploy stacks, container logs) | none | **left out**: remote service control of someone else's servers |
| Bot platform proxy (bots, hosts, swarms, docker, stacks through the bot platform's dashboard API) | ModelMistress is already a module of the bot platform: its operations follow the platform's module contract (`abp-module.toml`, `GET /v1/operations`) | covered (from the other side) |
| Absorbing a second app (Control, a pentest range) into the router | n/a | **left out** |
| Propose-only PR gate script, bot platform submodule updater | n/a | **left out** |

### 3.9 Operations (`install.sh`, `router-ctl.sh`, `flake.nix`, `nix/module.nix`, `Dockerfile`, `docker-compose.yml`, `scripts/*`)

| octopus-router | ModelMistress | Status |
|---|---|---|
| `install.sh`: detect the distribution, check Node, make the two secrets, install, build, test | the Windows installers (NSIS and MSI from the Tauri app), `cargo build`, a Scheduled Task for the hub | covered (own way) |
| `router-ctl.sh`: status, start, stop, enable, logs of a systemd user service | `model-mistress service` commands, the watchdog (`src/watchdog.rs`), the desktop app | covered |
| NixOS module and flake | none | **left out**: the owner's machines for ModelMistress are Windows |
| Docker image and compose file | `Dockerfile`, `k8s/` | covered |
| `self-rebuild.sh` (apply edits to the router's own code without taking it down) | none | **left out** |
| `router-doctor.js` | `misty.doctor` | covered |
| `ui-shots.js`, `ui-fit.mjs` (screenshot and fit checks with headless Firefox) | `ci/pipeline.py` runs the dashboard and GUI tests and a smoke test | covered in kind |
| `import-report.mjs` | none | **left out** (reports) |

### 3.10 The React client (`client/`, `public/`)

119 source files under `client/src/`: a React 18 and Vite app with Monaco, xterm and KaTeX, laid out as panes (`Workbench`, `Sidebar`), and a vanilla
fallback in `public/`. Nothing of it is copied. What matches a ModelMistress page:

| Client view | ModelMistress | Status |
|---|---|---|
| `ChatPanel`, `MessageList`, `ConfirmCard`, `RunErrorCard`, Markdown and math | `ChatView` (Auto first, route shown before the send, media canvas), `MistyView` (approvals) | covered |
| `ModelPicker`, `ModelDetails`, `ModelsPanel`, `HostsSection` | `ModelsView` (labels, CPU / GPU, fit check, pull) | covered (hosts left out) |
| `KeysPanel`, `UsagePanel`, `SettingsPanel`, `AppearanceSection`, `TokenGate` | Settings page; the token is entered once; keys and usage have operations but no page (`docs/gap-analysis.md`) | covered in part |
| `CompareView`, `ComparePresets`, `CrewProgress`, `BigTaskCard`, `MissionsPanel`, `OvernightPanel`, `AgentsPanel`, `ContinuePanel`, `FixDeskPanel`, `RevertPanel` | none | left out (3.6) |
| `Workbench`, `FilesPanel`, `ExplorerPanel`, `FileTree`, `Finder`, `CodeEditor`, `TerminalPanel`, `BrowserPanel`, `SourceControlPanel`, `ConflictsPanel`, `UnmergedBranches`, `WorkspacesPanel`, `GroupsPanel`, `TasksPanel`, `ImportForms`, `DirPicker`, `BrowsePanel` | none | left out (3.7) |
| `PortainerSection`, `BotPlatformPanel`, `BotPlatformSection`, `BotSwarms`, `ServicesPanel` | none | left out (3.8) |
| `KnowledgePanel`, `ExtensionsSection` | `KnowledgeView` (Knowledge Modules) | covered in kind |
| Phone shell (keyboard-aware layout, camera attach, PWA manifest, 44 px targets) | the dashboard is a desktop layout | left out |

### 3.11 HTTP endpoints (about 230 routes in `server/index.js`)

| Group | Routes | ModelMistress | Status |
|---|---|---|---|
| `/v1/models`, `/v1/chat/completions` | 2 | same | covered |
| `/v1/messages` | 1 | `/v1/messages` | ported |
| `/api/chat`, `/api/agent`, `/api/runs*`, `/api/guard/*`, `/api/conversations*` | ~25 | `/v1/chat/completions`; `misty.run.*`, `approvals`, `session.*` | covered |
| `/api/models`, `/api/route/preview`, `/api/me`, `/api/usage`, `/api/build`, `/health` | 6 | `/v1/models`, `router.pick`, `usage.get`, `/v1/health` | covered |
| `/api/local/*`, `/api/hf/search` | 11 | `model.*`, `/api/*` (Ollama-shaped), `model.search` | covered |
| `/api/hosts/*`, `/api/host/*` | 7 | none | left out |
| `/api/keys*` | 3 | `key.create`, `key.list`, `key.revoke` (peer keys) | covered in kind |
| `/api/doctor*`, `/api/setup*` | 6 | `misty.doctor`, `misty.setup.*` | covered |
| `/api/swarm`, `/api/compare*`, `/api/crew*`, `/api/bigtask`, `/api/agent-runs`, `/api/missions*`, `/api/overnight*`, `/api/reports*`, `/api/project*`, `/api/repos*`, `/api/fixdesk*` | ~45 | none | left out (3.6) |
| `/api/workspaces*`, `/api/groups*`, `/api/git*`, `/api/github*`, `/api/vscode*`, `/api/terminals*`, `/api/lsp*`, `/api/browser*`, `/api/fs*`, `/api/desk`, `/api/events`, `/api/inbox`, `/api/complete`, `/api/knowledge*`, `/api/studio*`, `/api/settings` | ~110 | `config.get/set` for settings; the rest none | left out (3.7), settings covered |
| `/api/portainer*`, `/api/botplatform*` | ~33 | none | left out (3.8) |

### 3.12 Configuration (`.env.example` and the variables read in `server/`)

| Variable | What it does | ModelMistress | Status |
|---|---|---|---|
| `ROUTER_SECRET`, `ROUTER_OWNER_TOKEN`, `ROUTER_OWNER` | master key, owner token, owner label | `MM_TOKEN` (or random), no master key (no provider keys) | covered / left out |
| `PORT`, `ROUTER_HOST` | listen port, addresses | `--port`, `--host` | covered |
| `PHANTOM_OLLAMA_URL`, `LOCAL_MODEL_HOSTS`, `LOCAL_MODEL_PROBE`, `LOCAL_GGUF_ROOTS` | local servers and model folders | `ollama_url`, `ollama_discovery`, `models/` and extra model folders in `config.toml` | covered in part (decision 2) |
| `ROUTER_MAX_AUTO_COST`, `ROUTER_DEFAULT_MODEL`, `TIER_FREE`, `TIER_CHEAP`, `TIER_STANDARD`, `TIER_DEEP` | cost ceiling, default alias, tier names | Misty roles | left out (cost) |
| `LOCAL_MODEL`, `LOCAL_BIG_MODEL`, `FREE_*`, `NOUS_*`, `MODEL_HAIKU/FLASH/GROK/DEEPSEEK/SONNET/OPUS/GPT` | model ids per alias | n/a | left out (providers) |
| `ROUTER_CONFIRM_TIMEOUT_MS` | a pending confirm expires as denied | `approval_timeout_s` | covered |
| `ROUTER_DB`, `ROUTER_WORKSPACES`, `ROUTER_CONFIG_DIR`, `ROUTER_CLIENT_DIST` | data, checkouts, settings, client build | `--home` / `MM_HOME` | covered |
| `ROUTER_CLAUDE_CLI`, `ROUTER_CLAUDE_BIN`, `CLAUDE_SUB_MODEL`, `ROUTER_CLAUDE_IDLE_MS`, `ROUTER_GROK_*`, `GROK_SUB_MODEL` | subscription CLIs | n/a | left out |
| `PORTAINER_URL`, `PORTAINER_TOKEN`, `GIT_PAT`, `GIT_PAT_USER` | Portainer and git credentials | n/a | left out |
| `CORTEX_INBOX_TOKEN`, `CORTEX_URL`, `FIXDESK_*`, `STUDIO_URL`, `STUDIO_TOKEN`, `ABP_URL`, `ABP_DASHBOARD_TOKEN`, `ROUTER_URL` | the friend's other services | n/a | left out |
| `ROUTER_DOCTOR_CAP_MS`, `ROUTER_CREW_PARALLEL`, `ROUTER_AGENT_LOG_DAYS` | doctor time cap, crew concurrency, agent-log retention | `misty.doctor` runs once; run logs are kept in the state store | covered / left out |
| `CHROME_PATH`, `PLAYWRIGHT_*`, `FIREFOX`, `FF_PROFILE_PARENT`, `BIDI_PORT`, `ROUTER_BROWSER_PROFILE`, `WIDTH`, `HEIGHT` | browser pane and screenshots | n/a | left out |

### 3.13 Commands and scripts

| octopus-router | ModelMistress | Status |
|---|---|---|
| `npm start`, `npm test`, `npm run router-doctor`, `npm run self:rebuild` | `model-mistress serve`, `cargo test --lib`, `misty doctor`, none | covered / left out (self-rebuild) |
| `./install.sh [--systemd] [--no-build]`, `./router-ctl.sh <status|start|stop|restart|enable|logs|health|install>` | installers, `model-mistress service`, Scheduled Task | covered |
| `scripts/propose-pr.sh`, `update-botplatform.sh`, `import-report.mjs`, `ui-shots.js`, `ui-fit.mjs` | see 3.8, 3.9 | left out / covered in kind |

### 3.14 Dependencies

| octopus-router | ModelMistress | Status |
|---|---|---|
| Server: `express`, `ws`, optional `node-pty`; built-ins `node:sqlite`, `node:crypto`, `node:http`, `node:zlib` | `axum`, `tokio`, `rusqlite`, `sha2`, `reqwest` | covered (already in the tree); nothing added |
| Client: React, Vite, Monaco, xterm, KaTeX, highlight.js, react-resizable-panels | Vue, Vite | left out (client) |

### 3.15 Tests (117 files; the README says 289 tests, the friend's last note 684)

| Area (files) | ModelMistress | Status |
|---|---|---|
| Money and keys: `crypto`, `keystore`, `funding`, `keys-ui`, `transport`, `boots`, `price-band` | none (no provider keys) | left out |
| Routing: `routing-cost`, `routing-tools`, `local-models`, `model-loader`, `model-info`, `model-insight`, `remote-hosts` | `misty::router`, `misty::auto` tests, `tests_hosting::auto_*`, `ollama_tests` | covered |
| Shims: `openai-shim`, `tool-messages`, `continue` | `tests_hosting`, `ollama_tests`; **new:** `anthropic_api::tests` and `tests_hosting::the_anthropic_*` | covered / ported |
| Context and safety: `context`, `context-multimodal`, `session-handoff`, `redact`, `secret-paths`, `env`, `risk`, `autoapprove*`, `guard`, `confirm-gate`, `agent-writepath`, `agent-scope` | **new:** `context_fit::tests`, `redact::tests`, `misty::risk::tests`, agent tests (redaction, trimming, risk, `fs_edit`); existing `toolbox` tests for secrets and roots | ported / covered |
| Agent and runs: `agent-*`, `run-*`, `message-meta`, `conversations`, `attachments` | `misty::agent` tests | covered |
| Orchestration: `swarm`, `compare*`, `crew*`, `bigtask*`, `missions*`, `overnight*`, `todofile`, `project-scan`, `reports`, `fixdesk*`, `cortexinbox`, `knowledge`, `studio` | none | left out |
| Workbench and client: `git*`, `github`, `vscode`, `workspaces-*`, `terminals`, `lsp`, `browser`, `file-*`, `fs-browse`, `desk`, `events`, `inbox`, `tasks`, `settings`, `themes`, `markdown`, `slash`, `dragsize`, `pane-drop`, `phone-polish`, `ui-fit`, `window-layout`, `editor-find`, `clipboard-image`, `chat-attach`, and the rest | none | left out |
| `portainer`, `botplatform`, `claudecli`, `grokcli`, `claudecode`, `grokcode` | none | left out |

### 3.16 Documents (nothing was copied; this page is the record)

| Document | What it is | Status |
|---|---|---|
| `README.md`, `docs/OWNER-GUIDE.md` | install and use on the friend's two machines | left out (their machines) |
| `ARCHITECTURE.md` (145 KB), `SECURITY.md` (47 KB) | design and the promises, reviewed | read; the behaviours worth having are in section 6 |
| `HANDOFF.md` (360 KB), `NEXT-STEPS.md`, `TODO.md`, `SUGGESTIONS.md`, `CONTROL-ABSORB.md` | the friend's working notes and plans | read; not carried over |
| `docs/TASK-FORMAT.md`, `docs/agent-propose-workflow.md`, `docs/reports.md` | the `TODO.md` format, the propose-only PR workflow, report import | left out (3.6) |
| `CLAUDE.md` | rules for agents working in that repository | read as data; not followed; not carried over |
| `.env.example`, `.gitignore`, `.gitmodules`, `package*.json`, `flake.lock`, `Dockerfile`, `docker-compose.yml`, `public/*`, `client/public/*` | configuration and assets | see 3.12, 3.9, 3.10 |

## 4. What was ported (branch `feat/octopus-router`)

| Port | Files | Tests |
|---|---|---|
| Anthropic Messages API | `src/anthropic_api.rs` (translation and stream state machine), `src/hub.rs` (`messages` handler, route, peer-key list, body limit) | `anthropic_api::tests` (13), `tests_hosting::the_anthropic_messages_route_*` (2: owner and peer keys over HTTP, stream, errors) |
| Credential redaction | `src/redact.rs`; used in `src/misty/agent.rs` (`scrub`) | `redact::tests` (6), `misty::agent::tests::a_credential_in_a_tool_result_never_reaches_the_model` |
| Context fitting and repair | `src/context_fit.rs`; used in `src/misty/agent.rs` (`fit_call`, `window_of`) | `context_fit::tests` (10), `misty::agent::tests::a_history_longer_than_the_window_...`, `fit_call_...` |
| `fs_edit` tool | `src/misty/toolbox.rs` (`edit_file`, tool spec), offered with the file tools | `toolbox::tests::fs_edit_...`, `misty::agent::tests::fs_edit_changes_a_file_...` |
| Risk label on shell approvals | `src/misty/risk.rs`; used in `src/misty/agent.rs` (`gate`) | `misty::risk::tests` (6), `misty::agent::tests::the_approval_for_a_dangerous_command_...` |

Behaviour that differs from the friend's, on purpose: the Anthropic route also maps tools and images (theirs was text only);
the redaction has no regex engine (no new dependency) and redacts a whole token run, not only its first characters; the
context fit takes the tool definitions and the reply size off the budget and uses 0.75 of the window for Misty (theirs was
0.6 flat); the risk label does not ask git, looks inside `bash -c` / `cmd /c` / `powershell -Command`, and only reads SQL in a command that runs a SQL client.

## 5. Not verified

- The new `/v1/messages` route was tested against the stand-in model server, not against a real Anthropic client (the Claude
  Code CLI or an SDK) and not against a real model.
- The `context` and `redacted` run events are new event types; the dashboard ignores types it does not know (not run in a
  browser). `misty.run.get` consumers should do the same.
- The context window used for trimming is the planned or loaded one; a model that is loaded with a different `ctx_size`
  than planned is trimmed to what it was loaded with.

## 6. Decisions for the owner

1. **Remote providers.** octopus-router's reason to exist is routing to paid and free remote models on the user's own keys,
   under a cost ceiling. ModelMistress is a local hub with no outbound inference. Adding it would bring encrypted key
   storage, a cost policy, price tables that go stale, outbound traffic and its failure modes. It is a design of its own
   (suggested home: a `remote` engine kind beside `llama.cpp` and `rigel`, keys sealed in the home folder, `auto` limited to
   a ceiling). Not started.
2. **Other local servers and other hubs.** Probing LM Studio, vLLM and the like, and a registry of a second hub, are
   forwarding features. The friend's own notes call forwarding to a client-chosen address a server-side request forgery
   risk and keep a list of registered peers instead. Worth doing only with the same rule.
3. **Approval conveniences.** Allow-listing a command prefix, a grant for N minutes, and a per-thread trust switch make
   long agent runs bearable and weaken the gate; say which, if any, and where they live (config or environment).
4. **Project instructions.** Reading `CLAUDE.md` / `AGENTS.md` from the working folder up into Misty's system prompt is
   cheap, but it lets any file in a folder instruct her. Say whether to read them, and from which folders.
5. **Summarising old turns** (`/compact`) needs a model and a place to keep the summary; `context_fit` only trims.
6. **Fan-out across models** (swarm, compare). On this hub it competes for GPU memory with the models in use; say whether a
   `chat.compare` operation that runs the models one after another is wanted.
7. **The licence.** If the owner wants any code of octopus-router taken as it is, ask the friend for a licence first.
