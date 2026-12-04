from cudaport import extract, scan

KERNEL = r'''
extern "C" __global__ void k(float* x) {
  // asm volatile("mov.u32 %0, %laneid;" : "=r"(l));   <- in a comment, must not count
  float v = __shfl_xor_sync(0xffffffff, x[threadIdx.x], 1);
  int lane = threadIdx.x & 31;
  asm volatile("mov.u32 %0, %%laneid;" : "=r"(lane));
  x[0] = v + lane;
}
'''


def rules(src):
    return {f.rule: f for f in scan.scan(src)}


def test_inline_ptx_is_blocker_and_comments_ignored():
    f = [x for x in scan.scan(KERNEL) if x.rule == "inline-ptx"]
    assert len(f) == 1 and f[0].severity == "blocker" and f[0].line == 6
    assert not scan.summarize(scan.scan(KERNEL))["portable_as_is"]


def test_warp_and_shfl_rules():
    r = rules(KERNEL)
    assert r["warp-size-32"].severity == "warn"
    assert r["shfl-mask-32bit"].handled_by == "shim"


def test_tensor_core_cooperative_cublas():
    src = "nvcuda::wmma::fragment<a> f; auto g = cooperative_groups::this_thread_block(); cublasSgemm(h); cudnnConvolutionForward(a);"
    r = rules(src)
    assert r["tensor-core-wmma"].severity == "blocker"
    assert r["cooperative-groups"].severity == "blocker"
    assert r["cublas"].severity == "warn"
    assert r["cudnn"].severity == "blocker"


def test_clean_kernel_is_portable():
    assert scan.summarize(scan.scan("__global__ void k(float* a){ a[threadIdx.x] *= 2.f; }"))["portable_as_is"]


def test_half2_minmax_found_by_compiling_is_flagged():
    assert rules("v = __hmax2(a, b);")["half2-minmax"].severity == "warn"


def test_extract_python_nvrtc_string():
    py = 'SOURCE = r"""\n__global__ void k(){}\n"""\nOTHER = "hello"\nf = f"{1} __global__"\n'
    got = extract.from_python(py, "x.py")
    assert [g.name for g in got] == ["SOURCE"] and got[0].complete


def test_extract_python_call_argument():
    py = 'prog = nvrtc.Program("__global__ void k(){}", "k.cu")\n'
    assert len(extract.from_python(py)) == 1


PATCH = """diff --git a/pkg/k.py b/pkg/k.py
--- a/pkg/k.py
+++ b/pkg/k.py
@@ -1,3 +1,4 @@
 context
-old line
+  u32 x = __byte_perm(a, 0u, 0x4440u);
+  __syncwarp();
 tail
"""


def test_extract_patch_fragments_are_incomplete():
    got = extract.from_patch(PATCH)
    assert len(got) == 1 and not got[0].complete
    assert "__byte_perm" in got[0].source and "old line" not in got[0].source
