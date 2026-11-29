"""CUDA -> HIP source translation.

Two engines, tried in order:
  1. hipify-clang (the real thing) when it can run: needs a CUDA SDK on disk for cuda_runtime.h.  The HIP SDK ships the
     binary but not the CUDA headers, so on a machine like this one it fails; `run_hipify_clang` returns that failure as
     evidence instead of hiding it.
  2. the built-in table translator (`translate`): text-level, for kernel strings and runtime API calls.  It is what hipify-perl
     does, narrower: names only, no AST.  Anything it cannot map stays and shows up in the report.
"""
from __future__ import annotations

import os
import re
import shutil
import subprocess
import tempfile
from dataclasses import dataclass, field

from .scan import scan, summarize

# order matters: longer / more specific first
_MAP = [
    (r"#include\s*<cuda_runtime(_api)?\.h>", "#include <hip/hip_runtime.h>"),
    (r"#include\s*<cuda\.h>", "#include <hip/hip_runtime.h>"),
    (r"#include\s*<cuda_fp16\.h>", "#include <hip/hip_fp16.h>"),
    (r"#include\s*<cuda_bf16\.h>", "#include <hip/hip_bf16.h>"),
    (r"#include\s*<cuda_fp8\.h>", "#include <hip/hip_fp8.h>"),
    (r"#include\s*<cooperative_groups\.h>", "#include <hip/hip_cooperative_groups.h>"),
    (r"#include\s*<cublas_v2\.h>", "#include <hipblas/hipblas.h>"),
    (r"#include\s*<cublasLt\.h>", "#include <hipblaslt/hipblaslt.h>"),
    (r"#include\s*<nvrtc\.h>", "#include <hip/hiprtc.h>"),
    (r"#include\s*<cub/cub\.cuh>", "#include <hipcub/hipcub.hpp>"),
    (r"\bnvcuda::wmma\b", "rocwmma"),
    (r"\bcudaError_t\b", "hipError_t"), (r"\bcudaSuccess\b", "hipSuccess"), (r"\bcudaStream_t\b", "hipStream_t"),
    (r"\bcudaEvent_t\b", "hipEvent_t"),
    (r"\bcuda(Malloc|MallocHost|MallocManaged|MallocAsync|Free|FreeHost|FreeAsync|Memcpy|MemcpyAsync|Memset|MemsetAsync|"
     r"MemcpyHostToDevice|MemcpyDeviceToHost|MemcpyDeviceToDevice|DeviceSynchronize|StreamSynchronize|StreamCreate|"
     r"StreamDestroy|EventCreate|EventRecord|EventSynchronize|EventElapsedTime|EventDestroy|GetLastError|GetErrorString|"
     r"GetDevice|SetDevice|GetDeviceCount|GetDeviceProperties|HostAlloc|HostRegister|HostUnregister|LaunchKernel|"
     r"LaunchCooperativeKernel|FuncSetAttribute|FuncGetAttributes|OccupancyMaxActiveBlocksPerMultiprocessor|"
     r"DeviceProp|MemGetInfo|DeviceReset|PeekAtLastError)\b", r"hip\1"),
    (r"\bcuModuleLoadData(Ex)?\b", "hipModuleLoadData"), (r"\bcuModuleGetFunction\b", "hipModuleGetFunction"),
    (r"\bcuLaunchKernel\b", "hipModuleLaunchKernel"), (r"\bcuModuleUnload\b", "hipModuleUnload"),
    (r"\bcuMemAlloc(_v2)?\b", "hipMalloc"), (r"\bcuMemFree(_v2)?\b", "hipFree"), (r"\bcuCtxSynchronize\b", "hipDeviceSynchronize"),
    (r"\bCUmodule\b", "hipModule_t"), (r"\bCUfunction\b", "hipFunction_t"), (r"\bCUdeviceptr\b", "hipDeviceptr_t"),
    (r"\bCUstream\b", "hipStream_t"), (r"\bCUresult\b", "hipError_t"), (r"\bCUDA_SUCCESS\b", "hipSuccess"),
    (r"\bnvrtc(CreateProgram|CompileProgram|GetProgramLog(Size)?|GetCode(Size)?|GetPTX(Size)?|DestroyProgram|Result|Program|"
     r"GetErrorString|AddNameExpression|GetLoweredName)\b", r"hiprtc\1"),
    (r"\bNVRTC_SUCCESS\b", "HIPRTC_SUCCESS"),
    (r"\bcublas(Create|Destroy|Sgemm|Dgemm|Hgemm|GemmEx|GemmStridedBatchedEx|GemmBatchedEx|SetStream|SetMathMode|Handle_t|Status_t)\b",
     lambda m: "hipblas" + m.group(1)),
    (r"\bCUBLAS_STATUS_SUCCESS\b", "HIPBLAS_STATUS_SUCCESS"),
    (r"\b__launch_bounds__\b", "__launch_bounds__"),
    (r"\bcooperative_groups::", "cooperative_groups::"),
]
_COMPILED = [(re.compile(p), r) for p, r in _MAP]


@dataclass
class PortResult:
    source: str
    engine: str                                   # "hipify-clang" | "builtin"
    replacements: dict = field(default_factory=dict)
    findings: list = field(default_factory=list)  # scan() findings on the ORIGINAL source
    unconverted: list = field(default_factory=list)
    notes: list = field(default_factory=list)

    def report(self):
        s = summarize(self.findings)
        return {"engine": self.engine, "replacements": self.replacements, "scan": s,
                "unconverted": self.unconverted, "notes": self.notes,
                "findings": [f.asdict() for f in self.findings if f.severity != "info"]}


def translate(text):
    """Table translation.  Returns (hip_text, {original: count})."""
    counts = {}
    for rx, rep in _COMPILED:
        def sub(m, rep=rep):
            new = rep(m) if callable(rep) else m.expand(rep)
            if new != m.group(0):
                counts[m.group(0)] = counts.get(m.group(0), 0) + 1
            return new
        text = rx.sub(sub, text)
    return text, counts


_LEFTOVER = re.compile(r"\b(cuda[A-Z]\w*|cu[A-Z][a-z]\w*|cublas\w*|cudnn\w*|nvrtc\w*|CUDA_\w+|__nv_\w+|nv_\w+)\b")


def find_hipify_clang():
    for cand in (os.environ.get("CUDAPORT_HIPIFY_CLANG"), shutil.which("hipify-clang"),
                 os.path.join(os.environ.get("HIP_PATH", ""), "bin", "hipify-clang.exe"),
                 "/opt/rocm/bin/hipify-clang"):
        if cand and os.path.isfile(cand):
            return cand
    return None


def run_hipify_clang(src_text, cuda_path=None, extra=(), timeout=120):
    """Run hipify-clang on `src_text`.  Returns (ok, output_or_error).  Never raises for a tool failure."""
    exe = find_hipify_clang()
    if not exe:
        return False, "hipify-clang not found"
    with tempfile.TemporaryDirectory(prefix="cudaport-") as d:
        p = os.path.join(d, "in.cu")
        open(p, "w", encoding="utf-8").write(src_text)
        cmd = [exe, p, "-o", os.path.join(d, "out.hip")]
        clang_res = None
        root = os.path.normpath(os.path.join(os.path.dirname(exe), ".."))
        for sub in ("lib/clang",):
            base = os.path.join(root, sub)
            if os.path.isdir(base):
                vs = sorted(os.listdir(base))
                if vs:
                    clang_res = os.path.join(base, vs[-1])
        if clang_res:
            cmd.append("--clang-resource-directory=" + clang_res)
        if cuda_path:
            cmd.append("--cuda-path=" + cuda_path)
        cmd += list(extra)
        try:
            r = subprocess.run(cmd, capture_output=True, text=True, timeout=timeout)
        except (OSError, subprocess.TimeoutExpired) as e:
            return False, str(e)
        out = os.path.join(d, "out.hip")
        if r.returncode == 0 and os.path.isfile(out):
            return True, open(out, encoding="utf-8").read()
        return False, (r.stderr or r.stdout).strip()[:600] + f" [exit {r.returncode}]"


def port(source, prefer_clang=False, cuda_path=None, name="source"):
    """CUDA source -> PortResult.  `prefer_clang` tries hipify-clang first (needs a CUDA SDK) and falls back."""
    findings = scan(source)
    notes = []
    if prefer_clang or cuda_path:
        ok, out = run_hipify_clang(source, cuda_path)
        if ok:
            res = PortResult(out, "hipify-clang", {}, findings)
            res.unconverted = _unconverted(out)
            return res
        notes.append("hipify-clang unavailable here, used the built-in table: " + out.splitlines()[0][:200])
    hip, counts = translate(source)
    res = PortResult(hip, "builtin", counts, findings, _unconverted(hip), notes)
    for f in findings:
        if f.severity == "blocker":
            res.notes.append(f"blocker at line {f.line} [{f.rule}]: {f.message}")
    return res


def _unconverted(text):
    seen = []
    for no, line in enumerate(text.split("\n"), 1):
        for m in _LEFTOVER.finditer(line):
            seen.append({"line": no, "token": m.group(1)})
    return seen
