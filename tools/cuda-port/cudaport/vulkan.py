"""Vulkan compute path: GLSL / Slang -> SPIR-V with the Vulkan SDK tools, plus SPIR-V validation.

This module compiles and validates.  It does not dispatch: Python has no Vulkan binding installed here, and the production
dispatcher for ModelMistress is ggml's Vulkan backend (see docs/survey.md).  A kernel that must run on Vulkan is either
added to ggml-vulkan as a shader or driven through a small host program; this module makes the shader part checkable.
"""
from __future__ import annotations

import os
import shutil
import subprocess
import tempfile

# CUDA -> GLSL (compute) spellings, for people porting by hand; checked against the Vulkan 1.3 / GL_KHR_shader_subgroup docs
CUDA_TO_GLSL = {
    "threadIdx.x": "gl_LocalInvocationID.x",
    "blockIdx.x": "gl_WorkGroupID.x",
    "blockDim.x": "gl_WorkGroupSize.x (a layout constant: local_size_x)",
    "gridDim.x": "gl_NumWorkGroups.x",
    "__syncthreads()": "barrier()  (after memoryBarrierShared() when you need shared-memory visibility)",
    "__shared__ T a[N]": "shared T a[N];",
    "__threadfence()": "memoryBarrierBuffer()",
    "atomicAdd(int*)": "atomicAdd(buf[i], v)  (SSBO or shared int only)",
    "__shfl_xor_sync(m, v, o)": "subgroupShuffleXor(v, o)   [GL_KHR_shader_subgroup_shuffle]",
    "__shfl_sync(m, v, l)": "subgroupShuffle(v, l)",
    "warp_sum": "subgroupAdd(v)   [GL_KHR_shader_subgroup_arithmetic]",
    "warpSize": "gl_SubgroupSize  (RDNA3 is 32 or 64 per pipeline: require 32 with VK_EXT_subgroup_size_control, or write size-agnostic code)",
    "__byte_perm": "no builtin: (extract bytes with bitfieldExtract / pack with bitfieldInsert)",
    "half arithmetic": "GL_EXT_shader_explicit_arithmetic_types_float16 (float16_t, f16vec2)",
    "int8 dot (__dp4a)": "GL_EXT_integer_dot_product: dotPacked4x8EXT / dotPacked4x8AccSatEXT",
}


def tools():
    sdk = os.environ.get("VULKAN_SDK", "")
    found = {}
    for name in ("glslc", "glslangValidator", "slangc", "spirv-val", "spirv-dis", "spirv-cross", "spirv-opt"):
        p = shutil.which(name) or (os.path.join(sdk, "Bin", name + (".exe" if os.name == "nt" else "")) if sdk else None)
        found[name] = p if p and os.path.isfile(p) else None
    return found


class VulkanToolError(RuntimeError):
    pass


def _run(cmd):
    r = subprocess.run(cmd, capture_output=True, text=True)
    if r.returncode != 0:
        raise VulkanToolError((r.stderr or r.stdout).strip())
    return r


def glsl_to_spirv(source: str, target_env="vulkan1.3", defines=None, stage="comp"):
    """Compile compute GLSL to SPIR-V bytes with glslc, then validate with spirv-val."""
    t = tools()
    if not t["glslc"]:
        raise VulkanToolError("glslc not found (install the Vulkan SDK / set VULKAN_SDK)")
    with tempfile.TemporaryDirectory(prefix="cudaport-vk-") as d:
        src, out = os.path.join(d, f"k.{stage}"), os.path.join(d, "k.spv")
        open(src, "w", encoding="utf-8").write(source)
        cmd = [t["glslc"], f"--target-env={target_env}", "-fshader-stage=" + stage, src, "-o", out]
        cmd += [f"-D{k}={v}" for k, v in (defines or {}).items()]
        _run(cmd)
        if t["spirv-val"]:
            _run([t["spirv-val"], f"--target-env", target_env, out])
        return open(out, "rb").read()


def slang_to_spirv(source: str, entry="main", profile="glsl_460"):
    t = tools()
    if not t["slangc"]:
        raise VulkanToolError("slangc not found")
    with tempfile.TemporaryDirectory(prefix="cudaport-vk-") as d:
        src, out = os.path.join(d, "k.slang"), os.path.join(d, "k.spv")
        open(src, "w", encoding="utf-8").write(source)
        _run([t["slangc"], src, "-target", "spirv", "-entry", entry, "-stage", "compute", "-profile", profile, "-o", out])
        return open(out, "rb").read()


def spirv_words(blob: bytes):
    import struct
    return struct.unpack("<%dI" % (len(blob) // 4), blob)


def is_spirv(blob: bytes):
    return len(blob) >= 20 and spirv_words(blob[:4])[0] == 0x07230203
