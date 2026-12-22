# A CPU expert pager for the Android app: design

Status: design only, written 2026-12-15. Nothing here is built. Read it with [rigel.md](rigel.md) (what Rigel pages today, and the Tarkh
findings) and [rigel-hybrid-plan.md](rigel-hybrid-plan.md) (what was measured for dense models).

## 1. What this fixes, and what it does not

The owner's rule: Rigel exists so a big model loads with little RAM. On the phone a 10.8 GB mixture-of-experts file must run in about
3.7 GB of free RAM.

- **It fixes memory behaviour**: the stutter and screen flicker, which come from paging the whole file through a small RAM, and the
  speed of a correct MoE decode.
- **It does not fix the garbage text.** `rigel.md` shows the Tarkh Mobile files give garbage on CPU and on GPU alike, so the cause is
  the weights' format (the type 42 2-bit codes, and for the 256E file a seeded Hadamard rotation), not paging. Until the maker's
  decoding rules are known, the pager cannot be proven on that file. **It must be proven on an ordinary MoE GGUF first**
  (section 8), and Tarkh joins when it decodes.
- Wrong output makes the router pick experts across the whole file, which is why the stutter looked like a pager problem. A correct
  decode touches about 1 GB per token (HANDOVER), so the phone may already be tolerable with a good cache.

## 2. Why the plain llama.cpp path is not enough

The Android app runs plain llama.cpp with `use_mmap` and `n_gpu_layers = 0` (`android/engine/src/main/cpp/llama_jni.cpp`). The
expert weights are 3-D tensors with the expert as the slowest axis, so one expert's slice is contiguous in the file and the kernel
only faults in the experts the router picked. That is a pager of sorts, but:

1. It is blind to what comes next. Every miss is a 4 KB page-fault stall inside a matrix multiply, with the whole thread pool waiting.
2. The kernel's cache is shared with the system. Under pressure it evicts the app's own attention weights and the compositor's
   pages, which is the flicker. There is no budget the app can state.
3. The kernel's least-recently-used rule does not know a token walks layers in order, or which experts are hot for this model.
4. The ARM repack buffer type (`use_extra_bufts`, on by default) copies repack-able weights into ordinary memory instead of
   mapping them. If it takes the expert tensors, 10 GB of anonymous memory is wanted at load. **Unchecked on the phone.** Phase 0
   reads the load log for it.

## 3. The design in one paragraph

Keep the small always-needed weights resident, leave the experts in the GGUF, and put a **budgeted slot pool** of experts in ordinary
memory. Before each layer's expert matrix multiply, a pager makes sure the experts the router chose are in slots, reading misses with
large aligned reads on worker threads, and uses a prediction of the next layer's experts to read ahead. A slot table maps
`(layer, expert)` to a slot, and a small patch makes the CPU kernel read an expert's slice from its slot instead of from the tensor.

## 4. Parts

### 4.1 Resident set ("core")
Everything except `ffn_gate_exps`, `ffn_up_exps` and `ffn_down_exps`: attention, norms, token embedding, output, the router
(`ffn_gate_inp`), and any shared expert. Loaded as today, and locked in memory where the system allows (`mlock`, falling back to
none). The core is a fixed cost: the pager's budget is what is left. The name `Q4Core` in Tarkh's files is this split.

### 4.2 Expert store
The GGUF in place; no second copy (the phone is 95% full). At load, an index is built from the tensor table: for each
`(layer, projection, expert)` the file offset and byte length (`tensor_offset + expert * nb[2]`, length `nb[2]`). One expert needs
three reads (gate, up, down). An optional **expert pack** (Rigel already uses `experts.bin`) puts the three side by side so one expert is
one read; building it costs the file's size in storage, so it is off by default on the phone.

Reads use `pread` on worker threads (about four), into 4 KB-aligned buffers, with `O_DIRECT` where the file system accepts it
and `posix_fadvise(DONTNEED)` where not, so the kernel's cache does not hold a second copy of what the pool holds.
**io_uring is not assumed**: Android blocks it for apps on recent versions (check on the phone). The model file has to live in the
app's private storage, not shared storage, for `O_DIRECT` to work (check).

### 4.3 Slot pool and table
- `N` slots, each the size of the largest expert (all layers of one model usually share a size; if not, size classes).
- One pool shared by all layers, as Rigel does, so hot layers take more.
- Slot memory is ordinary anonymous memory, sized by the **budget** (section 6), never by what the kernel happens to leave.
- Table `(layer, expert) -> slot` with a state per slot: empty, loading, ready, pinned (in use by the current layer).
- Eviction: a clock hybrid with a frequency count, plus a rule that experts of the next two layers are not victims. Experts in use by
  the running layer are pinned until its matrix multiplies finish.

### 4.4 The hook into ggml (the part that touches the engine)
Two small changes to the vendored llama.cpp, kept as a patch like `mm-qwen4-pretok.patch`:

1. **Ensure step, in the graph.** After `ffn_moe_topk-<il>` is built (`src/llama-graph.cpp`, `build_moe_ffn`), insert a custom node
   (`ggml_map_custom1`) that takes the selected-expert ids, asks the pager for those experts, waits until they are in slots, and
   passes the ids on unchanged. The matrix multiplies depend on it, so they cannot start early. An in-graph node is chosen over an
   evaluation callback because a callback splits the graph at that node (the layer read-ahead work met this cost, `rigel.md`).
2. **Slot lookup in the kernel.** In `ggml_compute_forward_mul_mat_id` (`ggml/src/ggml-cpu/ggml-cpu.c`) the expert slice is
   `src0->data + expert * nb02`. For a tensor marked paged it becomes `pager_slice(src0, expert)`. Unmarked tensors take the old
   path, so a model that fits is not slowed. (The tiled and one-chunk variants share the pointer, so it is one place.)

### 4.5 Paged tensors in the loader
The expert tensors need a buffer that holds no data: a custom buffer type whose allocation reserves nothing, whose `set_tensor` does
nothing, and whose data pointer is never dereferenced except through the pager. It is chosen with llama.cpp's existing tensor
buffer-type overrides (a name pattern for `ffn_*_exps`), which also keeps the repack type off the experts (section 2, item 4).
Cost: **no ARM repack speed-up on experts**, which on a phone can be a large part of decode speed. Mitigation in phase 3: repack
when a slot is filled, off the compute thread.

### 4.6 Prediction and read-ahead
Three sources, used together, each a setting:

- **Profile (seed).** Per-layer expert use counts, learned during use and saved next to the model (Rigel's `moe_profile`). At load
  the hottest experts fill the pool, so the first tokens start warm.
- **Router look-ahead.** At the end of layer *L*, apply layer *L+1*'s router to layer *L*'s output and read the top `k + margin`
  ahead. It costs one small matrix-vector product per layer. How often it is right is **not known**; phase 0 measures it.
- **Overlap inside a layer.** Issue the reads at the ensure step and compute the shared expert and anything else independent
  before waiting.

### 4.7 Cache-aware routing (optional, changes output)
When a chosen expert is not in a slot and a resident one scores almost as high, prefer the resident one. Faster, but the text
changes. **Off by default**, its own setting with a plain description of the trade, never on without the owner's say.

## 5. Where the code lives

The pager core is plain C++17 with **no ggml dependency**: slot table, eviction, index, read workers, a trace recorder. It is then:
- unit-tested on the desktop with synthetic router traces and fault injection;
- linked by the Android engine through the patch in 4.4 (and 4.5);
- reusable in Rigel as the CPU path on machines with no GPU slots.

Suggested home: `src/moe_pager_cpu.*` in the Rigel repository (the owner's, MIT), copied into the Android build by the CMake step.
The alternative, a file in `engines/` of ModelMistress with the Android patch, is simpler and splits less. The owner chooses.

## 6. Memory governance and settings

Every setting has a switch in the app and the desktop GUIs (the owner's rule), and is shown on the model's page with the advice.

| Setting | Default | Meaning |
|---|---|---|
| Paged experts | Auto | Auto turns on when the model is larger than the free memory after the core; On and Off force it. |
| Expert memory budget | Auto | Auto is a fraction of what `ActivityManager` reports free, minus a floor for the system. |
| Shrink on memory pressure | On | `onTrimMemory` and low-memory signals shrink the pool, never grow it back above the budget. |
| Read-ahead | Profile + look-ahead | Off, profile only, or both. |
| Learn hot experts | On | Updates the profile file; can be cleared. |
| Cache-aware routing | Off | Section 4.7. |

The Models page already warns when a model is bigger than free RAM (`MemoryFit.warning()`); it gains "paged experts will be used,
expect about N tokens/s" when the numbers exist, and says nothing it has not measured.

## 7. What it should cost: arithmetic, not a promise

Per token the app reads `(1 - hit) x top_k x layers x expert_bytes`. For the Tarkh 96E file, about 1 GB of experts is touched per token
(HANDOVER). At the phone's storage speed (not measured here; assume 1 to 2 GB/s for large reads, far less for small random reads) a
fully cold token is about 0.5 to 1 s. A 70% hit rate would make it about 0.15 to 0.3 s. These are the numbers phase 0 must replace
with measured ones before anyone is told a speed.

## 8. Phases and gates

**Phase 0: measure, build nothing.** No engine change.
1. On the desktop, run an ordinary MoE GGUF on CPU with a trace of the chosen experts per layer per token (a log line in the ensure
   point, or the existing `eval-callback` example). Replay the trace offline against LRU, frequency, profile seeding and look-ahead,
   at several budgets. **Gate: if the best policy at the phone's budget has a hit rate under about 50%, stop and say so.**
2. On the phone, run the same model with plain mmap under a limited free memory: tokens per second, `/proc/pressure` if readable,
   and whether the load log shows the repack type taking the experts.
3. Check the file system facts: io_uring allowed, `O_DIRECT` accepted in app storage, the storage's large-read speed.

Test model: a small public MoE that fits the phone's free space (an OLMoE or Qwen-MoE Q4, a few GB). The phone is 95% full, so
**fetching it needs the owner's yes, with the name and size**, or the owner frees space (the second copy of the Tarkh file is
10.8 GB; I will not delete it).

**Phase 1: budgeted mmap, no engine patch.** Keep mmap, lock the core, mark the expert ranges `MADV_RANDOM`, hint predicted experts
with `MADV_WILLNEED`, and release cold ones (`MADV_COLD` or `MADV_PAGEOUT`) to hold a budget. Cheapest to try; may be enough.
**Gate: if tokens per second under the budget is within about 25% of phase 2's simulated number, stop here.**

**Phase 2: the explicit pager** (sections 4.1 to 4.6) with the profile only.

**Phase 3:** look-ahead, repack in slot, expert pack, the settings page, then cache-aware routing if the owner wants it.

**Tests that gate each phase:**
- Correctness: greedy decode of the same prompt, paged against plain mmap, gives **identical tokens** with a budget that holds every
  expert, and with a budget of one layer's worth. Anything else is a bug in the hook, not tuning.
- The pager library: unit tests for eviction, pinning, a miss during eviction, short reads and read errors (the token must fail
  loudly, never use a half-filled slot), and many threads.
- Memory: resident set stays within core plus budget plus a margin across a long generation.
- Phone: a long chat under memory pressure with other apps open; no flicker, no kill.

## 9. Risks and open questions

1. **Tarkh does not decode yet.** The phone test of the real target waits for the maker's format description. Ask the maker (the
   model card names `quanta_core`).
2. **Does the `qwen4exp` architecture use `build_moe_ffn`?** If it builds its experts another way, 4.4 needs a second hook. Read it first.
3. The vendored llama.cpp already carries `prism.hadamard` weight rotation code (`src/llama-model.cpp`). Whether the 96E file needs it is
   unknown; it has no `hadamard` keys.
4. Losing ARM repack may cost more than paging saves on a model that nearly fits. The Auto setting must compare, not assume.
5. Heat and battery: reads and the pager's own threads add load; the thermal cap in the app must count them.
6. The custom graph node and the kernel patch must be re-applied on every llama.cpp update; keep the patch small and covered by the
   correctness test.

## 10. Decisions for the owner

1. Run phase 0 now (desktop trace first; the phone parts need a small test MoE and free space)?
2. Where does the pager core live: the Rigel repository, or `engines/` in ModelMistress?
3. Is cache-aware routing (4.7) allowed to exist, off by default, or never?
4. Do you want me to look for the Tarkh decoding rules in parallel (the maker's repo and card), since the pager cannot be proven on that file without them?

## 11. Phase 0 results (2026-12-16)

Where these results differ from the sections above, these are right.

**Method.** A trace tool recorded the router's chosen experts per layer per token on the desktop CPU (8 prompts, about 1,100 tokens), with
llama.cpp `81ff0ca`. A replay script scored cache policies on the second half of the prompts. The phone is a OnePlus 8 (Snapdragon 865,
12 GB, about 8 GB free, Android 13, kernel 4.19), running llama.cpp from the shell with 4 threads, not from the app.

| Model | Core | Experts | Experts x layers, top k | Touched per token |
|---|---|---|---|---|
| OLMoE-1B-7B Q4_0 | 0.30 GB | 3.62 GB | 64 x 16, 8 | 0.45 GB |
| Qwen3.5-35B-A3B Q4_K_M | 2.54 GB | 19.46 GB | 256 x 40, 8 | 0.61 GB |

**Least-recently-used hit rate by expert budget** (Belady's best possible in brackets)

| Budget | OLMoE | Qwen 35B |
|---|---|---|
| 1 GB | 51% (75%) | 41% (64%) |
| 2 GB | 78% (91%) | 59% (76%) |
| 4 GB | 98% (98%) | 72% (86%) |
| 6 GB | 98% (98%) | 83% (91%) |

Seeding from a profile adds little, plain frequency (LFU) and a fixed hot set are worse, so **the pool uses LRU**. The gap to Belady is
what next-layer read-ahead and a better eviction rule could still win.

**Next-layer prediction** (layer L+1's router applied to layer L's output): 8 guesses catch 89% (OLMoE) and 75% (Qwen); 16 catch 98% and 91%.

**Phone speeds**

| Run | Tokens per second |
|---|---|
| OLMoE, repack on (the app's default) | 6 to 11 |
| OLMoE, repack off | 22 |
| Qwen 35B, plain mmap, repack off | 0.55 |

- **Repack is taken on the experts** (section 2, item 4: confirmed). It copied 3.6 GB into anonymous memory and was 2 to 3.5 times slower.
- **Qwen under mmap reads about 0.4 GB from storage per token at about 0.2 GB/s effective.** The replay says a 5 GB budget needs 0.13 GB
  per token, and the storage reads 1.6 to 1.8 GB/s in chunks of 1 MB or more (4 KB random: 0.07 GB/s).
- Loading Qwen took 15 s and read more than the file's size, which looks like the mmap prefetch of the whole file (not confirmed).

**Phone facts.** `io_uring` does not exist on this kernel. `MADV_COLD` and `MADV_PAGEOUT` are refused. `mlock` of 256 MB failed.
`O_DIRECT` works (tested in `/data/local/tmp` as the shell user; **not** yet in an app's private storage).

**Consequences.**
- Section 4.1: the core cannot be locked. It has to be ordinary memory the pager owns, or be trusted to the cache.
- Phase 1 (budgeted mmap) loses its release hints. What is left worth a short trial: `MADV_RANDOM` on expert ranges and no whole-file prefetch.
- Phase 2 (the explicit pager) is justified: the gate (hit rate of at least 50% at the phone's budget) passes.
- The expected gain is an estimate until built: about 0.1 s of reading per token at a 4 to 5 GB budget, plus compute, which was not measured
  on its own for Qwen.
- Independent of the pager: turn repack off for MoE models in the app.

## 12. What was built (2026-12-16)

`engines/moe-pager/` (see its README). It is simpler than sections 4.4 and 4.5 propose: there is no new graph node or
buffer type. The hook sits inside `mul_mat_id`, where the needed experts are already known, and falls back to the mapped
weights. Repacking is off by default for every mixture-of-experts file in the app.

OnePlus 8, 4 threads, tiled kernel off, output identical to plain mmap in every run:

| Model | Plain mmap | Paged | Note |
|---|---|---|---|
| OLMoE 1B/7B Q4_0, 48 tokens | 3.4 s | 6.6 s (5 GiB pool), 13.6 s (1 GiB) | fits in memory, so Auto does not page it |
| Qwen3.5-35B-A3B Q4_K_M, 24 tokens | 52.1 s | 20.8 s (5 GiB pool), 21.1 s (2 GiB) | does not fit |
