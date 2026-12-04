"""Static scan of CUDA source for constructs that do not port mechanically.  Pure Python, no GPU, no SDK.

Every rule has a severity:
  blocker  the code cannot compile or run on AMD as written; a human rewrite is needed (inline PTX, mma.sync, ...)
  warn     compiles, but behaviour or speed can differ (warp size 32 assumptions, 32-bit shuffle masks, ...)
  info     handled by the shim or by hipify; listed so nothing is silent
"""
from __future__ import annotations

import re
from dataclasses import dataclass, asdict

# (id, severity, regex, message, handled_by)
_RULES = [
    ("inline-ptx", "blocker", r"\basm\s*(?:volatile)?\s*\(", "inline PTX/asm: no AMD equivalent; rewrite with HIP intrinsics or GCN asm", None),
    ("tensor-core-wmma", "blocker", r"nvcuda::wmma|\bwmma::|\bmma\.sync|\bldmatrix\b|\bmma_sync\b",
     "tensor-core wmma/mma: map to rocWMMA or __builtin_amdgcn_wmma_* (gfx11: 16x16x16, wave32)", None),
    ("cooperative-groups", "blocker", r"cooperative_groups|\bthis_thread_block\s*\(|\bcg::|\bgrid\.sync\s*\(|cooperative_launch",
     "cooperative groups: HIP supports a subset; grid.sync needs hipLaunchCooperativeKernel (cooperativeLaunch=0 on gfx1100 here)", None),
    ("async-copy", "blocker", r"cp\.async|__pipeline_|cuda::barrier|cuda::pipeline|__nanosleep|cluster_dims|\bTMA\b",
     "Ampere/Hopper async copy, barriers or clusters: no HIP equivalent; rewrite", None),
    ("dynamic-parallelism", "blocker", r"__global__[^{;]*\{[^}]*<<<", "kernel launch inside a kernel (dynamic parallelism) is unsupported on HIP", None),
    ("cublas", "warn", r"\bcublas\w*|cublasLt\w*", "cuBLAS call: hipblas / hipblaslt (installed in the HIP SDK)", "hipify"),
    ("cudnn", "blocker", r"\bcudnn\w*", "cuDNN call: MIOpen is not shipped in the Windows HIP SDK; use torch/ROCm ops instead", None),
    ("cusparse-cufft-curand", "warn", r"\bcusparse\w*|\bcufft\w*|\bcurand\w*", "cuSPARSE/cuFFT/cuRAND: hipsparse/hipfft/hiprand", "hipify"),
    ("nccl", "warn", r"\bnccl\w*", "NCCL: RCCL is not available on Windows", None),
    ("cub-thrust", "warn", r"\bcub::|#include\s*<cub/|\bthrust::", "CUB/Thrust: hipcub/rocThrust (header-only; headers ship in the SDK include dir)", "hipify"),
    ("warp-size-32", "warn", r"\bwarpSize\b|%\s*32\b|&\s*31\b|>>\s*5\b|\blane\s*\+\s*32\b|\bWARP_SIZE\b|\blane\b[^;\n]*\b32\b",
     "assumes a 32-wide warp: right for gfx10/11 (wave32, the 7900 XTX), wrong for gfx9/CDNA (wave64)", None),
    ("shfl-mask-32bit", "info", r"__(shfl|shfl_up|shfl_down|shfl_xor|ballot|any|all)_sync\s*\(",
     "*_sync with a 32-bit mask: HIP 7.x static_asserts a 64-bit mask; the shim widens it", "shim"),
    ("syncwarp", "info", r"\b__syncwarp\s*\(|\b__activemask\s*\(|\b__match_(any|all)_sync", "warp sync / active mask: HIP has __syncwarp (wave-wide); masks are 64-bit", "shim"),
    ("reduce-sync", "warn", r"\b__reduce_(add|min|max|and|or|xor)_sync", "warp reduce intrinsics (sm_80+): no HIP equivalent; use a shuffle tree", None),
    ("cache-hint-ld-st", "info", r"\b__(ldg|ldcs|ldcg|ldca|ldcv|ldlu|stcs|stcg|stwb)\s*\(", "cache-hint load/store: __ldg exists in HIP; the others map to plain accesses in the shim", "shim"),
    ("byte-perm-funnel", "info", r"\b__(byte_perm|funnelshift_[lr]c?|dp4a|dp2a\w*|popc|clz|ffs|brev)\s*\(", "bit intrinsic: HIP provides it (check semantics with a parity test)", "hip"),
    ("half-intrinsics", "info", r"\b__(h\w+2|half2?|float2half\w*|half2float|hmul|hadd|hsub)\b|cuda_fp16", "half/half2 intrinsics: hip_fp16.h covers most; bit-pattern tricks need a parity test", "hipify"),
    ("half2-minmax", "warn", r"__h(min|max)2(_nan)?", "__hmin2/__hmax2: missing in hiprtc 7.2 (found by compiling); clamp per half through float", None),
    ("half2-minmax", "warn", r"\b__h(min|max)2(_nan)?\b", "__hmin2/__hmax2: missing in hiprtc 7.2 (found by compiling); clamp per half through float", None),
    ("fp8", "warn", r"cuda_fp8|__nv_fp8|__nv_cvt_\w*fp8", "FP8 types/conversions: gfx1100 has no FP8 hardware; software conversion only (gfx942/gfx12 differ)", None),
    ("fp8-software-decode", "info", r"\be4m3\b|\be5m2\b", "hand-written FP8 decode: plain arithmetic, portable", None),
    ("bf16", "info", r"cuda_bf16|__nv_bfloat16|__bfloat16", "bf16 types: hip_bf16.h", "hipify"),
    ("threadfence", "info", r"\b__threadfence(_block|_system)?\s*\(", "memory fence: HIP supports it; last-block-done patterns need a stress test", "hip"),
    ("atomics-64-float", "warn", r"\batomicAdd\s*\(\s*\(?(double|unsigned long long)|\batomicCAS\s*\(\s*\(?unsigned long long", "64-bit/double atomics: supported on gfx11, slower and may need -munsafe-fp-atomics", None),
    ("texture-surface", "warn", r"\btex[123]D\w*|\bcudaTextureObject_t|\bsurf[123]D\w*", "texture/surface objects: HIP texture support is partial", "hipify"),
    ("device-api-calls", "info", r"\b(cuda|cu|nvrtc)[A-Z]\w+\s*\(", "CUDA runtime/driver/NVRTC API call: hipify maps cudaX->hipX, cuX->hipX, nvrtcX->hiprtcX", "hipify"),
    ("launch-bounds-minblocks", "info", r"__launch_bounds__\s*\(\s*[^,)]+,\s*[^)]+\)", "min-blocks argument of __launch_bounds__ means something different in HIP (min waves per EU)", None),
    ("sm-version-guard", "warn", r"__CUDA_ARCH__|__CUDACC_VER_MAJOR__|\bsm_\d\d\b", "compute-capability guard: the AMD build takes the fallback branch; check which one", None),
    ("shared-mem-size", "warn", r"extern\s+__shared__|__shared__\s+[^;]*\[\s*(\d+)\s*\]", "shared memory (LDS): 64 KB per block on gfx1100, check the kernel's total", None),
]

_COMPILED = [(i, s, re.compile(r), m, h) for i, s, r, m, h in _RULES]
_STRIP = re.compile(r"//[^\n]*|/\*.*?\*/", re.S)


@dataclass
class Finding:
    rule: str
    severity: str
    line: int
    text: str
    message: str
    handled_by: str | None

    def asdict(self):
        return asdict(self)


def scan(source: str):
    """Findings for `source`, ordered by line.  Comments are blanked (line numbers kept) before matching."""
    blank = _STRIP.sub(lambda m: re.sub(r"[^\n]", " ", m.group(0)), source)
    lines = blank.split("\n")
    raw = source.split("\n")
    out = []
    for no, line in enumerate(lines, 1):
        for rid, sev, rx, msg, by in _COMPILED:
            if rx.search(line):
                out.append(Finding(rid, sev, no, raw[no - 1].strip()[:160], msg, by))
    return out


def summarize(findings):
    by = {"blocker": 0, "warn": 0, "info": 0}
    rules = {}
    for f in findings:
        by[f.severity] += 1
        rules.setdefault(f.rule, 0)
        rules[f.rule] += 1
    return {"counts": by, "rules": rules, "portable_as_is": by["blocker"] == 0}


def render_text(findings, name="source"):
    s = summarize(findings)
    lines = [f"{name}: {s['counts']['blocker']} blocker, {s['counts']['warn']} warn, {s['counts']['info']} info"]
    for f in findings:
        if f.severity != "info":
            lines.append(f"  {f.severity.upper():7} {name}:{f.line} [{f.rule}] {f.message}\n          {f.text}")
    seen = {f.rule for f in findings if f.severity == "info"}
    if seen:
        lines.append("  info: " + ", ".join(sorted(seen)))
    return "\n".join(lines)
