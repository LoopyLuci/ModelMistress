# Running ModelMistress on Omarchy with the AMD eGPU (Vulkan)

How to build ModelMistress with a Vulkan backend and serve strong GGUF models
on an AMD RX 5600 (6 GB) eGPU on Omarchy, and how to record the setup.

## Requirements

- Omarchy (Arch-based), glibc-based.
- `gcc` / `g++` toolchain, `cmake` + `ninja` (or `make`), `git`, `curl`, `python3`
- The Vulkan SDK (`vulkan.h` + `SPIRV-Headers`) installed under `$HOME/.local/share/vulkansdk`.
  On Omarchy: your `PKG_CONFIG_PATH` should include the SDK's `lib/pkgconfig`, and the ICD loader
  entry goes under `/usr/share/vulkan/icd.d/` (see `usr/share/vulkan/icd.d/radeon_icd.json`).
- The RX 5600 eGPU attached (AMDGPU driver).

## 1. Rebuild `model-mistress` with the Vulkan backend

From the `model-mistress-src` checkout:

```sh
cargo build --release --features bundled-engine
```

The bundled engine build reads:

- `MM_GGML_BACKEND=vulkan`
- `MM_CMAKE_ARGS='-DCMAKE_CXX_STANDARD=17 -DCMAKE_CXX_STANDARD_REQUIRED=ON -DCMAKE_C_COMPILER=gcc -DCMAKE_CXX_COMPILER=g++ -DCMAKE_CXX_FLAGS=-I<VULKAN_SDK>/include -DCMAKE_C_FLAGS=-I<VULKAN_SDK>/include -DLLAMA_ALL_WARNINGS=OFF'`

`MM_GGML_BACKEND=vulkan` is the default, so `cargo build --release --features bundled-engine`
already builds the Vulkan-capable `llama-server` (bundled to `<home>/engines/bundled/<hash>/llama-server`).

## 2. Hub configuration (`~/.local/share/ModelMistress/config.toml`)

The single hub is the systemd user service `model-mistress.service`
(ExecStart: `~/.local/bin/model-mistress serve --home ~/.local/share/ModelMistress`).

`config.toml` is the hub's home config. Key settings for a 6 GB RX 5600:

```toml
# Root-level engine settings (must sit at the ROOT of the file, before any [table]
# header, otherwise TOML nests them inside the last [profiles.x] and they are dropped).
max_loaded = 1          # keep one model resident in VRAM (6 GB can't hold two ~5 GB Q4 models)
gpu_fallback = true     # on a GPU OOM/driver crash, retry that load on the CPU instead of failing

[serving]
# Offload ALL model layers to the GPU: 999 = as many as fit.
gpu_layers = 999
# Keep ONE model resident at a time (6 GB VRAM can't hold two ~5 GB Q4 models at once).
parallel = 1
# Context tokens per request. 4096 is what fits a 6 GB card for a 9 B model at 999 layers.
ctx_size = 4096

# Per-model profiles (they win over `[serving]`).
[profiles."unsloth/Qwen3.5-9B-GGUF:Q4_K_M"]
gpu_layers = 999

[profiles."Qwen/Qwen3-8B-GGUF:Q4_K_M"]
gpu_layers = 999

# GPU memory bookkeeping (adjust for your card, e.g. 6 GB RX 5600).
vram_reserve_mib = 512   # reserve a little for the driver/desktop; 2048 would starve a 6 GB card
vram_margin_mib = 768
vram_guard = true
```

Notes:
- `hf_token` (Hugging Face access token, read scope) may be set here so gated repos
  (`model.pull`) work without extra env. Do not commit a real token: keep the value in
  `~/.local/share/ModelMistress/config.toml` (it is already gitignored-style redacted) or export it as
  `HF_TOKEN` in the hub's systemd environment instead.
- `gpu_fallback=true` makes the hub retry a load on the CPU if the GPU runs out of memory,
  so a long-context load never hard-fails.

## 3. Install the models

Pull the GGUF files (Gated repos need `HF_TOKEN` exported first):

```sh
export HF_TOKEN=...
export PATH="$HOME/.local/bin:$PATH"

model-mistress model.pull unsloth/Qwen3.5-9B-GGUF:Q4_K_M   # coding + fast general
model-mistress model.pull Qwen/Qwen3-8B-GGUF:Q4_K_M         # thinking / reasoning
```

Both load inside the single hub (systemd user service `model-mistress.service`).
On a 6 GB card the 9 B model sits **partially on Vulkan GPU + CPU** (`placement: partial`,
see the server log) and `gpu_fallback=true` keeps it alive if the driver hiccups.

## 4. Verify

```sh
model-mistress service.status      # llama built-in engine reports: "81ff0cab0 (vulkan)"
model-mistress model.list          # both GGUF models are registered
model-mistress model.loaded        # both running (GPU + CPU split)
curl -s http://127.0.0.1:<port>/v1/chat/completions -d '{"model": "<id>", "prompt": "hi"}' | head
```

## 5. Rebuild instructions (one script)

See `ci/build-vulkan-omarchy.sh` (kept here, or mirrored in `~/dotfiles`).

## Models used in this install

| Role | Model | Quant | Size |
|---|---|---|---|
| Coding + fast general | `unsloth/Qwen3.5-9B-GGUF:Q4_K_M` | Q4_K_M | ~5.7 GB |
| Thinking | `Qwen/Qwen3-8B-GGUF:Q4_K_M` | Q4_K_M | ~5.0 GB |

Both are run with `gpu_layers = 999` (as many layers on the GPU as fit) under
`max_loaded = 1` and `gpu_fallback = true`.
