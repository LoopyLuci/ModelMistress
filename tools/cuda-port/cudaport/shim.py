"""Runtime-compilation shim: NVRTC-style CUDA source -> hiprtc -> HIP module API (ctypes, no GPU needed to import).

* `PRELUDE` is prepended to CUDA kernel source so that CUDA-only spellings (`__ldcs`, `__byte_perm` on old HIP, ...) resolve.
* `translate_options` maps NVRTC options (`--gpu-architecture=compute_80`, `-default-device`) to hiprtc options.
* `HipRuntime` / `Module` / `DeviceBuffer` load the HIP runtime DLL and run kernels.  They raise `HipUnavailable` when no
  HIP runtime or device exists, so callers (and tests) can skip cleanly.
"""
from __future__ import annotations

import ctypes
import os
import re
import sys
from dataclasses import dataclass, field

import numpy as np

PRELUDE = r"""
// ---- cudaport prelude: CUDA spellings that HIP lacks or spells differently -------------------------------------
#include <hip/hip_runtime.h>
#ifndef CUDAPORT_PRELUDE
#define CUDAPORT_PRELUDE 1
// __ldcg = "cache at L2, bypass L1": the point is coherence with other blocks' writes (last-block-done reductions).
// On AMD the faithful spelling is an agent-scope atomic load; vector types fall back to a plain load.
template <class T> __device__ inline T __cudaport_ldcg(const T* p) { return *p; }
template <> __device__ inline int __cudaport_ldcg<int>(const int* p) { return __hip_atomic_load(p, __ATOMIC_RELAXED, __HIP_MEMORY_SCOPE_AGENT); }
template <> __device__ inline unsigned __cudaport_ldcg<unsigned>(const unsigned* p) { return __hip_atomic_load(p, __ATOMIC_RELAXED, __HIP_MEMORY_SCOPE_AGENT); }
template <> __device__ inline float __cudaport_ldcg<float>(const float* p) { return __hip_atomic_load(p, __ATOMIC_RELAXED, __HIP_MEMORY_SCOPE_AGENT); }
#define __ldcg(p) __cudaport_ldcg(p)
// cache-hint loads/stores: plain loads on AMD (the hint has no gfx11 equivalent worth emulating)
#define __ldcs(p) (*(p))
#define __ldca(p) (*(p))
#define __ldcv(p) (*(p))
#define __ldlu(p) (*(p))
#define __stcs(p, v) (*(p) = (v))
#define __stcg(p, v) (*(p) = (v))
#define __stwb(p, v) (*(p) = (v))
// HIP >= 7 static_asserts that a *_sync mask is 64 bits wide ("implicitly promoting a smaller integer is almost always
// an error"); CUDA code passes 32-bit masks.  Widen them (the high half is zero: correct for wave32, gfx10/11).
#define __shfl_sync(m, ...) __shfl_sync((unsigned long long)(m), __VA_ARGS__)
#define __shfl_up_sync(m, ...) __shfl_up_sync((unsigned long long)(m), __VA_ARGS__)
#define __shfl_down_sync(m, ...) __shfl_down_sync((unsigned long long)(m), __VA_ARGS__)
#define __shfl_xor_sync(m, ...) __shfl_xor_sync((unsigned long long)(m), __VA_ARGS__)
#define __ballot_sync(m, p) __ballot_sync((unsigned long long)(m), (p))
#define __any_sync(m, p) __any_sync((unsigned long long)(m), (p))
#define __all_sync(m, p) __all_sync((unsigned long long)(m), (p))
#ifndef __CUDA_ARCH__
#define __CUDA_ARCH__ 0
#endif
#endif
// ----------------------------------------------------------------------------------------------------------------
"""

_INCLUDES = {"cuda_fp16.h": "hip/hip_fp16.h", "cuda_bf16.h": "hip/hip_bf16.h", "cuda_fp8.h": "hip/hip_fp8.h",
             "cuda_runtime.h": "hip/hip_runtime.h", "cuda.h": "hip/hip_runtime.h", "cuda_runtime_api.h": "hip/hip_runtime.h",
             "cooperative_groups.h": "hip/hip_cooperative_groups.h"}
_INC_RE = re.compile(r'#\s*include\s*[<"]([\w./]+)[>"]')


def rewrite_includes(source):
    """NVRTC resolves cuda_fp16.h itself; hiprtc needs the hip/ spelling.  Only the header names change."""
    return _INC_RE.sub(lambda m: f"#include <{_INCLUDES[m.group(1)]}>" if m.group(1) in _INCLUDES else m.group(0), source)


_ARCH_RE = re.compile(r"^--?(gpu-architecture|arch)=(?:compute|sm|lto)_\d+[a-z]?$")


def translate_options(options, offload_arch="gfx1100"):
    """NVRTC options -> hiprtc options.  Returns (options, dropped) so nothing disappears silently."""
    out, dropped = [f"--offload-arch={offload_arch}"], []
    for o in options:
        if _ARCH_RE.match(o) or o in ("-default-device", "--device-as-default-execution-space", "-rdc=true"):
            dropped.append(o)
        elif o.startswith(("--std=", "-std=", "-D", "-I", "--include-path=", "-O", "--use_fast_math", "-ffast-math")):
            out.append("-ffast-math" if o == "--use_fast_math" else o)
        elif o.startswith("--fmad="):
            out.append("-ffp-contract=" + ("fast" if o.endswith("true") else "off"))
        elif o.startswith("--maxrregcount") or o.startswith("-maxrregcount"):
            dropped.append(o)  # no hiprtc equivalent; use __launch_bounds__
        else:
            dropped.append(o)
    return out, dropped


class HipUnavailable(RuntimeError):
    pass


class HipError(RuntimeError):
    pass


def _wheel_bin():
    """bin dir of the ROCm SDK python wheel (the amdhip64 that ROCm PyTorch for Windows loads), if installed."""
    import importlib.util
    try:
        spec = importlib.util.find_spec("_rocm_sdk_core")
    except (ImportError, ValueError):
        return None
    if spec and spec.submodule_search_locations:
        b = os.path.join(list(spec.submodule_search_locations)[0], "bin")
        return b if os.path.isdir(b) else None
    return None


def _candidate_bins():
    # inside a process that already imported torch, share torch's HIP runtime (one context, tensors usable as arguments)
    if "torch" in sys.modules and _wheel_bin():
        yield _wheel_bin()
    for var in ("CUDAPORT_HIP_BIN", "HIP_PATH", "ROCM_PATH"):
        v = os.environ.get(var)
        if v:
            yield os.path.join(v, "bin") if var != "CUDAPORT_HIP_BIN" else v
    yield r"C:\Program Files\AMD\ROCm\7.2\bin"
    yield "/opt/rocm/lib"


def _find(bin_dir, stems):
    try:
        names = os.listdir(bin_dir)
    except OSError:
        return None
    for stem in stems:
        for n in sorted(names, reverse=True):
            if n.lower().startswith(stem) and n.lower().endswith((".dll", ".so")):
                if stem == "hiprtc" and "builtins" in n.lower():
                    continue
                return os.path.join(bin_dir, n)
    return None


@dataclass
class HipRuntime:
    hip: ctypes.CDLL
    rtc: ctypes.CDLL
    bin_dir: str
    arch: str = "gfx1100"
    include_dir: str = ""

    @classmethod
    def load(cls):
        if os.environ.get("CUDAPORT_NO_HIP"):
            raise HipUnavailable("CUDAPORT_NO_HIP is set")
        for b in _candidate_bins():
            hip_p = _find(b, ("amdhip64",))
            rtc_p = _find(b, ("hiprtc",))
            if hip_p and rtc_p:
                if sys.platform == "win32":
                    os.add_dll_directory(b)
                try:
                    hip, rtc = ctypes.CDLL(hip_p), ctypes.CDLL(rtc_p)
                except OSError as e:
                    raise HipUnavailable(f"cannot load {hip_p}: {e}") from e
                n = ctypes.c_int(0)
                if hip.hipGetDeviceCount(ctypes.byref(n)) != 0 or n.value < 1:
                    raise HipUnavailable("HIP runtime loaded but no device found")
                inc = os.path.normpath(os.path.join(b, "..", "include"))
                rt = cls(hip, rtc, b, include_dir=inc)
                rt.arch = rt.device_arch()
                return rt
        raise HipUnavailable("no HIP runtime (amdhip64 + hiprtc) found; set HIP_PATH")

    def check(self, code, what):
        if code != 0:
            buf = self.hip.hipGetErrorString
            buf.restype = ctypes.c_char_p
            raise HipError(f"{what} failed: {code} {buf(code).decode() if code else ''}")

    def device_arch(self, dev=0):
        """Offload arch for hiprtc: CUDAPORT_ARCH if set, else gfx1100 (RX 7900 XTX).  hipDeviceProp is a version-
        dependent struct, so the arch is not read from it; check `hipInfo` / `amdgpu-arch` on other cards."""
        return os.environ.get("CUDAPORT_ARCH", "gfx1100")

    def sync(self):
        self.check(self.hip.hipDeviceSynchronize(), "hipDeviceSynchronize")

    def compile(self, source, name="kernel.cu", options=(), defines=None, prelude=True, nvrtc_options=()):
        """Compile CUDA-style source to a code object (bytes).  `defines` become -DNAME=value like the NVRTC options the
        original loader passed."""
        extra, dropped = translate_options(list(nvrtc_options), self.arch)
        opts = extra + list(options) + [f"-D{k}={v}" for k, v in (defines or {}).items()]
        opts += ["-I" + self.include_dir]
        source = rewrite_includes(source)
        src = (PRELUDE + source) if prelude else source
        prog = ctypes.c_void_p()
        self.check(self.rtc.hiprtcCreateProgram(ctypes.byref(prog), src.encode(), name.encode(), 0, None, None), "hiprtcCreateProgram")
        arr = (ctypes.c_char_p * len(opts))(*[o.encode() for o in opts])
        rc = self.rtc.hiprtcCompileProgram(prog, len(opts), arr)
        n = ctypes.c_size_t()
        self.rtc.hiprtcGetProgramLogSize(prog, ctypes.byref(n))
        log = ctypes.create_string_buffer(n.value + 1)
        self.rtc.hiprtcGetProgramLog(prog, log)
        if rc != 0:
            raise CompileError(log.value.decode(errors="replace"), opts, dropped)
        self.rtc.hiprtcGetCodeSize(prog, ctypes.byref(n))
        code = ctypes.create_string_buffer(n.value)
        self.rtc.hiprtcGetCode(prog, code)
        self.rtc.hiprtcDestroyProgram(ctypes.byref(prog))
        return CodeObject(code.raw, log.value.decode(errors="replace"), opts, dropped)

    def load_module(self, code):
        mod = ctypes.c_void_p()
        self.check(self.hip.hipModuleLoadData(ctypes.byref(mod), code.data), "hipModuleLoadData")
        return Module(self, mod)

    def malloc(self, nbytes):
        p = ctypes.c_void_p()
        self.check(self.hip.hipMalloc(ctypes.byref(p), ctypes.c_size_t(max(1, nbytes))), "hipMalloc")
        return DeviceBuffer(self, p, nbytes)

    def to_device(self, arr):
        arr = np.ascontiguousarray(arr)
        buf = self.malloc(arr.nbytes)
        self.check(self.hip.hipMemcpy(buf.ptr, arr.ctypes.data_as(ctypes.c_void_p), ctypes.c_size_t(arr.nbytes), 1), "hipMemcpyHtoD")
        return buf

    def zeros(self, shape, dtype):
        a = np.zeros(shape, dtype)
        return self.to_device(a), a

    def to_host(self, buf, shape, dtype):
        out = np.empty(shape, dtype)
        self.check(self.hip.hipMemcpy(out.ctypes.data_as(ctypes.c_void_p), buf.ptr, ctypes.c_size_t(out.nbytes), 2), "hipMemcpyDtoH")
        return out


class CompileError(RuntimeError):
    def __init__(self, log, options, dropped):
        super().__init__(f"hiprtc compile failed:\n{log}")
        self.log, self.options, self.dropped = log, options, dropped


@dataclass
class CodeObject:
    data: bytes
    log: str
    options: list
    dropped_options: list = field(default_factory=list)


@dataclass
class DeviceBuffer:
    rt: HipRuntime
    ptr: ctypes.c_void_p
    nbytes: int

    def free(self):
        if self.ptr:
            self.rt.hip.hipFree(self.ptr)
            self.ptr = None


class Module:
    def __init__(self, rt, handle):
        self.rt, self.handle = rt, handle

    def function(self, name):
        f = ctypes.c_void_p()
        self.rt.check(self.rt.hip.hipModuleGetFunction(ctypes.byref(f), self.handle, name.encode()), f"hipModuleGetFunction({name})")
        return Function(self.rt, f, name)


class Function:
    def __init__(self, rt, handle, name):
        self.rt, self.handle, self.name = rt, handle, name

    def launch(self, grid, block, args, shared=0):
        """args: DeviceBuffer -> pointer; bool/int -> int32; np.int64 -> int64; float -> float32; np scalars keep their type."""
        keep, ptrs = [], []
        for a in args:
            if isinstance(a, DeviceBuffer):
                c = ctypes.c_void_p(a.ptr.value)
            elif hasattr(a, "data_ptr"):  # torch tensor on the HIP device
                c = ctypes.c_void_p(a.data_ptr())
            elif isinstance(a, (bool, int)):
                c = ctypes.c_int(int(a))
            elif isinstance(a, float):
                c = ctypes.c_float(a)
            elif isinstance(a, np.generic):
                c = {1: ctypes.c_int8, 2: ctypes.c_int16, 4: ctypes.c_int32, 8: ctypes.c_int64}[a.itemsize](int(a)) \
                    if a.dtype.kind in "iu" else (ctypes.c_float(float(a)) if a.itemsize == 4 else ctypes.c_double(float(a)))
            else:
                raise TypeError(f"unsupported kernel argument {type(a)}")
            keep.append(c)
            ptrs.append(ctypes.cast(ctypes.pointer(c), ctypes.c_void_p))
        arr = (ctypes.c_void_p * len(ptrs))(*[p.value for p in ptrs])
        g, b = (tuple(grid) + (1, 1))[:3], (tuple(block) + (1, 1))[:3]
        self.rt.check(self.rt.hip.hipModuleLaunchKernel(self.handle, *g, *b, shared, None, arr, None), f"launch {self.name}")
        self.rt.sync()
