# Keeping Rigel's architectures in step with llama.cpp

Rigel is llama.cpp plus ModelMistress's own changes. llama.cpp gains a few architectures every week, so a Rigel that
is not brought forward fails on new models with `unknown model architecture`. Three things keep that from hurting:

1. **The hub never sends such a model to Rigel.** `src/rigel_arch.rs` reads the architecture table out of the
   `rigel-server` binary itself (llama.cpp stores each architecture's name as a string literal). `auto_rigel` leaves a
   model whose architecture the server does not know on llama.cpp, and a profile that forces `engine = "rigel"` gets
   a clear `engine_cannot_run` error that names the architecture. It works for any `rigel-server`: the built-in one, one
   set in `rigel_server`, a newer build.
2. **A report shows the gap.** `python tools/rigel-sync/rigel_sync.py report` lists the architectures llama.cpp has and
   Rigel lacks, and exits 1 if there are any (so CI can run it).
3. **A merge brings Rigel forward.** `python tools/rigel-sync/rigel_sync.py merge` does the mechanical part.

## The merge

Rigel is a snapshot with no link to llama.cpp's history, so the first step is to find where it was cut:

```bash
python tools/rigel-sync/rigel_sync.py base       # the llama.cpp commit closest to Rigel (2026-11-28: 3f8af15a7, 2026-11-02)
python tools/rigel-sync/rigel_sync.py merge --work D:/somewhere/rigel-merge
```

`merge` makes a scratch worktree of the llama.cpp repository (`engines/llama.cpp` carries the full history) at that
commit, commits Rigel's tree over it, and merges the bundled llama.cpp into it. Git then merges Rigel's changes with
upstream's the usual way. It prints the conflicted files. Resolve them, build (`docs/rigel.md`), test, commit the
merge, and copy the tree into `engines/rigel`.

First merge (2026-11-28, Rigel 4af35f648 + llama.cpp 81ff0cab0): Rigel's own change was 111 files; 25 conflicted
(about 55 hunks). Rigel went from 167 to 180 architectures, which includes Inkling 2 and Inkling 2 loop.

### What Rigel changes, and so what to re-check in a merge

| Area | Files | Note |
|---|---|---|
| Paged experts in the graph | `src/llama-graph.cpp` (`build_moe_ffn`, `build_lora_mm_id`), `llama-graph.h` | The pool replaces the expert tensors with slot tables. Upstream's own MoE cache (`moe_cache`, `cached`) is a different feature: the pool path skips the cache lookup (`moe_use_pool`), and `build_lora_mm_id` takes `expert_ids` for the per-expert scales. Upstream moved the scales into `build_lora_mm_id` (`model.get_w_scale`), so the pool path reads them from the model. |
| Pager and doorbell | `src/moe_pager.*`, `moe_doorbell.cu`, `moe_predictor.cu`, `llama-context.cpp` | `llama_context` holds the pager state and builds the graph parameters (`moe_gate`, `moe_table`, ...). |
| Zero expert (the sentinel slot of a pool) | `ggml/src/ggml-cuda/mmid.cu`, `mmid.cuh`, `mmq.cu`, `mmvq.cu`, `ggml-cuda.cu` | A paged layer's last slot is not an expert. The mm-ids helper does not write columns for it, and the output rows are zero. Upstream's helper writes tile specifications; the zero expert is skipped in `check_experts`, and `mmq.cu` clears the maps. |
| New ggml ops | `ggml/include/ggml.h`, `ggml/src/ggml.c` | `MOE_SLOT_RESOLVE*`, `MOE_SLOT_PREKICK`. `GGML_OP_COUNT` must equal the number of ops (105 after the first merge). |
| Windows and HIP | `src/rigel-port.*`, `src/CMakeLists.txt`, `ggml/src/ggml-hip` | io_uring and POSIX pieces for Windows. |
| Read-ahead and resident layers | `src/llama-mmap.*`, `llama-model.cpp` | `--layer-readahead`, `--layer-resident-mib`. |
| Command line | `common/arg.cpp`, `common/common.*` | `--moe-direct-io`, `--moe-slots`, `--moe-pack-dir`, `--moe-profile`, `--moe-chunk-max`, `--rs-seq`. |
| Server | `tools/server/server.cpp`, `server-context.cpp`, `server-slot-sched.cpp` | The splash line, the padding token, and "do not cache the prompt when the request says `cache_prompt: false`". |

Upstream refactors move things (the slot scheduler, the split-file loading, the graph parameters). Where a Rigel change
no longer applies, find where upstream put the same thing and apply the change there.

### After the merge

- `python tools/rigel-sync/rigel_sync.py report --rigel <the merged tree>` says "Rigel knows every architecture llama.cpp
  knows" (without `--rigel` it reads the `engines/rigel` submodule, which is the old one until it is bumped).
- A paged-experts run still works, the regression that matters. `python tools/rigel-sync/paged_check.py --server
  <rigel-server.exe>` writes a tiny random mixture-of-experts model (separate gate, up and down experts, so the pager
  takes it), runs the server plain, paged with 36 slots and paged with 14, and asks for 300 greedy tokens after a short
  and a long (more than 64 tokens) prompt: the three must give the same tokens. It needs numpy, `gguf-py` and the HIP
  SDK's `bin` on `PATH`. (Never add `-lm none` to a paged run: with mmap off the host copy of the experts stays empty,
  and a prompt of more than 64 tokens reads it; that is what makes the check fail, which was how its worth was shown.)
  The model also lets you compare against another build: the next-token log-probabilities of the merged server, the
  Rigel it replaces and the bundled llama.cpp agree to a few hundredths (a random model is sensitive to rounding; a
  GPU against the CPU of the same llama.cpp differs by about as much).
- A model of a new architecture loads and answers (Inkling 2 Mini was the first: 28 tokens/s with all weights on the GPU
  on the 7900 XTX; it has fused gate and up experts, so the pager does not take it, `moe_direct_io OFF`).
- Then bump the `engines/rigel` submodule and rebuild the hub with `--features rigel-engine`
  (`MM_RIGEL_MSVC_TOOLSET=14.44.35207`, and a short `CARGO_TARGET_DIR`: the build path is long).
