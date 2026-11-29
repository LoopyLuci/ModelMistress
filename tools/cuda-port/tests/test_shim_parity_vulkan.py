import numpy as np
import pytest

from cudaport import parity, shim, vulkan


def test_nvrtc_options_are_translated_and_nothing_vanishes_silently():
    out, dropped = shim.translate_options(["--gpu-architecture=compute_80", "-default-device", "-DR=4", "--std=c++17",
                                           "--use_fast_math", "--maxrregcount=64", "--fmad=false"], "gfx1100")
    assert out[0] == "--offload-arch=gfx1100"
    assert "-DR=4" in out and "--std=c++17" in out and "-ffast-math" in out and "-ffp-contract=off" in out
    assert "--gpu-architecture=compute_80" in dropped and "--maxrregcount=64" in dropped


def test_include_rewrite():
    s = shim.rewrite_includes('#include <cuda_fp16.h>\n#include "cuda_runtime.h"\n#include <stdio.h>\n')
    assert "<hip/hip_fp16.h>" in s and "<hip/hip_runtime.h>" in s and "<stdio.h>" in s


def test_prelude_widens_shuffle_masks_and_maps_cache_hints():
    p = shim.PRELUDE
    for fn in ("__shfl_sync", "__shfl_xor_sync", "__shfl_up_sync", "__shfl_down_sync", "__ballot_sync"):
        assert f"#define {fn}(m" in p
    assert "unsigned long long)(m)" in p and "#define __ldcs" in p and "__HIP_MEMORY_SCOPE_AGENT" in p


def test_missing_runtime_is_a_clean_skip_signal(monkeypatch):
    monkeypatch.setattr(shim, "_candidate_bins", lambda: iter(["Z:/nope"]))
    with pytest.raises(shim.HipUnavailable):
        shim.HipRuntime.load()


def test_compare_exact_and_float_tolerances():
    a = np.array([1.0, 2.0, 3.0], np.float32)
    assert parity.compare(a, a, parity.Tolerance(exact=True)).ok
    r = parity.compare(a + np.float32([0, 1e-3, 0]), a, parity.Tolerance(atol=1e-6))
    assert not r.ok and r.n_bad == 1 and r.first_bad[0][0] == (1,)
    assert parity.compare(a + np.float32([0, 1e-3, 0]), a, parity.Tolerance(rtol=1e-3)).ok


def test_compare_ulp_nan_inf_shape():
    a = np.float32([1.0])
    b = np.nextafter(a, np.float32(2))
    assert parity.compare(b, a, parity.Tolerance(max_ulp=1)).ok
    assert not parity.compare(b, a, parity.Tolerance(max_ulp=0)).ok
    assert not parity.compare(np.float32([np.nan]), a, parity.Tolerance(atol=1)).ok
    assert parity.compare(np.float32([np.nan]), np.float32([np.nan]), parity.Tolerance()).ok
    assert not parity.compare(np.float32([np.inf]), np.float32([-np.inf]), parity.Tolerance(atol=1)).ok
    assert not parity.compare(np.zeros(2), np.zeros(3), parity.Tolerance()).ok


def test_integer_outputs_are_exact():
    assert not parity.compare(np.int8([1, 2]), np.int8([1, 3]), parity.Tolerance(atol=5)).ok


def test_recording_roundtrip(tmp_path):
    rec = parity.Recording(parity.sha256_text("src"), {"x": np.arange(4, dtype=np.float32)}, {"y": np.int8([1, -2])}, {"gpu": "A100"})
    rec.save(tmp_path / "r.npz")
    got = parity.Recording.load(tmp_path / "r.npz")
    assert got.kernel_sha256 == rec.kernel_sha256 and got.meta == {"gpu": "A100"}
    assert (got.inputs["x"] == rec.inputs["x"]).all() and (got.outputs["y"] == rec.outputs["y"]).all()


VK = vulkan.tools()


@pytest.mark.skipif(not VK["glslc"], reason="Vulkan SDK (glslc) not installed")
def test_glsl_compiles_to_valid_spirv():
    blob = vulkan.glsl_to_spirv("#version 450\nlayout(local_size_x=64) in;\nlayout(std430,binding=0) buffer B{float a[];};\n"
                                "void main(){ a[gl_GlobalInvocationID.x] *= 2.0; }\n")
    assert vulkan.is_spirv(blob)


@pytest.mark.skipif(not VK["glslc"], reason="Vulkan SDK (glslc) not installed")
def test_bad_glsl_raises():
    with pytest.raises(vulkan.VulkanToolError):
        vulkan.glsl_to_spirv("#version 450\nvoid main(){ nonsense }\n")
