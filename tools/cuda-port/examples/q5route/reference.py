"""numpy reference for the q5route example: the Q5G16 format (pack, unpack, quantize, decode) and the expert router.

Original code written for this repository (Apache-2.0).  It is the oracle the kernels are compared with, so it is written
for clarity, not speed.  The format is defined in kernels/q5_decode.cu and docs/q5route-example.md.
"""
from __future__ import annotations

import numpy as np

GROUP = 16


def _e4m3_table():
    """Value of every float8 e4m3 byte.  The NaN pattern S.1111.111 reads as 0, as in the kernel."""
    vals = np.zeros(256, np.float32)
    for b in range(256):
        e, m = (b >> 3) & 15, b & 7
        if e == 15 and m == 7:
            v = 0.0
        elif e == 0:
            v = m * 2.0 ** -9
        else:
            v = (1.0 + m / 8.0) * 2.0 ** (e - 7)
        vals[b] = -v if b & 0x80 else v
    return vals


E4M3 = _e4m3_table()


def pack_q5(q, scale_codes):
    """q: (n_groups, 16) integers 0..31; scale_codes: (n_groups,) bytes.  Returns (lo, hi, sc) as flat uint8 arrays."""
    q = np.asarray(q)
    n = q.shape[0]
    assert q.shape == (n, GROUP) and q.min() >= 0 and q.max() <= 31
    four = (q & 15).astype(np.uint8)
    lo = (four[:, 0::2] | (four[:, 1::2] << 4)).astype(np.uint8)  # (n, 8): even weight low nibble, odd weight high
    fifth = ((q >> 4) & 1).astype(np.uint8)
    hi = np.zeros((n, 2), np.uint8)
    for i in range(GROUP):
        hi[:, i // 8] |= fifth[:, i] << (i % 8)
    return lo.reshape(-1), hi.reshape(-1), np.asarray(scale_codes, np.uint8).reshape(n)


def unpack_q5(lo, hi, sc):
    """Inverse of pack_q5: returns (q (n, 16) uint8, scale_codes (n,) uint8)."""
    n = len(sc)
    lo = np.asarray(lo, np.uint8).reshape(n, 8)
    hi = np.asarray(hi, np.uint8).reshape(n, 2)
    q = np.zeros((n, GROUP), np.uint8)
    for i in range(GROUP):
        four = (lo[:, i // 2] >> (4 * (i % 2))) & 15
        fifth = (hi[:, i // 8] >> (i % 8)) & 1
        q[:, i] = four | (fifth << 4)
    return q, np.asarray(sc, np.uint8)


def decode_int8_ref(lo, hi, sc, inv_out):
    """Expected output of q5_decode_int8: (n_groups * 16,) int8.  Every step is float32, in the kernel's order."""
    q, codes = unpack_q5(lo, hi, sc)
    s = E4M3[codes] * np.float32(inv_out)  # one float32 product per group, like the kernel
    v = np.rint((q.astype(np.int32) - 16).astype(np.float32) * s[:, None])
    return np.clip(v, -127, 127).astype(np.int8).reshape(-1)


def quantize_groups(w):
    """Quantise float weights (n_groups, 16) to Q5G16: per group the smallest e4m3 scale that covers |w|max with the
    top code 15, then round to the nearest code.  Returns (q, scale_codes)."""
    w = np.asarray(w, np.float32)
    amax = np.abs(w).max(axis=1)
    want = amax / 15.0
    pos = np.arange(0, 0x7F)  # non-negative finite codes 0x00..0x7e, ascending in value
    values = E4M3[pos]
    idx = np.searchsorted(values, want, side="left").clip(0, len(pos) - 1)
    codes = pos[idx].astype(np.uint8)
    scale = E4M3[codes]
    safe = np.where(scale == 0, 1.0, scale)
    q = np.clip(np.rint(w / safe[:, None]) + 16, 0, 31).astype(np.uint8)
    return q, codes


def dequantize_groups(q, scale_codes):
    return (np.asarray(q, np.int32) - 16).astype(np.float32) * E4M3[np.asarray(scale_codes, np.uint8)][:, None]


def route_ref(x, w, bias, n_experts, k, scale):
    """Expected output of router_logits + router_select: (logits, ids, weights), computed in float64 then cast.

    Choice score = sigmoid(logit) + bias; the k best (ties to the lower expert number) are chosen among the first
    n_experts experts; each weight is its sigmoid divided by the chosen sigmoids' sum, times scale.  Empty slots
    (k > n_experts) are id -1, weight 0."""
    x = np.asarray(x, np.float64)
    logits = np.asarray(w, np.float64)[:n_experts] @ x
    gate = 1.0 / (1.0 + np.exp(-logits))
    choice = gate + np.asarray(bias, np.float64)[:n_experts]
    order = np.lexsort((np.arange(n_experts), -choice))  # primary: higher choice first; then lower expert number
    take = order[: min(k, n_experts)]
    ids = np.full(k, -1, np.int32)
    weights = np.zeros(k, np.float32)
    ids[: len(take)] = take
    if len(take):
        weights[: len(take)] = (gate[take] / gate[take].sum() * scale).astype(np.float32)
    return logits.astype(np.float32), ids, weights
