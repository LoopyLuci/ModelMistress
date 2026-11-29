from cudaport import hipify

SRC = """#include <cuda_runtime.h>
#include <cuda_fp16.h>
#include <nvrtc.h>
void host(float* d, size_t n) {
  cudaMalloc(&d, n); cudaMemcpy(d, d, n, cudaMemcpyHostToDevice); cudaDeviceSynchronize();
  nvrtcCreateProgram(0,0,0,0,0,0); cuModuleLoadData(0,0); cuLaunchKernel(0,1,1,1,1,1,1,0,0,0,0);
  cublasSgemm(h, 0,0,1,1,1, 0,0,1,0,1,0,0,1);
  cudaFooBar();
}
"""


def test_table_translation():
    out, counts = hipify.translate(SRC)
    assert "#include <hip/hip_runtime.h>" in out and "#include <hip/hip_fp16.h>" in out and "#include <hip/hiprtc.h>" in out
    assert "hipMalloc" in out and "hipMemcpyHostToDevice" in out and "hiprtcCreateProgram" in out
    assert "hipModuleLoadData" in out and "hipModuleLaunchKernel" in out and "hipblasSgemm" in out
    assert counts["cudaMalloc"] == 1


def test_report_lists_what_it_could_not_convert():
    res = hipify.port(SRC)
    assert res.engine == "builtin"
    assert any(u["token"] == "cudaFooBar" for u in res.unconverted)
    assert res.report()["scan"]["counts"]["warn"] >= 1


def test_blockers_are_carried_into_notes():
    res = hipify.port('__global__ void k(){ asm volatile("trap;"); }')
    assert any("inline-ptx" in n for n in res.notes)


def test_hipify_clang_failure_is_reported_not_raised(monkeypatch):
    monkeypatch.setattr(hipify, "find_hipify_clang", lambda: None)
    ok, why = hipify.run_hipify_clang("__global__ void k(){}")
    assert not ok and "not found" in why
    res = hipify.port("__global__ void k(){}", prefer_clang=True)
    assert res.engine == "builtin" and any("hipify-clang unavailable" in n for n in res.notes)


def test_device_code_without_cuda_names_is_unchanged():
    src = "__global__ void k(float* a){ a[threadIdx.x] += 1.f; }"
    assert hipify.translate(src) == (src, {})
