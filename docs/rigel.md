# Rigel: a second engine for AMD GPUs on Windows

Rigel is a llama.cpp fork ported to Windows and AMD HIP. Its main addition is **paged mixture-of-experts**: the routed experts of a MoE model stay off the GPU and
stream from disk (the GGUF or an expert pack) into a pool of VRAM slots as the router asks for them. That lets a MoE
model that does not fit in VRAM run on the GPU.

The hub serves each model with llama.cpp unless that model's serving profile chooses Rigel.

## Choosing Rigel for a model

Put this in `config.toml`, or set it with `config.set` (the profile format is in [serving.md](serving.md)):

```toml
[profiles."unsloth/Qwen3-Coder-30B-A3B-Instruct-GGUF:Qwen3-Coder-30B-A3B-Instruct-UD-Q4_K_XL"]
engine = "rigel"
moe_direct_io = true   # page the experts (--moe-direct-io)
moe_slots = 1536       # VRAM expert slots shared by all layers (--moe-slots)
# moe_pack_dir = "…"   # expert pack folder with experts.bin (--moe-pack-dir); needed for stripped bundles
# moe_profile = "…"    # hot-expert profile that seeds the slots (--moe-profile)
# moe_cache_mib = 4096 # pinned host memory for evicted experts (MOE_CACHE_MIB); 0 = off
```

- A Rigel model always gets **one slot**, whatever `parallel` says: Rigel has one paged context per process.
- The `moe_*` options are Rigel-only. A profile that sets them without `engine = "rigel"` is refused, and the error
  names the option.
- With paging on, the VRAM estimate leaves out the routed experts, as it does for `--cpu-moe`.
- `model.plan` shows `serving.engine` and the exact arguments. `backend.list` lists `rigel`, with whether it was found,
  its path, its built-in version and how many loaded models use it.

## Architectures: Rigel lags llama.cpp

Rigel is a snapshot, so a model whose architecture is newer than the snapshot fails there with `unknown model
architecture` (Inkling 2 was the first: the 2026-11-02 snapshot knew 167 architectures, llama.cpp 180). The hub never
sends such a model to Rigel: it reads the architecture table out of the `rigel-server` binary (`src/rigel_arch.rs`),
leaves the model on llama.cpp when it is `auto`, and refuses with `engine_cannot_run` (naming the architecture) when a
profile forces `engine = "rigel"`. To bring Rigel forward, see [rigel-sync.md](rigel-sync.md) (`tools/rigel-sync`).

## Where the hub finds rigel-server

In this order:
1. the `rigel_server` setting;
2. `MM_RIGEL_SERVER`;
3. the copy built into the binary (feature `rigel-engine`, written to `<home>/engines/rigel-bundled/<hash>/`);
4. `<home>/engines/rigel/`;
5. `PATH`.

A HIP build loads the HIP runtime at run time. When `HIP_PATH` is set, the hub puts `%HIP_PATH%\bin` first on the
server's `PATH`. Otherwise the runtime must already be on `PATH`.

## Building it in

```bash
set HIP_PATH=C:\Program Files\AMD\ROCm\7.2\
set MM_RIGEL_GPU_TARGETS=gfx1100          # default; a list such as gfx1100,gfx1201 works too
cargo build --release -p model-mistress --features rigel-engine
```

If the build stops with errors such as `__device__ function 'isless' cannot overload __host__ __device__ function`, HIP's clang 21
does not like the newest MSVC headers (toolset 14.51). Install an older toolset beside it and pin it:
`set MM_RIGEL_MSVC_TOOLSET=14.44.35207` (the folder name under `VC\Tools\MSVC`). That built on 2026-11-24.
The submodule must be checked out first: `git submodule update --init engines/rigel`.

`engines/rigel` is ModelMistress's own repository (https://github.com/LoopyLuci/Rigel, a standalone snapshot of Betelgeuse with
this port applied, with its own history and a `NOTICE.md` that credits its origin). `build.rs` configures it with the HIP SDK's clang, Ninja and Visual Studio's
libraries, and builds `rigel-server`. The build needs the HIP SDK, CMake, Ninja and Visual Studio's C++ tools. It can
be combined with `bundled-engine`.

What the patch does:
- It runs the paged MoE runtime (the pager, the GPU doorbell and the predictor kernels) on HIP. Upstream runs it on
  CUDA under Linux.
- `src/rigel-port.cpp` and `rigel-gpu.h` supply io_uring and the other POSIX pieces on Windows.
- It draws a plain-text logo, so the build needs neither rsvg-convert nor ImageMagick.
- It names the programs `rigel-server` and `rigel-cli`.

## Synchopate types 44 and 45, and other unusual files

Rigel reads the Synchopate MaxQ quantizations: type 44 (`fractal_64`) and type 45 (`vq3_64`), plus the `qwen4exp` architecture
with the `qwen4` tokenizer name (read as the Qwen3.5 rule). They run on the CPU only (the GPU backends do not list the types),
which is slow: about 7.6 tokens/s to generate on a Ryzen 9 5900X with a 24 GB GPU holding the rest. The 24 GB file has no
`per_layer_token_embd` table; Rigel then skips that term with a warning. When llama.cpp rejects such a file, the hub sends it to
Rigel by itself if Rigel's binary lists what the file needs. A Rigel built before these types will still fail; rebuild it. See
`engines/rigel/NOTICE.md` for the codebook's source (Apache-2.0).

## CPU only

Rigel builds with no GPU backend: configure without `GGML_CUDA` and `GGML_HIP` and CMake prints "building CPU only". The paged MoE
runtime (`--moe-direct-io`) is the only part that needs a GPU, and it is off in that build. Run with `-ngl 0`. A model on a slow
disk loads far faster after one sequential read of the file than from the page faults of the memory map (a USB hard disk read 4 MB/s
that way and 40 MB/s sequentially).

## Tarkh Mobile files (`RTorney/Qwen4-35B-A3B-Tarkh-Mobile-GGUF`) do not decode

The 256E-Unpruned file loads and runs, then answers with one word repeated. The same on CPU and on the GPU, so it is the
weights and not the backend. What was checked in the file (a read of 4,096 raw type-42 expert blocks and the metadata):

- Type 42 blocks have the size of Rigel's `Q2_0` (64 weights in 18 bytes: an f16 scale and 16 bytes of 2-bit codes). The
  scales are sane (0.0087 to 0.0229, none zero or negative).
- The 2-bit codes are **symmetric**: 00 and 11 each 16.4 percent, 01 and 10 each 33.5 percent, mean code 1.501. Rigel's
  `Q2_0` reads them as -1, 0, +1, +2 times the scale, which is lopsided. Symmetric levels (-1.5, -0.5, +0.5, +1.5) fit.
- The file declares `qwen4exp.hadamard.q2_sym = 1`, `qwen4exp.hadamard.moe_seed = 1413567051` and
  `qwen4exp.hadamard.moe_mask = 3`. Rigel reads none of them. They say the expert weights were rotated with a seeded Hadamard
  transform (the mask says which of them) and quantised symmetrically. The seed alone does not say how the signs are drawn, so
  the rotation cannot be undone from the file.
- The model card names the maker's own engine (`quanta_core`) for these files and documents no format; the repo's docs are app
  guides.

So the likely cause is both: symmetric levels and a seeded Hadamard rotation of the MoE weights, neither in Rigel. Not done:
a decoder, because that needs the maker's description of the sign generator and which tensors `moe_mask` selects. The
`mtp-...Q4_0.gguf` and `Q8_0.gguf` drafters in the same repo are plain types.

**Phone, 2026-12-15 (96E Mobile file, 10.8 GB).** The Android app (plain llama.cpp, not Rigel) first failed on the unknown tokenizer
name `qwen4`; with it read as the Qwen3.5 rule the file loads and generates, but the text is garbage and the screen stutters from
paging. This file has no `hadamard` keys. Reading the Q2_0 codes as symmetric levels did not help. The decoding rules are still
unknown. A CPU-only expert pager for the phone is not built.


## Layer read-ahead (`layer_readahead`, `--layer-readahead N`)

For a **dense** model whose weights the operating system pages in from the memory-mapped file because they do not all fit in
memory. While layer *i* computes, a worker thread asks the system to read layers *i+1* to *i+N* (`PrefetchVirtualMemory` on
Windows, `madvise(WILLNEED)` elsewhere), and the next token's first layers wrap round at the end. This is AirLLM's "read the next
layer while this one computes", built on the existing memory map, so the weights keep their place and the GGUF is unchanged.

```toml
[profiles."<model id>"]
engine = "rigel"
gpu_layers = 0          # or the number of layers that fit the card
layer_readahead = 4     # 0 or unset: off
```

- Off by default. On a model that fits in memory it only costs: 6.45 against 6.27 tokens/s (3%) with a 9B Q4_K_M model on the CPU, with
  identical output.
- It watches the end of each layer (`l_out-<il>`), which splits the graph there; it is off while paged experts (`--moe-direct-io`) are on.
- **It does not make a model that is bigger than memory fast.** Measured on 2026-11-24 on a cold 3 GB region of a GGUF, 12 threads
  (disk: the model drive): plain page faults read 1.7 to 1.8 GB/s, a prefetch of the whole range 1.85 GB/s, and a pipeline that prefetches
  four 128 MB chunks ahead 2.0 GB/s. So the faults of a multi-threaded matrix multiply already read sequentially and nearly saturate the
  disk; read-ahead gains at most about 10%. A dense model of *S* GB bigger than memory still costs about *S* divided by the disk rate
  per token. A run with 15 to 20 GB of the machine's RAM held back (1.6 GB left available) showed no effect either way (6.0 to 6.3
  tokens/s, read-ahead 0, 4 or 8) because the 5.5 GB test model stayed cached; a model clearly bigger than RAM is still untested.
  Results and what is left: [rigel-hybrid-plan.md](rigel-hybrid-plan.md).

## Pinned resident set (`layer_resident_mib`, `--layer-resident-mib N`)

For a **dense** model bigger than the memory it may use. Instead of letting the system evict and re-read every layer on every token, the first
layers whose weights sit in host memory are **locked in memory** up to N MiB (`VirtualLock` on Windows, which grows the process's working set
to fit; `mlock` elsewhere), and only the rest streams from the file. Bytes read per token fall from S to S minus the locked part, which neither
llama.cpp's paging nor AirLLM does.

```toml
[profiles."<model id>"]
engine = "rigel"
layer_resident_mib = -1   # MiB to lock; -1: what is free (less 2 GB or a tenth of the RAM); 0 or unset: off
```

- Never more than 85% of the RAM; layers are locked whole, in order. Layers on the GPU are not host memory and are not counted.
- Off with paged experts; it combines with `layer_readahead` (locked layers are not prefetched). If the system refuses a lock (commit limit),
  the server logs a warning and runs with what it got.
- Measured with a hard working-set cap (4096 MiB for a 5.5 GB model): a 3500 MiB set read about 2 to 3 times faster than none; single runs,
  noisy. Details: [rigel-hybrid-plan.md](rigel-hybrid-plan.md).

## GPU and CPU together

A mixture-of-experts model that does not fit the card whole goes to Rigel on its own (`auto_rigel`, default on) with paged experts and as many VRAM slots as the card has room for; a Rigel load that fits the card whole is started with `-lm none`. Measured numbers: [rigel-hybrid-plan.md](rigel-hybrid-plan.md).

`gpu_layers` left at its default lets Rigel's own `--fit` choose how many layers go to the card (ModelMistress passes `--fit on --fit-target`
as for llama.cpp; with paged experts it keeps `-ngl`). The rest runs on the CPU from RAM, and with `layer_resident_mib` the part of that
which does not fit RAM is streamed. The setting `vram_extends_ram` (default on) also moves layers to a card that has room for a load that was to
run on the CPU but does not fit the free RAM. Measured: a 9B model with 3.9 GB of the card usable ran at 19.3 tokens/s, on the CPU alone 6.3.

## Paged decoding speed

With paging on, decode used to slow down over a long answer. The pager and the doorbell handshake were not the cause.
Measured on an RX 7900 XTX:
- the GPU waited about 4 ms per 512 pager services;
- copy time matched the host's busy time.

The extra time was in queueing graphs: up to 30 ms per token instead of 4. `RIGEL_TIME_GRAPH=1` prints launch and
wait times every 32 graphs.

**Still open.** Waiting for every graph before queueing the next was tried on 2026-11-15 and made things worse, so it
was not kept. Five prompts, 256 tokens each, with a fresh server:

| Prompt (in order) | Asynchronous | Wait per graph |
|---|---|---|
| def quicksort(arr): | 10.0 tok/s | 4.1 tok/s |
| Write a haiku about the sea. | 16.6 | 10.6 |
| def is_prime(n): | 6.9 | 7.7 |
| The history of Rome begins | 15.9 | 17.5 |
| Explain how a refrigerator works. | 21.7 | 25.2 |

Speed mostly grows as the VRAM slots fill with hot experts. A `moe_profile` that seeds the slots, or a larger
`moe_slots`, is the first thing to try. The per-token queueing spikes are not explained yet.


## The hybrid layer: Rigel features used together, automatically (`rigel_auto`)

One advisor (`src/rigel_auto.rs`) looks at the model, the machine and the job, and turns on the Rigel features that help.
Everything it does is reported in plain sentences (in the load's note) and can be overridden.

| Situation | What the advisor does |
|---|---|
| The model fits where it runs | nothing; Rigel is not involved |
| A tiny model (under `tiny_params`, 100 million by default) | nothing for the load; jobs get temperature 1.0 and top-p 0.9 |
| A mixture-of-experts model bigger than the card | Rigel, `moe_direct_io`, `moe_slots` from the fit ledger (measured routing if a replay is supplied), `moe_cache_mib` from the RAM left after the non-expert weights |
| A dense model bigger than free RAM | Rigel, `layer_readahead` (2, or 4 on a slow disk), `layer_resident_mib = -1` |
| An agent (Misty tool loop) | the loop guard: steer at the third identical call, stop at the sixth |
| A fixed-answer question | System One (`/v1/systemone`): one token and a confidence |

Settings, in `config.toml` as a `[rigel_auto]` table (a misspelt key is an error):

```toml
[rigel_auto]
enabled = true            # master switch
expert_paging = "auto"    # auto | on | off; the same for host_cache, readahead, resident_layers,
host_cache = "auto"       #   system_one, loop_guard, tiny_sampling
readahead = "auto"
resident_layers = "auto"
system_one = "auto"
loop_guard = "auto"
tiny_sampling = "auto"
tiny_params = 100000000
ram_margin_mib = 2048     # RAM kept for the system
# moe_slots = 4000        # a number set here wins over the advisor's
# moe_cache_mib = 16000
# layer_readahead = 3
# layer_resident_mib = 8192
loop_window = 12
loop_steer_after = 3
loop_stop_after = 6
```

`on` forces a feature even where the advisor would not choose it; `off` never touches it. A serving profile's own Rigel options
(`moe_slots`, `moe_cache_mib`, `layer_readahead`, `layer_resident_mib`) always win over both.
Not measured on real models yet; disk speed is unknown to the advisor for now.

## Text tool calls on the public chat route

Setting `text_tool_calls` (default off). A model with no tool template writes a call as text; with this on, the hub's
`POST /v1/chat/completions` turns a call to a tool the request listed into a structured `tool_calls` entry
(`finish_reason: "tool_calls"`, arguments coerced to the schema), using the same reader as Misty (`src/tool_shim.rs`). Not
streamed answers only; a model's own `tool_calls`, plain answers and calls to tools not in the request are passed through
unchanged. Turn it on in `config.toml` with `text_tool_calls = true`.

## Type 44 and 45 on the CPU: profile and one change (2026-12-12)

No model of type 44 or 45 is on this machine, so there is no prompt or decode step to time. What was timed is the dot
product the decode step spends its time in: one thread, rows of 4096 weights against Q8_0 activations, 4 MB of weights per
pass (this machine's CPU, MSVC /O2, `ggml-cpu` of the CPU build). Before: Q4_0 0.039 ns per weight, **type 44 0.735, type 45 0.299**.
Type 44 was 19 times slower than Q4_0 because the scalar unpacker (`ggml_fractal64_unpack`, one table lookup per weight)
dominates; the SSSE3 dot32 reduce was not the cost.

- **Kept:** an SSSE3 unpacker for type 44 in `ggml/src/ggml-cpu/quants.c` (`ggml_fractal64_unpack_fast`: 2-bit and 1-bit planes
  merged, `pshufb` for the eight-entry table). **0.735 to 0.087 ns per weight, 8.5 times faster.** The output is
  bit-identical: a hash of the float results of 256 rows is the same before and after. `tests/test-vq3.cpp` checks 200 random
  rows against the dequantizer.
- **Tried and dropped:** the same idea for type 45 (movemask for the multiplier word). 0.299 to 0.686 ns, slower, so it was
  taken out. Type 45 stays at 0.28 ns, 7 times slower than Q4_0; its codebook lookups (three bytes per index) are the cost
  and need a different layout to help.
- **Not measured:** end-to-end tokens per second on a real type 44 model (none to load), and whether the generated tokens
  are identical; the identical dot-product results make them identical.

## Hand-over, 2026-12-12 night (Rigel and the hub)

Committed, not pushed (the owner pushes in the morning):
- ModelMistress `cbf4eea` text tool calls on `/v1/chat/completions` (setting `text_tool_calls`, default off; 21 unit tests in
  `tool_shim` and `settings` pass); `1034011` the cold-start note in `docs/rigel-absorption-plan.md` section 8.
  Earlier: `d237fd6`, `a689e38` (ModelDownloader in the hub), `a22f470` (Android).
- Rigel repo (`engines/rigel`, local, unpushed): `5edecdaee` tests for the `qwen4` pre-tokenizer name and a missing per-layer
  table; the type 44 unpacker commit is the one after it. The superproject pointer is not moved. Pushed earlier: `f0195b5ff`.
- Tests: CPU build `test-vq3` and `test-qwen4-loader` pass; hub `cargo test --lib` 1233 passed in the lead's hook run.
- Not done: the `qwen4` test was not shown to fail with the fix reverted (needs a rebuild of the library); type 45 speed;
  Tarkh 2-bit decoding (see above, needs the maker's description); the push to the local DevPlat (its secret scanner refused
  the first push; the owner decides).
