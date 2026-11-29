# Example: 5-bit weight decode and expert routing, ported with cudaport

Everything under `examples/q5route/` is original code written for this repository (Apache-2.0). It is a worked example of the
workflow in the README (scan, compile unchanged through the shim, compare with a numpy reference), on two kernels that real
quantised mixture-of-experts models need.

It does **not** reproduce any third-party kernel and it is **not** claimed to match any published checkpoint: the 5-bit layout
below is defined by this example. To use the tool on a real checkpoint, port that checkpoint's own kernels (mind their licence:
a port inherits it) or change the layout in the four places listed under "Adapting it".

## Format Q5G16

A group is 16 weights that share one scale. Three byte arrays hold the groups one after another:

| Array | Bytes per group | Content |
|---|---|---|
| `lo` | 8 | weight `i`'s low four bits: the low nibble of byte `i / 2` for even `i`, the high nibble for odd `i` |
| `hi` | 2 | weight `i`'s fifth bit at bit `i % 8` of byte `i / 8` |
| `sc` | 1 | the group scale as float8 e4m3 (sign, four exponent bits with bias 7, three mantissa bits) |

The code `q = low | (fifth << 4)` is offset binary: the weight is `(q - 16) * scale`, so `q = 16` is zero. The e4m3 pattern
`S.1111.111` (NaN in e4m3fn) is read as a scale of zero.

`q5_decode_int8` expands a tensor to int8: `out = clamp(rint((q - 16) * (scale * inv_out)), -127, 127)`. `rint` rounds half to
even, like `numpy.rint`, and the arithmetic is float32 in a fixed order, so the host reference can match every byte.

## Expert routing

`expert_route.cu` routes one token: `router_logits` (one 32-thread block per expert: strided dot product and a shuffle tree) and
`router_select` (one 256-thread block). Each expert gets `gate = sigmoid(logit)`; the `k` experts are chosen by `gate + bias[e]`
(the bias only steers the choice, the selection-bias idea used for load balancing); the mixing weights are the chosen plain
gates divided by their sum and multiplied by `scale`. Experts at or above `n_experts` are padding and are never chosen; equal
scores go to the lower expert number; with fewer than `k` real experts the empty slots are `id = -1`, `weight = 0`. `k <= 16`,
`n_experts <= MAX_EXPERTS` (512 unless defined).

## What was run (RX 7900 XTX, gfx1100, HIP SDK 7.2, 2026-11-29)

| Check | Result |
|---|---|
| `q5_decode_int8` against `reference.decode_int8_ref` | 0 mismatches over 1,048,576 groups (16.8 million weights) with random codes and all 256 scale bytes, and in the tests over 65,536, 4,097, 1,000, 129 and 1 groups and several `inv_out`; identical when the source first goes through the built-in hipify table |
| Edge scales (zero, subnormal, 448, negative, the NaN patterns) with codes 0, 16, 31 and ramps | bit-exact |
| Router against the float64 reference, 100 random cases over 128, 96, 33-of-64 and 512 experts | ids identical in all; logits within 4.8e-7, weights within 1.2e-7 |
| Exact ties, padding rows with a huge bias, `k` larger than the number of real experts, 100 launches in a row | as specified, stable |
| Mutation check: flipping the nibble order, or the tie rule | 14 of the 29 tests fail, so the tests do test the layout and the tie rule |
| `q5_decode.comp` (GLSL version) | compiles with glslc and validates with spirv-val; **not executed** (no Vulkan host binding here). A Python mirror of its word and shift arithmetic equals the reference |

`python -m pytest tests examples/q5route/tests`: 52 tests, 19 of them need a HIP device and are skipped without one.

## Porting findings this example confirmed

- HIP 7.2's hiprtc `static_assert`s a 64-bit mask on every `__shfl*_sync`: the CUDA-style `0xffffffffu` in `router_logits` does
  not compile on its own ("The mask must be a 64-bit integer"). The shim's prelude widens it; the kernel source is unchanged.
- The kernels use no CUDA-only construct the scanner flags as a blocker (`scan.scan` finds none).
- The shuffle passes a `width` of 32, which should keep the reduction within one 32-lane block on a 64-wide wave; wave64 was not run.

## Adapting it

To match a real file's layout, change the unpacking in `kernels/q5_decode.cu`, `vulkan/q5_decode.comp`, `reference.py`
(`pack_q5`, `unpack_q5`) and `test_layout_is_what_the_format_says`. The layout test and the bit-exact comparison then say at
once whether the four agree.

## Not done

- No real checkpoint was read, and no end-to-end model run.
- The Vulkan shader is compiled and validated, not dispatched.
- wave64 hardware, a non-AMD GPU and batched routing (more than one token) were not run; the byte-wise loads of the decode kernel
  are simple, not tuned.
