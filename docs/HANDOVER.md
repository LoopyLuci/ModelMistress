# Handover: hardware-aware model loading (work in progress)

For the next agent. Written while the work was under way, in case the session ended before it was done. Read this, then
`docs/serving.md` ("Where a model runs") and `docs/STATUS.md`. Nothing here is committed: the working tree holds it.
Machine-specific facts (paths, process ids, the owner's drives) are kept out of this public file; they are in the
agent memory of the project (`project_hardware_loading.md`).

## What the owner asked for (2026-11-23, in their words, shortened)

1. "Model loading feels broken": fix it.
2. Proper CPU and GPU labelling on models.
3. Proper, optimised CPU/GPU model loading; optimal use of the hardware and software.
4. Misty routes and loads models properly and optimally too.
5. Use a CPU model and a GPU model at the same time, together, for speed, while keeping accuracy and adding robustness.
6. **A hard rule (mid-session): the GPU keeps 2 GB unused for the system; the most models may use of the 24 GB card is
   22 GB.** Implemented as `vram_reserve_mib` (default 2048).
7. **"Use the new AirLLM integration to reduce the model sizes loaded, for any and all models in ModelMistress and
   Misty."** There is no AirLLM integration, and the plan (`docs/airllm-integration-plan.md`) recommends against an
   AirLLM engine. On 2026-11-24 the owner said yes to the Phase 0 download; a partial spike ran (T3 and T4 pass, AirLLM
   was 38 times slower than the whole model): see `docs/airllm-spike-results.md` and item 7 below. Nothing in the hub or
   the Forge changed.
8. Keep this handover, a TODO and a plan up to date for the next agent (this file).

Standing rules from the owner: do not commit, push, build the installer or release unless asked; temp files only in the
session scratchpad or the `<drive>:\ClaudeCodeTemp\<project>` folder; no new folders elsewhere without asking; clean up
what you start (processes, folders); never change global git config (use `git -c safe.directory=...` per command); do
not touch the owner's running hub (use a scratch hub with its own `--home` and port); no downloads or installs without
the owner saying yes to the exact file.

## What was found (measured, 2026-11-23, Windows 10, RX 7900 XTX 24 GB, Vulkan, 64 GB RAM)

- **A GPU load is charged against the Windows commit limit.** Loading an 11.8 GB model on the GPU took 13.9 GB off the
  commit headroom (1.2 times its size). With 81 of 106 GB committed by the owner's programs, a 20 GB model needs more
  headroom than is left at some moments, and the driver then says `ErrorOutOfDeviceMemory` with 23 GB of VRAM free.
  That is why the same 20 GB load failed at 09:50 and 10:01 and worked at 10:24. The old retry ("keep 2 GB more
  free") changed nothing and the CPU fallback was skipped because only 12 GB of RAM was free.
- `llama-server --list-devices` free memory is optimistic; `--fit-target N` really is the lever: 6000 held a 27B load to
  17.4 GB, 3000 to 19.0 GB (free minus target, to within 20 MiB).
- The models live on a 7200 rpm hard drive: the 20 GB file takes 1 to 2.5 minutes to load, cold. That is most of the
  "loading is slow" feeling. Nothing in the hub tells the user it is reading a disk.
- Misty's brains are ternary Bonsai files served by the **CPU-only** PrismML build (`win-cpu-x64.zip`), so the GPU is
  idle during Misty chats. PrismML also publishes `llama-prism-b12128-d7b2896-bin-win-vulkan-x64.zip` (27 MB) and a
  HIP build (344 MB) in the same release. Not downloaded: needs the owner's yes. Whether the ternary kernels exist on
  Vulkan is unknown.
- `model.list` has no hardware information at all; four different Bonsai quantisations share one display name.
- Misty's roster (`src/misty/roster.rs`) decides by free RAM only; it knows nothing about the GPU or the commit.
- Two hubs run on the owner's machine (the desktop app's own and the Scheduled Task's), the first an older build.

## What is done (uncommitted: modified files and `src/machine.rs`, `docs/HANDOVER.md` are new)

- `src/serving.rs`: `GpuLimit` (largest load that worked, smallest that failed, failure believed for 24 h),
  `fit_target_for`, `asked_of_card`, `plannable_free_mib` (free memory held to total minus the reserve minus what the
  other models hold; the margin is added back, it is estimate slack). Tests in the same file.
- `src/machine.rs` (new): `commit_headroom_mib()` (Windows `GlobalMemoryStatusEx`), `physical_cores()`,
  `commit_for_gpu_load_mib` (x1.2), `gpu_budget_from_commit_mib`, `COMMIT_MARGIN_MIB` (3072). Needs the windows-sys
  feature `Win32_System_SystemInformation`, added to `src/Cargo.toml`.
- `src/engine.rs`:
  - setting `vram_reserve_mib` (default 2048); `limits` (persisted in `<home>/gpu_limits.json`, keyed by device and
    server program); `Try::Held {target, budget}`; `Ground`.
  - `held_first_try`: the first start is already held to the smallest of the reserve cap, the commit budget and the
    learned limit, with the rest of the model in RAM (`retry_gpu` ignores the learned one).
  - `split_after_oom`: after an out-of-memory failure, up to 3 splits, each held an eighth lower, before the CPU; the
    split must fit the free RAM. Without estimate or device list, the old fixed "+2 GiB" step is kept.
  - `plannable_free` is used by `plan_for`, `placement_for` and the refusal messages; `model.plan` therefore honours the
    reserve and the commit.
  - the final out-of-memory error names the commit when it explains it (`commit_hint`).
  - test hooks: `fake_devices`, `fake_commit` (cfg(test)).
- Tests added: `serving::tests::*` (limit, fit target, reserve), `machine::tests::*`, `engine::tests::` the reserve,
  the split ladder and the kept limit, `a_load_that_worked_is_remembered...`, the commit test. The old ladder tests were
  updated for the new `after_failure` signature and one device's `total_mib` (48,000) in
  `a_load_that_does_not_fit_is_planned_not_spilled`.
- **Labels (plan step 2, done in code):** `ModelEntry::quant()`/`label()` (`src/catalog.rs`), `Engine::hardware_json`
  (`src/engine.rs`), a 20 s device cache (`gpu_devices_recent`), the `hardware` block in `model.list` and `/v1/models`,
  chips in `frontend/src/views/ModelsView.vue` (type in `frontend/src/chat/models.ts`) and in `model-mistress models`.
  The frontend was edited but `npm run check` has not been run.
- **`model.plan` (step 1, done in code):** a `memory` block (`Engine::memory_json`).
- **Misty (step 5, first half):** `roster::Engines.gpu_room_bytes` (from `Engine::gpu_room_mib`, which does not shrink
  when a model is loaded), `roster::device_for`, `Resolution.device`, `fits` counts the card, `misty.status` roster
  entries carry `hardware`, and the embedder and reranker are kept on the CPU through `Engine::set_cpu_hints` (applied in
  `resolve_serving` only when neither the request nor the model's profile sets `gpu_layers`). Done later, 2026-11-30 (plan item 5): the router preferring loaded models, device-aware fallbacks, and the fast role on the CPU while a big model holds the card.
- Docs: `docs/serving.md` (reserve, commit, split ladder, `gpu_limits.json`, hardware labels) and `CHANGELOG.md`
  (Unreleased). Not done: `docs/STATUS.md`, `docs/misty/` pages, the dashboard has no field for `vram_reserve_mib`
  (neither has it one for `vram_margin_mib`: both are `config.toml` only).
- Real hardware: the new build loaded the 27B Q5_K_XL (20.2 GB) twice on the GPU (8k context 2 slots: 19.1 GB held;
  32k context, 1 slot: 20.5 GB held) and `--fit-target` was checked as a lever. The retry ladder itself has **not**
  been seen to run on the real card, because the failures did not recur (the commit headroom was 25 GB at the time).

## Inkling-2-Mini and Qwen3.8-27B BF16 (2026-11-25)

Tried through a scratch hub on the RX 7900 XTX (23280 MiB usable VRAM, about 17 GB free RAM):

- `Inkling-2-Mini-UD-Q8_K_XL.gguf` (22.9 GB, root of unsloth/Inkling-2-Mini-GGUF): did not load with the pinned llama.cpp (`unknown model architecture: 'inkling2_loop'`). `engines/llama.cpp` is now the upstream tag **b12726** (was 7fee17846), which has Inkling 2 (text + vision, the `inkling2_loop` graph); `engines/patches/mm-routing.patch` was re-based onto it (a 3-way apply, the same changed lines). Built with `bundled-engine` it loads and answers. On the GPU the first start **crashed llama-server with 0xC0000409** (Vulkan cooperative-matrix kernels, as with MOSS in sd-cli), and the hub used to send such a model to the CPU for good (measured: 3.0 tokens/s). Now `load_with_fallback` tries the GPU once more with `GGML_VK_DISABLE_COOPMAT=1` and `GGML_VK_DISABLE_COOPMAT2=1` before the CPU, and remembers it (`placements.json`, `safe_kernels: true`; `retry_gpu: true` tries the kernels again). Result: `--fit on` split, **38.2 tokens/s** generation, 13.1 tokens/s prompt (400-token reply). Not re-tested with the larger models or other backends after the llama.cpp bump: run the model tests you care about before a release.
- `Qwen3.8-27B-BF16` (two parts, 54.7 GB, saved in `C:/AIModels/Qwen3.8-27B-BF16`): the hub refuses it with `insufficient_memory`: 23 GB VRAM plus about 27 GB RAM would be needed. Not run from disk (`allow_paged_load` plus a paged profile and `model.load`), because a dense 55 GB model would be far too slow to tell us anything. A Q4/Q5/Q6 quant would fit and has not been downloaded.
- Replaced the BF16 with `Huihui-Qwen3.8-27B-abliterated-UD-Q8_K_XL.gguf` (31.5 GB, huihui-ai/Huihui-Qwen3.8-27B-abliterated-GGUF, in `C:/AIModels/Huihui-Qwen3.8-27B-abliterated-UD-Q8_K_XL`; the BF16 files were deleted at the owner's say-so). It **loads and answers** through the hub with the bundled llama-server: the hub started it with `--fit on --fit-target 901 -c 8192 -np 2` (card plus RAM split). Measured: first load plus a 40-token reply 130 s; generation 3.6 tokens/s, prompt 17.5 tokens/s (199-token reply). It thinks before it answers (`reasoning_content`) unless `enable_thinking` is false.
- The `/v1/videos/generations` request with LTX hit the hub's 6 h limit because the machine slept; the direct `sd-cli` LTX run still stands.

## Server log telemetry (2026-11-25)

- The b12726 llama-server prints how it placed a model only at verbosity 4, so the logs had said nothing about layers
  and gemma-4-31B (every layer on the card) was labelled `partial` from a memory estimate. `src/loadlog.rs` reads a
  log into a report (devices, fit, layers, buffers, KV and state, graph splits, stage times, request timings); the hub
  starts a stock server with `-lv 4` (not Rigel or Prism, not when the owner set a verbosity), keeps the logs of the three
  earlier loads and writes `# mm` header lines first. New operation `model.telemetry`; `logs.tail` takes `previous`.
  Docs: `docs/serving.md` (the server log and model telemetry). The parser is tested on real logs in
  `tests/fixtures/llama/*.txt` (b12726, trimmed; they are `.txt` because `.gitignore` has `*.log`).
- **If llama.cpp changes its log format** the parser degrades to "no layers" (the report's `notes` say so) and the hub
  falls back to the memory guess; refresh the fixtures with `llama-server -lv 4` on a small model and fix the tests.
- Speed tests for this work use 500 to 1000 tokens or more (the owner's rule); a 64-token run is not a measurement.
- **Sliding-window VRAM estimate (2026-11-25).** The estimate (`serving::estimate_vram`) now sizes the window layers of a
  Gemma-like model as llama.cpp does (`swa_cells`, from `llama-kv-cache-iswa.cpp`): gemma-4-31B at 4096 tokens is 1,520
  MiB of KV, exactly what the server printed, and 13,250 MiB in all (was 42,450 at the hub's 8192). It needed the GGUF
  reader to keep short lists (`catalog::read_meta`, `MAX_KEPT_ARRAY`) because gemma 4 keeps `head_count_kv` per layer.
  The built-in periods (`SWA_BUILT_IN`) were copied from `engines/llama.cpp/src/models/*.cpp` (`load_swa_pattern`); when
  the engine is bumped and a new architecture gets a sliding window, add it there, or its file must carry
  `sliding_window_pattern`. Not covered: llama4's chunked attention, exaone4 (window only at 64 layers), smallthinker
  (window fixed at 4096), models with a different window per layer. They count as full attention (an overstatement).
  `held_note_after_load` stays as the check on whatever the estimate still gets wrong.

## Media models and the chat canvas (2026-11-24)

- Images: MOSS-Image-Base BF16 and MiniMax-H3-Image (UD-Q4_K_XL) render through `sd-cli` of the new
  `engines/stable-diffusion.cpp` (master-1127-79dc7ca); models and companions live under `D:\cold\x-models\images\`.
  Details and timings: CHANGELOG (Unreleased) and `docs/images.md`.
- **Vulkan gotcha:** this card's cooperative-matrix kernels abort `sd-cli` silently (0xC0000409) on these graphs; the hub
  now sets `GGML_VK_DISABLE_COOPMAT`/`COOPMAT2` for `sd-cli`. If a render dies with no message, run it by hand through
  PowerShell (`Start-Process`, read `.ExitCode`): the Bash tool shows 127 for it.
- `--offload-to-cpu` made the compute buffer fail to allocate on the 24 GB card for MOSS; do not add it back for these.
- The owner's `imageGen/sdxl_*.gguf` files do not load in the new engine **or the old one** (version not detected /
  wrong tensor shapes); not a regression.
- Chat canvas: `docs/chat-canvas.md`. Browser check of the canvas against a live hub: see the state of the checks below.

## octopus-router mapped onto ModelMistress (2026-11-25, branch `feat/octopus-router`)

The owner's friend's repository (a Node.js BYOK coding assistant and web IDE, about 60,000 lines, **no licence**) was read
and mapped, part by part, in [octopus-router-mapping.md](octopus-router-mapping.md). Five things were ported as new Rust
(no code copied): `POST /v1/messages` (`src/anthropic_api.rs`), credential redaction (`src/redact.rs`), context fitting
(`src/context_fit.rs`), `fs_edit` (`src/misty/toolbox.rs`) and `risk` on shell approvals (`src/misty/risk.rs`); the agent
loop in `src/misty/agent.rs` uses the first, the second and the last. The rest was left out with a reason; the page ends with
seven decisions for the owner (remote providers, other local servers and hubs, approval conveniences, project instruction
files, summarising old turns, fan-out across models, the licence). The clone used for reading was a scratch folder and has
been removed. Not verified: the route against a real Anthropic client; the new run events in the dashboard.

## AgentSentinel and the round table (2026-11-26, branch `feat/agent-sentinel-roundtable`)

- **What:** the owner's two projects, brought into the hub as `src/table/` (a native round table: `table.*`, `/v1/table/*`,
  Table page) and `src/sentinel/` (command guard, activity log, restorable overwrite, bridge to the owner's AgentSentinel
  daemon: `sentinel.*`, `/v1/sentinel/*`, Sentinel page). Design, feature mapping, what was left out and why, and what was
  checked: `docs/agent-sentinel-and-roundtable.md`. Cut from `feat/misty` at 7e9a146; main merged in on 2026-11-29; **not merged into main** (pushed as a branch).
- **Status:** committed on that branch only. Lib tests 672 passed at `--test-threads=6`, clippy clean, `npm run check`
  passes (156 tests). Run for real once on a scratch hub with a small CPU model; the doc lists exactly what was and was not
  run.
- **The bridge talks to an interface that is not committed upstream.** `POST /api/v1/telemetry` exists only in
  AgentSentinel's uncommitted working tree (`agent-daemon/src/store/insight.ts`, `agent_sentinel/insight_ingest.py`, edits
  to `server.ts` and `sqlite-store.ts`, `VEIL-OF-AI-ARCHITECTURE.md`). The daemon stores each record with `node:sqlite`,
  which throws on an `undefined` value, so the bridge sends every column (empty when unknown). The real daemon was never
  run; the bridge tests use a stand-in. Re-read those files before relying on it.
- **Open for the owner:** `fs_edit` (on another branch) should call `sentinel::quarantine::keep` the way `fs_write` does;
  Misty's router decisions are not pushed as decisions; `majority` ignores abstentions, so one approval and two abstentions
  is "approved" (a quorum rule is a small change in `table::voting`); `incident_response` uses `human_final`; `send_text`
  is on by default (prompts, answers and transcript lines go to the daemon once the owner has set a URL and token);
  a tool-using agent (`tools: true`) inside a table is covered by unit tests only.
- **Gotchas:** `shell_run` runs commands with `cmd` on Windows (PowerShell cmdlets are "not recognized"), so the guard's
  PowerShell rules were only exercised through `sentinel.check` and unit tests. A CPU-only model server stalled twice
  during the real run (about 1 token/s for minutes); stop the table, reload the model, `table.run` to resume.

## CacheIt in ModelMistress (2026-11-26, branch `feat/cacheit`)

- **What:** the owner's tiered cache (`X:\Projects\CacheIt`, daemon `cacheitd`) as an optional shortcut: embeddings
  (`/v1/embeddings` and Misty's retrieval) and Misty's `web_fetch`. Off by default; it must work without ABP, and does:
  the hub reads CacheIt's `control.json` and uses its byte-level HTTP path. Design, settings, what is and is not cached:
  `docs/cacheit.md`. Code: `src/cacheit/` (`mod.rs` client with a ten-second breaker, `embed.rs`, `ops.rs`, test-only
  `fake.rs`). Cut from `integrate/misty-octopus-sentinel` (a7bfc6c); **not pushed**.
- **The CacheIt side is a separate branch in the CacheIt repo (`feat/single-instance`).** The reason CacheIt "would not
  start" was two `cacheitd` on one home: the second overwrote `control.json`, the first became an orphan nobody could
  reach, and the `cacheit` MCP server failed on the stale file. CacheIt now takes a lock on its home (a second daemon is
  refused with exit 2), `cacheit start` reuses a running daemon and logs to `<home>/cacheitd.log`, the CLI only trusts a
  control file whose daemon answers `/v1/health`, and `cacheit start` no longer keeps its caller's output pipes open
  (found on the owner's machine: a captured `cacheit start` never returned on Windows). Smoke checks for all of it are in
  `ci/pipeline.py`.
- **Checked:** lib tests, clippy and fmt (numbers under "State of the checks"); an `#[ignore]`d test starts a real
  `cacheitd` (`CACHEIT_BIN=<path> cargo test -p model-mistress --lib -- --ignored against_a_real_cacheitd`); CacheIt's
  smoke pipeline passes on the release build.
- **Not checked:** ModelMistress with `cacheit.config.set {"enabled": true}` on the owner's own hub and a real embedding
  model, so no speed-up has been measured. A cache hit skips loading the model, which is where the gain would show.
- **Not done:** the Ollama shim's `/api/embed` and the `embeddings.create` operation do not use the cache; chat answers
  are not cached; CacheIt has no multi-get, so a lookup is one small request per text (pooled, 16 at a time).
- **Gotchas:** a running `cacheitd.exe` locks its file, so `cacheit stop` before rebuilding it in
  `D:/cold/rust-targets/CacheIt/release`. A `cacheitd` built before the lock (the ones in `D:\Builds\cacheit`, which is
  ABP's module folder and was left alone) does not take it; two of those on one home still overwrite each other's control
  file. `cacheit.clear` clears only the hub's own namespaces (`mm.embed`, `mm.web`), never another program's (ABP's
  `abp.*`). After changing how a model embeds with the same file, run `cacheit.clear`.

## System awareness and data-broker opt-outs (2026-11-27, uncommitted)

The owner asked that runs stop interfering with the PC's performance ("ModelMistress MUST be hardware aware and dynamically
adapt"), that SystemWatchdog be integrated so she is system aware live, and that f*ck_data_brokers be integrated.

- **System awareness** (`src/sysaware/`, `docs/system-awareness.md`). A loop in the hub reads the machine every 2 s, steadies a
  level (calm, busy, strained, critical), and a governor lowers what the hub started and puts it back. Heavy jobs wait at
  strained (`Jobs::start_task` calls `sysaware::admit` for `forge`, `factory`, `quantize`, `image`); idle models are shed
  when memory is short (`Engine::shed_one`). Mode `balanced` is the default, so **every hub that runs this build changes
  priorities of its own workers from the first look**: tell the owner, and `system mode off` undoes it live.
- **Watchdog link.** Watchdog (repo `X:\Projects\SystemWatchdog`, uncommitted: `core/pressure.py`, `integrations/feed.py`,
  `integrations/modelmistress.py`, edits to app, config, actions, balancer, API, CLI, MCP, tests, docs) serves
  `GET 127.0.0.1:7781/pressure` and skips processes descended from the MM hub. The two repos need to be committed and
  released together for the cooperation to work; each works alone. The installed Watchdog is the old version until it is
  restarted from this tree.
- **Data brokers** (`src/privacy/`, `docs/privacy.md`). The tool is pinned by commit and SHA-256 and is not in the tree;
  `privacy install` is the only download and runs only when the owner says so. Sending needs the owner's typed count and, from
  the hub, `FDB_SMTP_PASS` in the hub's environment (the owner's to create; never ask for it in chat).
- **Gotchas.** The governor's global (`sysaware::shared()`) is installed only by `hub::serve`, so tests have no gate and no
  governor: a test that wants one makes its own `Shared`. The tests that touch real processes lower only processes they
  started. Windows 10 does not reliably report efficiency mode back, so the governor trusts its own record. Run the scratch
  checks from a copy of the binary (a running exe blocks the next build) and never against the live hubs; the recipe is in
  the changelog entry (a stand-in `mm_forge` package in `<home>/forge/src` and an empty venv in `<home>/forge/env` give a real
  Python child to govern without any model).
- **Left for the owner:** commit and push the two repos; restart the live hub and Watchdog to pick the changes up; decide
  whether shedding should stay on by default; try `model-mistress privacy` with their real details (nothing has been sent
  anywhere, nothing downloaded); the next planned work is Phase 1 of `docs/media-plan.md`.

## Speech in real time, the push to origin, and the llama-server write-back (2026-11-29 to 30)

- **Speech (Dictate and Live) on the GPU whisper build** was merged with `origin/main` (merge commit `29f2d77`), taking
  upstream's `src/speech.rs` and `src/Cargo.toml`. Upstream's `NoCoopmat` guard (sets `GGML_VK_DISABLE_COOPMAT` only while a
  model loads) replaces our earlier one-at-a-time lock; `docs/speech.md` and `CHANGELOG.md` were corrected to match.
  Checked with whisper-vulkan on WebM files (full and cut-off); **a microphone test is still the owner's to do.**
- **Pushed `main` to origin:** `29f2d77..e739df2` (fast-forward, no force). Commits: `ci/reports` untracked; the GUI
  gate reports pytest's exit code; `gui/tests/conftest.py` waits for Qt worker threads and ends the process with pytest's
  status (a 0xC0000409 at teardown had failed a passing run); `sysaware` test waits up to 60 s for three looks (it failed
  under full-suite load). The pre-push hook passed all seven gates (tests: 892 passed).
- **Pre-push hook build folder:** `.git/hooks/pre-push` builds into a target folder on another drive (about 19 GB), because `X:` has too little
  free space for the preflight. The owner removes that folder by hand when no build needs it; the assistant's delete was
  refused by the safety check.
- **"llama-server was not found" (2026-11-30).** Cause: a second hub (an old `C:\ct\shell-app` build, orphaned since
  11/23, its desktop parent gone) shared the live home. When the new build started, `bundled::install` removed the other
  builds' `engines/bundled/<hash>` folders, so the old hub lost its llama-server and `Engine::llama_server()` returned
  None. The orphan was stopped on the owner's yes, with its prism llama-server child. **Lesson:** two builds that share one
  home evict each other's built-in engine; do not run two hubs on one home.
- **Fix (uncommitted, `src/engine.rs`):** `llama_server()` writes the built-in copy back (`bundled::install`) when it has
  gone, if it was installed at start. Test `engine::tests::llama_server_is_written_back_when_its_built_in_copy_is_cleared`
  (feature `bundled-engine`, not in the default test stage): `cargo test --release -p model-mistress --features
  bundled-engine --lib llama_server_is_written_back` passed, 4 s after a 19 min build. The default-feature build was not
  re-run. Two builds running at once would still take turns writing their copies; that is accepted.
- Stray llama-server pid `742212` (noted earlier) was not checked after the orphan stop.
- `engines/rigel` checkout (`4af35f648`) and the pin in main (`2ecbc13c`) still differ; not changed.

## Sidecars: the engine programs beside the hub (2026-11-30, uncommitted)

- **The fix for the eviction.** The eviction is gone: `bundled::install` and `install_rigel` remove another build's folder
  under `engines/bundled/` (`rigel-bundled/`) only when nothing has used it for 14 days (`sidecar::PRUNE_AFTER`, the mtime
  of its program, which each start sets with `sidecar::mark_used`) and no program in it is running (`sidecar::is_in_use`:
  a running program cannot be opened for writing). A folder with a subfolder, no file, or a file that cannot be checked
  is kept.
- **Sidecars.** `src/sidecar.rs` holds the one lookup (`locate`) used by llama-server, rigel-server and the siblings
  (`Engine::tool_found`). Order: setting, env, sidecar (`<hub folder>/engines/llama.cpp/`, then the folder itself;
  rigel: `engines/rigel/`), built-in, home, PATH. `Engine::with_sidecar` takes the folder (tests pass a temp one;
  `Engine::new` uses the hub's own).
- **Exporter.** `model-mistress engines install-sidecars [--dir DIR]` writes the built-in programs there (size and blake3
  checked, idempotent). The desktop build stages them under `desktop-app/sidecars/` and `tauri.conf.json` maps them into
  the install folder; `desktop-app/build.rs` stops a release build without the staged llama-server.
- **Status.** `service.status.engines` gives each program's `path` and `source`; `not_found_text` names the sidecar folder.
- **Not done:** Prism has no sidecar (its lookups are unchanged). The desktop app does not pass its resource folder to
  the hub; on Windows the resource folder is the install folder, so nothing is needed, but a macOS or Linux bundle would
  need the hub to be told its resource folder (not a shipped target). The installed build was not run end to end; no
  installer was built, and no real process was started by the tests.
- **Gotcha for the next agent.** In the Git Bash shell used here, `sed` and `awk` drop the carriage returns of a CRLF
  file (`sed -n 1p` prints a line ending in a bare LF). Read line endings with PowerShell (`[IO.File]::ReadAllBytes`),
  and edit CRLF files with the editor tool, not with a script that goes through `sed`.

## State of the checks (update this when you run them)

- 2026-11-26, branch `feat/cacheit`: `cargo test -p model-mistress --lib -- --test-threads=6` **759 passed, 0 failed, 7 ignored** (about 2.5 minutes), plus `against_a_real_cacheitd` (1 passed); `cargo clippy -p model-mistress --all-targets -- -D warnings` and `cargo fmt -p model-mistress -- --check` clean. Frontend not touched, not run.

- 2026-11-25, branch `feat/octopus-router` (run in a clean snapshot of the commit, because unfinished edits by another session briefly stopped the shared tree compiling): `cargo test -p model-mistress --lib -- --test-threads=3` **632 passed, 0 failed, 6 ignored**; `cargo clippy -p model-mistress --all-targets -- -D warnings` and `cargo fmt --check` clean. Frontend not touched, not run.

- 2026-11-24: `npm run check` (typecheck, tests, build) passes. Library tests with the default thread count: 574 passed,
  12 failed, all in `factory::` ("did not stop") while a 26 GB model load ran; use `--test-threads=3`.

- Full library suite (`cargo test -p model-mistress --lib -- --test-threads=3`) on the finished tree: **577 passed,
  0 failed, 6 ignored** (about 4 minutes). Send its output to a file: through a `grep` pipe it shows nothing until the end.
- `cargo clippy -p model-mistress --all-targets -- -D warnings` and `cargo fmt -p model-mistress`: clean.
- Frontend: `npm run typecheck` and `npm run test` pass (127 tests). `npm run check` also runs `vite build`, which was
  not run.
- A build can fail with `rustc-LLVM ERROR: out of memory` when the machine's Windows commit headroom is low (the owner's
  27B on the GPU holds about 23 GB of it). Wait for the headroom, or use `CARGO_BUILD_JOBS=2`.
- Build and test recipe: `CARGO_TARGET_DIR=<a folder the owner allowed> CARGO_NET_OFFLINE=true cargo test -p
  model-mistress --lib -- --test-threads=3` (the default thread count makes the timing-sensitive factory tests fail on
  this machine).

- 2026-11-30 (Misty routing, scripted tests only): `cargo test -p model-mistress --lib -- --test-threads=3`: **896 passed, 0 failed, 7 ignored** (about 4 minutes). `cargo clippy -p model-mistress --all-targets -- -D warnings`: clean. `cargo fmt -p model-mistress --check`: clean. Built into a separate target folder. Not run: the hub on the real card (no GPU failure was forced; the owner's hub was not touched).

## The plan (in order; each step ends with tests, a real-hardware check where it says, and docs)

1. **Finish the memory fix (mostly done).** Left: show the commit in `/v1/health` or `service.status`; `docs/STATUS.md`;
   a real run of the retry ladder on the card (it has not failed since the fix, so force it with a very large
   `ctx_size` or a second big model loaded).
2. **Labels (done in code, see above; left: check the Models page in a browser against a scratch hub, and `npm run check`).** The original spec: add a `hardware` object to every entry of `model.list` and `/v1/models`: `engine` (llama.cpp, prism,
   rigel, cactus), `can_run_on` (`["gpu","cpu"]`, or `["cpu"]` for ternary files on the CPU-only Prism build), `runs_on`
   now (`gpu`, `split` with `gpu_share`, `cpu`, from `placement_for` with the devices listed once per call), the
   estimated VRAM and RAM, a `quant` read from the file name when `general.file_type` is missing, and a unique display
   `label` (name, quant, device). Show it as chips on the Models page (`frontend/src/views/ModelsView.vue`), in the
   Misty roster and in `model-mistress models`. Loaded models already carry `serving.placement`.
3. **Load feedback (done, unreleased: `service.status` `loading`; left: show it on the Models page and in `model-mistress status`).** Original spec: a load from a slow disk shows "reading from disk" with the file size and the observed rate
   instead of silence; `model.load` returns the stages (waited, read, ready). Consider a longer idle time for models
   that take over a minute to load.
4. **Threads for CPU and GPU at once (done, unreleased; measured 2026-11-23).** `thread_budget` (default on) gives a server wholly on the card 2 to 4 threads and a CPU-only server the cores left. Measured with the 9B on the card and the 2B on the CPU (`-t 4` and `-t 8`), both generating at once: the card model 146 against 120 tokens/s, the CPU model 43.5 against 40.4; alone the card model is the same (166) and the CPU model is 8 % slower (43.7 against 47.7, 8 threads against 12). Kept on because the point is both at once. Left: re-count when a server stops (a running server keeps its `-t`). Original spec: each llama-server defaults to all physical cores, so a CPU model and a GPU model
   (whose host thread spins) fight for them. Give a fully offloaded GPU server few threads (about 4), and split the
   rest between CPU servers (`-t`, optionally `--cpu-range`), computed from `machine::physical_cores()` and what is
   loaded. Measure a CPU model's tokens per second while a GPU model generates, before and after; keep it only if it
   wins.
5. **Misty on both processors (done 2026-11-30).** The original spec: `roster::resolve` gets the machine (free VRAM, commit, RAM, GPU present) and each
   `Resolution` a `device`. Fast and the embedder on the CPU, main and deep on the GPU when they fit and the GPU is
   free; the router (`misty/auto.rs`) prefers a model that is already loaded; when the GPU load fails the same role
   falls back to its CPU model and says so. Keep the accuracy rule: a fallback never goes to a smaller class silently.
   **Done 2026-11-30:** a tie in the roster (`roster::resolve_loaded`) and in the router (`router::best_of`) goes to the model already loaded; a GPU load the engine moved to the CPU is reported as `fallback: {model, from, to, reason}` on `misty.ask`, in `x_misty`, as the `x-mm-fallback` header and in `misty.status` (the engine's own CPU retry is reused: the same model with `gpu_layers = 0`; Misty adds no second load and never a smaller model); a load on the CPU evicts only models on the CPU (`Engine::make_room`, test `a_load_on_the_cpu_evicts_only_a_model_on_the_cpu`), and `fast` stays on the CPU whatever the card has free. **Not done:** a retry by Misty of a reply that a crashed server dropped (the next request reloads the model); a real GPU out-of-memory on the card to watch a fallback happen (the failures did not recur); a run on the real card of the new routing (the tests use scripted models and fake devices).
6. **A CPU draft for a GPU target (speculative decoding), only if it measures faster.** The draft must share the
   vocabulary; `Qwen3.5-0.8B` is the likely draft for the Qwen3.5-family 27B. Earlier tests (`docs/STATUS.md`) made a
   mixture-of-experts target slower; a dense target was never tried. The draft runs on the CPU with `-ngld 0`/`-devd
   none` and `-td`. Do not ship it on by default unless it wins by a clear margin on this machine.
7. **AirLLM (Phase 0 partly done 2026-11-24; the verdict stands: no AirLLM engine).** Results in
   `docs/airllm-spike-results.md`. A throwaway venv (Python 3.12, the Forge's pinned ROCm torch 2.9.1, `airllm==4.0.1`
   by hash) sits in `<drive>:\ClaudeCodeTemp\ModelMistress\airllm-spike\` (about 11 GB, on `D:`, the drive with the most
   free space; `spike.py` is there). On `Qwen3-1.7B` (already in the owner's Hugging Face cache): the GPU is used (peak
   VRAM 729 MiB against 3,322 MiB for the whole model), the 32 greedy tokens are identical, but 3.64 s per token against
   0.096. **Not done, and the next agent's choices:** (a) T2 and T5 need a model bigger than RAM plus VRAM, which means a
   download the owner must approve by name, size and drive (the plan suggests a GGUF over the memory limit for llama.cpp
   paging, and Qwen3-8B or 32B for AirLLM); (b) M10 (llama.cpp baselines) was not run; (c) Phase 1 (opt-in paged GGUF
   load, plan section 5.1) is the only build the plan recommends, and only after T2; (d) the spike folder was deleted on the owner's yes, 2026-11-30 (it is gone; nothing else under the ModelMistress temp folder was touched). Never install AirLLM into the Forge environment. Local Hugging Face models AirLLM can read: only
   `Qwen3-0.6B` and `Qwen3-1.7B`; `Dusty-1.0` is a Qwen3.5 MoE with linear attention, not tried. What can reduce the size
   of what is loaded without AirLLM: keep CPU-side layers memory-mapped (already so), the split loads above, KV cache at
   `q8_0` when a load does not fit (near lossless; `q4_0` only on request), a context that matches the use, and a smaller
   quantisation on offer.
8. **PrismML GPU build for Misty (done 2026-11-23; the owner's decision 2026-11-30 put it in the starter set: done in code, see below; left: Linux, a 9B-on-both measurement).**
   New setup component `prism-gpu` (`src/misty/setup.rs`, `model-mistress misty setup --install prism-gpu`, not in the
   starter set): `llama-prism-b12128-d7b2896-bin-win-vulkan-x64.zip` from
   `https://github.com/PrismML-Eng/llama.cpp/releases/download/prism-b12128-d7b2896/`, 28,692,091 bytes, SHA-256
   `ec1479514a34272c815b3d194046d27003867aa9c95069d9cd3031b5c31e01ff`, installed into `<home>/engines/prism-gpu/`
   (`MM_PRISM_GPU_SERVER` overrides). `Engine::server_for` runs it for a ternary load that puts layers on the card and the
   CPU build for `gpu_layers = 0` and for the retry on the CPU; `can_use_gpu` and `hardware.can_run_on` say `["gpu","cpu"]`
   for a ternary file only when it is installed. `roster::device_for` sends a ternary file to the card only when the GPU
   build is there and the file fits what is left of the card (that server has no `--fit`, so no RAM split); `fast`, the
   embedder and the reranker stay on the CPU, so a CPU and a GPU model work at once. **Checked on the real card with the
   real installer (scratch hub on port 7890, its own home, the zip reused from the owner-approved download):** the install
   passed its size and hash checks; `models` labelled the 2B `CPU` and the 4B and 9B `GPU`; the 9B loaded with `-ngl 999`
   from `engines/prism-gpu` (2,346 MiB of VRAM) while the 2B ran from `engines/prism` with `-ngl 0`, both at once; both
   answered 17 times 23 correctly (391); the 9B generated 136 tokens/s on the card and the 2B 48 tokens/s on the CPU;
   `misty ask --role main` ran on the GPU build and `--role fast` on the CPU build. Earlier `llama-bench` on the 2B:
   prompt 3,205 against 211 t/s (15 times), generation 100.7 against 46.8 t/s (2.2 times), the same answer. The scratch hub
   and its home were removed. The verified build was also copied into the owner's hub home (`home/engines/prism-gpu/`,
   ignored by git); the owner's running hub is an older binary and does not use it until it restarts on this build. Left:
   Linux (`ubuntu-vulkan-x64.tar.gz`, SHA-256 `a73a76f2...cca4`, 33,757,914 bytes, no asset coded and untested), and a
   9B measurement against the CPU build with nothing else on the card.
   **2026-11-30 (owner's decision):** the GPU build is in the starter set (`misty setup --install default`) wherever a build is pinned (Windows x64): `setup::default_set` leaves it out only where there is no pinned build, `setup::components` marks it `default` where the build exists, and `expand` no longer takes the card. The install keeps the pinned size and SHA-256 checks. Tests: `setup::` (the starter set with and without the GPU build; the plan). The roster and `device_for` work without it. Not run: no download or install was made; the next `misty setup --install default` on a machine that has no GPU build yet fetches it.
9. **Phase 1: loading a model bigger than the memory, on purpose (code done 2026-11-24, uncommitted, not measured on a real model).**
   `Fit::Paged`, `serving::place_with`, `Settings.allow_paged_load` (default off), `ServeFlags.paged`, `Engine::is_paged`, the
   `needs_explicit_load` 409 in `ensure_loaded`, a 30-minute minimum load deadline, the Models page advice, the profile field and the
   Settings switch; tests in `serving.rs`, `engine.rs`, `misty/roster.rs` and `ModelsView.test.ts` (library suite 581 passed,
   frontend 128, clippy clean). Docs: `docs/serving.md`, CHANGELOG "Unreleased". **Left:** (a) run a real GGUF bigger than free RAM plus
   VRAM through it (needs a model; ask the owner) and write the measured rate to STATUS; (b) check what `--fit on` does for such a model
   and pass `-ngl` if it refuses; (c) the `"paged"` value of `Serving.placement` for a loaded model (the Models page labels it from the
   plan only); (d) the plan's T2 gate before the prefetch ring of `docs/rigel-hybrid-plan.md`.
10. **Rigel and the AirLLM-style hybrid (owner's instruction 2026-11-24: make Rigel ModelMistress's own engine, replacing Betelgeuse as
   a dependency, with AirLLM's method woven in).** Plan and findings: `docs/rigel-hybrid-plan.md`. Done: the submodule was fetched (on the
   owner's yes), the build was fixed for this machine (`MM_RIGEL_MSVC_TOOLSET=14.44.35207`) and **verified end to end** (30B MoE on the RX 7900 XTX,
   12 tokens/s warm). **R1 is done (own repository `LoopyLuci/Rigel`, fresh history, commit `0ae9e6f5c`; the patch is gone; see the plan). ****Hybrid, built and measured 2026-11-24:** `layer_readahead` (Rigel `--layer-readahead N`, source in `LoopyLuci/Rigel` `src/llama-readahead.h`; the Rigel commit is local and **not pushed**, ask the owner). Result: read-ahead gains at most about 10% (the faults of a multi-threaded matmul already read at disk speed, 1.8 GB/s), so the prefetch ring is not worth more. **Pinned resident set built and measured (2026-11-24):** `layer_resident_mib` (Rigel `--layer-resident-mib`); under a hard working-set cap a 3500 MiB set ran about 2 to 3 times faster than none (noisy single runs; plan section 'Pinned resident set'). Rigel's own `--fit` is now used for the GPU/CPU split and the setting `vram_extends_ram` (default on) lets a CPU load that does not fit the RAM use the card's free memory (`serving::spill_layers`). A memory-pressure run was done on 2026-11-24 with the owner's hubs stopped (a process held 15 to 20 GB of the 64 GB, leaving 3.3 then 1.6 GB available) and was **inconclusive**: the 5.5 GB model stayed in memory (Windows took room from other cached pages), so it ran at 6.0 to 6.3 tokens/s with read-ahead 0, 4 or 8; only cold first reads were slow (2.1, and one 1.06). Plan section 'Layer read-ahead built and measured' has the table. A proper test needs a dense GGUF clearly bigger than RAM (about 40 GB or more) or a hard memory cap on the server process. **Not done:** R2 setup component and
   Models page work, the hybrid itself (only after the T2 measurement). Rigel is **not** in releases 0.4.1/0.4.2. Note: the user's link
   named `RechargedIdeas/ModelMistress`; the repository this checkout pushes to is `LoopyLuci/ModelMistress`, and Rigel's upstream is
   `Betelgeuse-AI/Betelgeuse`. Ask which one is meant before changing any remote.
11. **Finish.** Whole library suite, clippy, fmt, the frontend (`npm run check` in `frontend/`), a real run against a
   scratch hub, docs, CHANGELOG. Do not commit unless the owner asks.

## Hermes Agent and OpenCode from the hub (2026-12-13, uncommitted)

The hub starts, follows, answers, stops and deletes runs of `hermes acp` and `opencode acp` (ACP v1 over stdio). Code:
`src/agents/` (`run.rs` the driver and records, `acp.rs` JSON-RPC, `kinds.rs` the two agents' settings, `cli.rs`
the `model-mistress agent` commands, `tests.rs`, `testdata/fake_acp.mjs` a stand-in agent). Documentation:
[agents.md](agents.md), with the entries in STATUS and CHANGELOG. Nothing is committed.

Checked: `cargo test -p model-mistress --lib -j 4` on 2026-12-13: **1260 passed, 0 failed, 10 ignored** (360 seconds);
`agents::` 29 passed, 1 ignored (the live test); `cargo fmt -- --check` and clippy clean for `src/agents`. Live, against
the installed Hermes 1.0.0 and OpenCode 1.18.32 through a scratch hub: start, served model, `stop` during start-up and
mid-turn, key revoked after each run. Not checked live: a permission request from a real agent; a real answer from
Hermes; the hub-restart `lost` path.

Open, in order:

1. **A real Hermes answer.** The local 0.8B and 1.7B models loop on Hermes's system prompt. Try a model that follows
   tool-calling prompts (the 27B and 31B files in `X:\models` were not tried), with `model.load` at `ctx_size` 65536 and
   `parallel` 1, then run `MM_AGENT_LIVE=1 cargo test -p model-mistress --lib live_the_installed_agent_answers_through_a_served_model -- --ignored`
   with `MM_AGENT_LIVE_KIND`, `MM_AGENT_LIVE_BASE`, `MM_AGENT_LIVE_MODEL` and `MM_AGENT_LIVE_KEY` set.
2. **Approval with a real agent.** `--approval ask`, `agent show` at the waiting request, `agent respond`. Only the
   stand-in agent has exercised this.
3. **OpenCode's schema.** The `limit` and `permission` keys in `OPENCODE_CONFIG_CONTENT` (`kinds.rs`) are accepted at
   runtime but not checked against OpenCode 1.18's config schema.
4. **Hermes `session/new` failed once** with "Internal error" after about 105 seconds (run `a580a3b8`), and did not
   reproduce. Cause unknown.
5. **Hermes's start-up network use.** It fetches its plugin catalog from `nousresearch.github.io` and installs Python
   packages on the first run in each folder. Decide whether a served run should pin or cache these.
6. **NLP-CLI.** Not started. NLP-CLI runs `model-mistress` as a child process (Misty does the same), so it can reach
   `agent.*`. Its `crates/service` and `crates/cli` files hold uncommitted Misty work from another session, and its
   offline policy needs an owner decision before an agent (which can use the network) becomes a tool.

## Open questions for the owner

- AirLLM: the spike confirmed the plan (it works and is correct, but 38 times slower). Is there a model bigger than RAM
  plus VRAM the owner wants to run, or a batch job (scoring, distillation)? Without one, stop after Phase 1. (Item 7: the
  spike folder was deleted on the owner's yes, 2026-11-30; AirLLM must still never go into the Forge environment.)
- The commit headroom is the limit on this machine: should the page file be larger (a Windows setting, the owner's
  call), and should the models move off the hard drive?
- Two hubs run at once (the desktop app's own and the Scheduled Task's). Which should stay? (2026-11-30: the orphaned old
  hub was stopped; one live hub remains on the home. Still open: the desktop app's own hub, if it is kept.)

## Gotchas

- Docs under `docs/misty/` and `CHANGELOG.md`, `docs/STATUS.md` are CRLF; `src/*.rs` edited here are LF in the working
  copy. Write script files with the file tool: a shell heredoc with quotes fails on this machine.
- The built-in llama.cpp is pinned at b11272; `engines/llama.cpp` is a submodule that `build.rs` patches in place (the
  clone has a local `submodule.engines/llama.cpp.ignore = dirty`).
- Do not print the owner's token from `control.json`.

## Custom fold on this fork (2026-11-27)

This checkout is RechargedIdeas/ModelMistress, not LoopyLuci's. `main` contains upstream through the MCP core profile,
the approval queue, batch jobs and fabric charging (`4461fdb`) plus the owner-only REA and ARTEX fold. The folds stay
on the owner's MCP session, including the core tool set. The full Android app and the router can call ARTEX. REA stays
on the desktop hub.

Rules that are already decided:

- Do not copy ARTEX's source (AGPL-3.0). Do not vendor REA. Do not install Ghidra, Hopper, JADX, or Kuna.
- REA stays a Node child of the desktop hub (`serve --with-rea`). The phone has no `rea_` tool. Do not add a stub that
  pretends to decompile. A paired desktop's peer key cannot call `rea_` or `artex_`. The hub owner token is accepted
  only from loopback. The overlay makes the desktop hub look like loopback to the hub process, so putting that token
  on the phone would bypass the rule. Do not store it.
- The phone's ARTEX client is `android/core/.../fold/`. It is `http://` only, does not follow redirects, refuses gzip,
  and refuses a body over 48,000 bytes whole. The goal gate, scope kinds, `task_id` (not `task`), empty-scope note,
  and the profile named ModelMistress match `src/artex.rs`. `target_gate` stays on. Credentials are refused.
- Mutating ARTEX tools are class hub. On the phone, hub is ask while Tool use is On, auto while Full auto, and deny
  while Off. Exec and network stay deny. The full app adds the tools in `ChatViewModel.turnFor`. The router adds them
  in `ServedFold` when Misty is on and the HTTP server answers a chat. That path has no file sandbox. A hub call on
  the router waits on `ToolApproval` (the server screen); silence refuses it. Settings are `showFold` on both apps.
- A live ARTEX sequence is still not proven: status, bind with `--task`, task-create, scope-add, findings `--task`.
  This environment has no Go and no Postgres, so it cannot start the engine. The JVM tests are a stand-in.
- v0.4.3 stays published. v0.4.4 was tagged because the owner asked for a release of the current tree. Do not force-push.
  Do not commit a narrowed Cargo workspace or a regenerated lockfile for this fold.

