# Survey: what to adopt, what to write (2026-11-28)

Machine: Windows 10, RX 7900 XTX (gfx1100, wave32, 24 GB), no NVIDIA GPU, no CUDA SDK. "Probed" means a command was run
here; "reported" means a web search result or documentation, not run here.

## Found on this machine (probed)

| Item | Result |
|---|---|
| HIP SDK for Windows | **Installed**, 7.2 (`HIP_PATH=C:\Program Files\AMD\ROCm\7.2\`): `hipcc`, `hipify-clang.exe`, `hiprtc0702.dll`, `amdhip64_7.dll`, hipblas/hipblaslt/hipfft/hiprand/hipsolver/hipsparse DLLs. `hipInfo` sees the 7900 XTX, gfx1100, warpSize 32, 64 KB LDS, `cooperativeLaunch: 0`. Nothing was installed for this work. |
| ROCm PyTorch for Windows | **Installed** in the `X:\Dev\python312` interpreter: `torch 2.9.1+rocm7.2.1`, `torch.cuda.is_available()` is True, device `AMD Radeon RX 7900 XTX`, `gcnArchName='gfx1100'`. Brings the `rocm-sdk-core 7.2.1` wheel with its own `amdhip64_7.dll` / `hiprtc0702.dll`. |
| `hipify-clang` | Binary present but **does not run here**: with no CUDA SDK it stops at `cannot find CUDA installation` / `cannot find libdevice for sm_52`; with `-nocudainc` it crashes (0xC0000005) on `#include <cuda_runtime.h>`. `hipify-perl` is not shipped in the Windows SDK. |
| `nvcc`, CUDA SDK | Absent (no `CUDA_PATH`). |
| Vulkan SDK 1.4.357 | `glslc`, `glslangValidator`, `slangc`, `spirv-val`, `spirv-dis`, `spirv-cross`, `spirv-opt` present; `vulkaninfo` works; GPU is a Vulkan device. |
| Python Vulkan binding, CuPy, Triton, ZLUDA, SCALE | None installed. |
| `engines/llama.cpp` | Submodule not checked out in this worktree, so ggml-vulkan was not inspected here. |

## Tool by tool

| Tool | Verdict for a 7900 XTX on Windows | Adopt? |
|---|---|---|
| **HIP SDK 7.2 (hipcc, hiprtc)** | Works. Compiled and ran unmodified CUDA kernels on gfx1100 through hiprtc in this work. | **Adopt**: it is the compile and run layer (`cudaport.shim`). |
| **hipify-clang** | Accurate AST translation, but needs a full CUDA SDK on disk for the headers. Not available here. | Adopt as an optional engine (`port --clang`, auto-detected, failure reported); fall back to the built-in table. |
| **hipify-perl** | Pure regex, would work, but is not in the Windows SDK. Equivalent table is built in (`cudaport.hipify.translate`). | Replaced by the built-in table. |
| **ZLUDA** | Runs CUDA *binaries* (PTX) on AMD through HIP. Reported: Windows handling improved in 2025/26, llama.cpp works, but project lost commercial funding and the validated Windows setups name RDNA4 (gfx1200), not gfx1100. Needs the original binaries/PTX, and a project that loads *NVRTC source* at run time would also need NVRTC, which is NVIDIA's. Reported licence concern for running CUDA binaries on non-NVIDIA hardware. | **Not adopted.** Source-level port gives bit-exact results here without it. |
| **SCALE (Spectral Compute)** | Compiles CUDA source for AMD; reported gfx1100 supported (Linux). No Windows support found in the sources I could reach. | **Not usable on Windows**; worth watching. |
| **Triton on ROCm** | `triton-windows` (community, now under triton-lang) reported stable for recent AMD consumer GPUs, RDNA3 with one known issue; PyTorch for Windows bundles one. Useful only if a kernel is rewritten in Triton; it does not read CUDA C. | Not in the pipeline; an option for a rewrite. |
| **CuPy / `RawModule`** | CuPy has a ROCm build (Linux). No Windows ROCm wheel found. Its NVRTC `RawModule` role is what `cudaport.shim` provides here directly over hiprtc. | Replaced by the shim. |
| **hiprtc + HIP module API** | Probed: works through `ctypes` from any Python (SDK DLLs or the PyTorch wheel's DLLs). | **The runtime shim.** |
| **shaderc/glslang/Slang, SPIR-V** | Present. Compute GLSL compiles to validated SPIR-V; fp16/int8 storage extensions accepted. | **Adopt** for the Vulkan route (`cudaport.vulkan`). |
| **ggml Vulkan backend** | Not inspected here (submodule absent). From upstream: it is the Vulkan path for llama.cpp, with its own quantised mat-vec/mat-mul shaders (including 5-bit K-quants) and wave32 tuning for RDNA3. It runs ggml-format models, not arbitrary CUDA kernels. | **Adopt for GGUF models** (ModelMistress already serves GGUF models this way). A custom kernel such as a 5-bit decode would have to become a ggml shader. |

## Consequences for the design

1. The run layer is HIP via hiprtc, because that is what is actually present and fast on this card. Vulkan is a
   compile-and-validate path plus ggml for ready-made models.
2. The translation layer cannot depend on hipify-clang here; the built-in table covers runtime/driver/NVRTC/cuBLAS names
   and headers, and a static scanner reports what no table can fix (inline PTX, mma, cooperative groups, wave64 assumptions).
3. Parity is the safety net: no NVIDIA GPU here, so references are CPU maths (numpy) or recordings of CUDA outputs.

Sources for the reported rows: [Phoronix on ZLUDA](https://phoronix.com/news/zluda-q4-2025-report),
[Phoronix, ZLUDA v6](https://phoronix.com/news/ZLUDA-6-Released), [Tom's Hardware, SCALE](https://www.tomshardware.com/tech-industry/new-scale-tool-enables-cuda-applications-to-run-on-amd-gpus),
[triton-windows](https://github.com/woct0rdho/triton-windows),
[AMD HIP SDK system requirements](https://rocm.docs.amd.com/projects/radeon-ryzen/en/docs-7.2.1/docs/shared/hipsdk/reference/system-requirements.html).
