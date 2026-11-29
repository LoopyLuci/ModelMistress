# cuda-port

CUDA to HIP/ROCm (and Vulkan) porting framework for ModelMistress. Python 3.9+, numpy; no GPU needed to import or to run most tests.
Read `docs/survey.md` for what was adopted and why, and `docs/q5route-example.md` for a worked example (5-bit weight decode and expert routing, original code).

| Stage | Module | What it does |
|---|---|---|
| Extract | `cudaport.extract` | NVRTC source strings out of `.py` (AST), kernel fragments out of `.patch` |
| Scan | `cudaport.scan` | Flags what does not port mechanically: inline PTX, wmma/mma, cooperative groups, cuDNN (blockers); wave32 assumptions, cuBLAS, FP8, `__hmax2` (warnings); handled constructs (info) |
| Hipify | `cudaport.hipify` | hipify-clang when it can run (needs a CUDA SDK), else a built-in table for runtime/driver/NVRTC/cuBLAS names and headers; report of replacements and leftovers |
| Shim | `cudaport.shim` | NVRTC-style source to hiprtc, loaded with the HIP module API through ctypes. Prelude widens 32-bit `*_sync` masks, maps `__ldcs`/`__ldcg`; NVRTC options translated, drops are listed. Accepts torch tensors as arguments |
| Parity | `cudaport.parity` | `compare` with abs/rel/ULP/exact tolerances, NaN/Inf rules, bad-element report; `Recording` stores CUDA-run outputs (.npz + kernel sha256) for machines without NVIDIA |
| Vulkan | `cudaport.vulkan` | GLSL/Slang to SPIR-V with the SDK tools, plus validation; CUDA to GLSL cheat-sheet. Compile only, no dispatch |

## Use

Run from `tools/cuda-port`. Needs numpy and pytest; the GPU tests need a HIP SDK (hiprtc and amdhip64) and a device.

```bash
python -m cudaport doctor                          # HIP runtime, hipify-clang (and why it fails), Vulkan tools
python -m cudaport scan  kernels.py                # or a .cu or a .patch; --json for machines
python -m cudaport port  kernels.py -o out.hip --report report.json
python -m cudaport compile examples/q5route/kernels/expert_route.cu --define MAX_EXPERTS=512
python -m cudaport vulkan examples/q5route/vulkan/q5_decode.comp
python -m pytest tests examples/q5route/tests      # CPU tests always; GPU tests when a HIP device is found
```

From Python:

```python
from cudaport.shim import HipRuntime
rt = HipRuntime.load()                               # CUDAPORT_ARCH overrides gfx1100; CUDAPORT_NO_HIP=1 disables
mod = rt.load_module(rt.compile(cuda_source, "k.cu", defines={"R": 4}, nvrtc_options=["--gpu-architecture=compute_80"]))
mod.function("router_logits").launch((128,), (32,), [d_x, d_w, d_logits, 512, 128])   # DeviceBuffer, torch tensor, int, float
```

New port, in order: `scan` it; `compile` it through the shim unchanged; write a numpy reference and compare with
`parity.compare`; record CUDA outputs (`Recording`) wherever an NVIDIA GPU exists; only then optimise.

## Tests

`tests/` (framework) and `examples/q5route/tests/` (the example kernels): 52 tests, 33 without a GPU. On the 7900 XTX all 52 pass.
Not covered: the CUDA originals (no NVIDIA GPU), Vulkan dispatch, wave64 hardware.

## Limits

Windows SDK ships no hipify-perl and its hipify-clang needs a CUDA SDK, so the built-in table is a text-level translator
(names, headers), not an AST one. The scanner is regex-based and may over- or under-report. The runtime launches on the null stream.
