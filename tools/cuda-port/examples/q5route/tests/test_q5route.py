"""Tests for the q5route example: format, reference, kernels (CPU always, GPU when a HIP device is found), shader."""
import numpy as np
import pytest

import reference as ref
import runner
from cudaport import parity, scan, shim, vulkan

RNG = np.random.default_rng(20261129)


# ---------------------------------------------------------------- format and reference (no GPU)

def test_e4m3_values():
    assert ref.E4M3[0x00] == 0 and ref.E4M3[0x38] == 1.0 and ref.E4M3[0xB8] == -1.0
    assert ref.E4M3[0x01] == 2.0 ** -9 and ref.E4M3[0x08] == 2.0 ** -6      # smallest subnormal, smallest normal
    assert ref.E4M3[0x7E] == 448.0 and ref.E4M3[0xFE] == -448.0              # largest finite
    assert ref.E4M3[0x7F] == 0 and ref.E4M3[0xFF] == 0                       # the NaN patterns read as zero
    assert np.all(np.diff(ref.E4M3[:0x7F]) > 0)                              # ascending, so searchsorted works


def test_layout_is_what_the_format_says():
    # weight i holds the code i: the five-bit codes 0..15 have no fifth bit
    q = np.arange(16, dtype=np.uint8)[None, :]
    lo, hi, sc = ref.pack_q5(q, [0x38])
    assert lo.tolist() == [0x10, 0x32, 0x54, 0x76, 0x98, 0xBA, 0xDC, 0xFE]   # even index in the low nibble
    assert hi.tolist() == [0x00, 0x00] and sc.tolist() == [0x38]
    # codes 16..31: the same low nibbles, the fifth bit set for every weight
    lo2, hi2, _ = ref.pack_q5(q + 16, [0x38])
    assert lo2.tolist() == lo.tolist() and hi2.tolist() == [0xFF, 0xFF]
    # a single fifth bit: weight 9 is bit 1 of the second byte
    one = np.zeros((1, 16), np.uint8)
    one[0, 9] = 16
    assert ref.pack_q5(one, [0])[1].tolist() == [0x00, 0x02]


def test_pack_unpack_roundtrip():
    q = RNG.integers(0, 32, (257, 16), dtype=np.uint8)
    codes = RNG.integers(0, 256, 257, dtype=np.uint8)
    q2, c2 = ref.unpack_q5(*ref.pack_q5(q, codes))
    assert (q2 == q).all() and (c2 == codes).all()


def test_decode_reference_zero_clamp_and_ties_to_even():
    def dec(q, code, inv=1.0):
        return ref.decode_int8_ref(*ref.pack_q5(np.full((1, 16), q, np.uint8), [code]), inv)[0]

    assert dec(16, 0x38) == 0                       # q = 16 is zero
    assert dec(17, 0x38) == 1 and dec(15, 0x38) == -1
    assert dec(31, 0x7E) == 127 and dec(0, 0x7E) == -127   # clamped both ways
    assert dec(21, 0x30) == 2 and dec(23, 0x30) == 4        # 2.5 -> 2 and 3.5 -> 4 (scale 0.5): round half to even
    assert dec(17, 0x7F) == 0                       # NaN scale pattern reads as zero
    assert dec(20, 0x38, inv=0.25) == 1             # inv_out scales the result


def test_quantize_error_is_within_half_a_step():
    w = RNG.normal(0, 0.05, (500, 16)).astype(np.float32)
    q, codes = ref.quantize_groups(w)
    back = ref.dequantize_groups(q, codes)
    step = ref.E4M3[codes][:, None]
    assert (np.abs(back - w) <= step / 2 + 1e-7).all()
    assert q.min() >= 1 and q.max() <= 31          # the largest weight lands on code 16 +/- 15, never past it


def test_route_reference_rules():
    dim, e = 8, 6
    x = np.ones(dim, np.float32)
    w = np.zeros((e, dim), np.float32)
    w[:, 0] = [0.1, 0.9, 0.9, 0.5, 0.9, -1.0]       # experts 1, 2 and 4 tie on the logit
    bias = np.zeros(e, np.float32)
    _, ids, wt = ref.route_ref(x, w, bias, e, 3, 2.0)
    assert ids.tolist() == [1, 2, 4]                 # ties go to the lower expert number
    assert abs(wt.sum() - 2.0) < 1e-6 and np.allclose(wt, wt[0])
    bias[3] = 1.0                                    # the bias steers the choice ...
    _, ids2, wt2 = ref.route_ref(x, w, bias, e, 3, 1.0)
    assert ids2[0] == 3 and set(ids2.tolist()) == {3, 1, 2}
    g = 1 / (1 + np.exp(-w[:, 0]))
    assert abs(wt2[0] - g[3] / (g[3] + g[1] + g[2])) < 1e-6   # ... but the weights come from the plain gates
    _, ids3, wt3 = ref.route_ref(x, w, bias, 3, 5, 1.0)       # only 3 real experts: padding is never chosen
    assert ids3.tolist()[3:] == [-1, -1] and wt3[3:].tolist() == [0.0, 0.0] and 5 not in ids3


# ---------------------------------------------------------------- scanner, shader (no GPU)

@pytest.mark.parametrize("name", ["q5_decode.cu", "expert_route.cu"])
def test_kernels_have_no_porting_blockers(name):
    findings = scan.scan(runner.read(runner.os.path.join(runner.HERE, "kernels", name)))
    assert [f for f in findings if f.severity == "blocker"] == []


def glsl_mirror(lo, hi, sc, inv_out):
    """The shader's word and shift arithmetic, line for line, in Python (the shader itself is compiled but not run)."""
    n = len(sc)
    pad = lambda a: np.concatenate([a, np.zeros((-len(a)) % 4, np.uint8)]).view("<u4")
    lo_w, hi_w, sc_w = pad(lo), pad(hi), pad(sc)
    out = np.zeros(n * 4, np.uint32)
    for g in range(n):
        b = (int(sc_w[g >> 2]) >> ((g & 3) * 8)) & 255
        s = ref.E4M3[b] * np.float32(inv_out)
        fifth = (int(hi_w[g >> 1]) >> ((g & 1) * 16)) & 0xFFFF
        for w in range(4):
            packed = 0
            for j in range(4):
                i = w * 4 + j
                word = int(lo_w[g * 2 + (i >> 3)])
                four = (word >> (((i >> 1) & 3) * 8 + (i & 1) * 4)) & 15
                q = four | (((fifth >> i) & 1) << 4)
                v = float(np.clip(np.rint(np.float32(q - 16) * s), -127, 127))
                packed |= (int(v) & 255) << (j * 8)
            out[g * 4 + w] = packed
    return out.view(np.int8)


def test_shader_arithmetic_matches_the_reference():
    q = RNG.integers(0, 32, (70, 16), dtype=np.uint8)           # 70 groups: the padding and the g & 3 shifts both matter
    codes = RNG.integers(0, 256, 70, dtype=np.uint8)
    lo, hi, sc = ref.pack_q5(q, codes)
    for inv in (1.0, 0.37, 8.0):
        assert (glsl_mirror(lo, hi, sc, inv) == ref.decode_int8_ref(lo, hi, sc, inv)).all()


@pytest.mark.skipif(not vulkan.tools()["glslc"], reason="Vulkan SDK (glslc) not installed")
def test_shader_compiles_and_validates():
    blob = vulkan.glsl_to_spirv(runner.read(runner.os.path.join(runner.HERE, "vulkan", "q5_decode.comp")))
    assert vulkan.is_spirv(blob)


# ---------------------------------------------------------------- kernels on the GPU

@pytest.fixture(scope="module")
def rt():
    try:
        return shim.HipRuntime.load()
    except shim.HipUnavailable as e:
        pytest.skip(f"no HIP device: {e}")


@pytest.fixture(scope="module")
def decode_modules(rt):
    return {"as written": runner.load(rt, runner.DECODE_SRC), "after hipify": runner.load(rt, runner.DECODE_SRC, hipify=True)}


@pytest.fixture(scope="module")
def route_module(rt):
    return runner.load(rt, runner.ROUTE_SRC, defines={"MAX_EXPERTS": 512})


@pytest.mark.parametrize("how", ["as written", "after hipify"])
@pytest.mark.parametrize("n_groups,inv", [(65536, 1.0), (65536, 0.37), (4097, 8.0), (1000, 1.0), (129, 0.05), (1, 1.0)])
def test_decode_matches_the_reference_bit_for_bit(rt, decode_modules, how, n_groups, inv):
    q = RNG.integers(0, 32, (n_groups, 16), dtype=np.uint8)
    codes = RNG.integers(0, 256, n_groups, dtype=np.uint8)      # every scale code, the NaN patterns and negatives too
    lo, hi, sc = ref.pack_q5(q, codes)
    got = runner.decode_int8(rt, decode_modules[how], lo, hi, sc, inv)
    want = ref.decode_int8_ref(lo, hi, sc, inv)
    r = parity.compare(got, want, parity.Tolerance(exact=True), "decode")
    assert r.ok, str(r)


def test_decode_edges_peaks_and_clamping(rt, decode_modules):
    rows = [np.full(16, 0), np.full(16, 31), np.full(16, 16), np.arange(16), np.arange(16) + 16]
    q = np.array(rows, np.uint8)
    for code in (0x00, 0x01, 0x30, 0x38, 0x7E, 0x7F, 0x80, 0xB0, 0xFE, 0xFF):
        lo, hi, sc = ref.pack_q5(q, np.full(len(rows), code, np.uint8))
        got = runner.decode_int8(rt, decode_modules["as written"], lo, hi, sc, 1.0)
        assert (got == ref.decode_int8_ref(lo, hi, sc, 1.0)).all(), hex(code)


@pytest.mark.parametrize("n_rows,n_experts,dim,k", [(128, 128, 512, 6), (96, 96, 300, 6), (64, 33, 257, 4), (512, 512, 64, 8)])
def test_route_matches_the_reference(rt, route_module, n_rows, n_experts, dim, k):
    x = RNG.normal(0, 1, dim).astype(np.float32)
    w = (RNG.normal(0, 1, (n_rows, dim)) / np.sqrt(dim)).astype(np.float32)
    bias = RNG.uniform(-0.2, 0.2, n_rows).astype(np.float32)
    logits, ids, wt = runner.route(rt, route_module, x, w, bias, n_experts, k, 2.5)
    want_logits, want_ids, want_wt = ref.route_ref(x, w, bias, n_experts, k, 2.5)
    assert parity.compare(logits, want_logits, parity.Tolerance(atol=1e-5, rtol=1e-5), "logits").ok
    assert ids.tolist() == want_ids.tolist()
    assert parity.compare(wt, want_wt, parity.Tolerance(atol=1e-6, rtol=1e-5), "weights").ok


def test_route_ties_padding_and_short_experts(rt, route_module):
    dim = 64
    x = RNG.normal(0, 1, dim).astype(np.float32)
    w = (RNG.normal(0, 1, (40, dim)) / np.sqrt(dim)).astype(np.float32)
    w[7], w[3], w[19] = w[11], w[11], w[11]                 # four identical experts: 3, 7, 11 and 19 tie exactly
    bias = np.zeros(40, np.float32)
    bias[30:] = 100.0                                       # padding rows with a huge bias must never be chosen
    _, ids, _ = runner.route(rt, route_module, x, w, bias, 30, 8, 1.0)
    assert 30 not in ids and max(ids) < 30
    tie = [i for i in ids.tolist() if i in (3, 7, 11, 19)]
    assert tie == sorted(tie)                               # equal scores come out in expert order
    _, ids2, wt2 = runner.route(rt, route_module, x, w, bias, 3, 6, 1.0)
    assert ids2[3:].tolist() == [-1, -1, -1] and wt2[3:].tolist() == [0.0, 0.0, 0.0] and abs(wt2.sum() - 1.0) < 1e-6


def test_route_is_stable_over_many_launches(rt, route_module):
    x = RNG.normal(0, 1, 128).astype(np.float32)
    w = (RNG.normal(0, 1, (64, 128)) / np.sqrt(128)).astype(np.float32)
    bias = RNG.uniform(-0.2, 0.2, 64).astype(np.float32)
    first = runner.route(rt, route_module, x, w, bias, 64, 6, 1.0)
    for _ in range(100):
        again = runner.route(rt, route_module, x, w, bias, 64, 6, 1.0)
        assert again[1].tolist() == first[1].tolist() and (again[2] == first[2]).all()
