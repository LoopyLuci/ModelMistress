# moe-pager

Runs a mixture-of-experts GGUF on the CPU when its experts do not fit in memory. The core weights stay memory-mapped as
usual; expert slices are read into a fixed pool as the router asks for them, and the least recently used are dropped.

| Part | What it does |
|---|---|
| `include/`, `src/` | The pool: slots, LRU, pins, IO threads, direct reads. No ggml dependency. |
| `ggml/` | Reads the GGUF, finds the expert tensors and hooks llama.cpp's `mul_mat_id`. |
| `../patches/mm-moe-pager.patch` | The hook in llama.cpp, plus `LLAMA_NO_PREFETCH`, which stops the whole file being read at load. |
| `tests/` | `test_moe_pager` (pool behaviour) and `equivalence` (paged output against plain mmap). |

Anything the pager cannot serve (a full pool, a failed read) uses the mapped file, so it costs speed, never correctness.

## Build and check

```
cmake -S engines/moe-pager -B build -DCMAKE_BUILD_TYPE=Release -DMM_PAGER_LLAMA_DIR=<patched llama.cpp>
cmake --build build
build/test_moe_pager
GGML_CPU_TILED_MM=0 build/equivalence model.gguf 24 2048 5120    # tokens, then pool budgets in MiB
```

`equivalence` needs `GGML_CPU_TILED_MM=0`. Paged experts use llama.cpp's plain kernel; the unpaged run may use its
tiled kernel, which rounds differently, so the two are not bit-identical with it on.

## Using it

Set `use_extra_bufts = false` (repacking copies every expert into memory), set `LLAMA_NO_PREFETCH`, then call
`ModelPager::attach` before loading the model and keep the object until the context and model are freed. The Android app
does this in `llama_jni.cpp`; its switches are under Models, "Mixture-of-experts models".

## Limits

- One GGUF file; split files are not paged.
- Threads waiting for a read spin instead of sleeping.
- No prediction of the next layer's experts, and no cache-aware routing.
