"""Run the q5route kernels through cudaport.shim (hiprtc + the HIP module API).

Original code written for this repository (Apache-2.0).  Import it with `tools/cuda-port` on sys.path.
"""
from __future__ import annotations

import os

import numpy as np

HERE = os.path.dirname(os.path.abspath(__file__))
DECODE_SRC = os.path.join(HERE, "kernels", "q5_decode.cu")
ROUTE_SRC = os.path.join(HERE, "kernels", "expert_route.cu")
MAX_EXPERTS = 512
MAX_K = 16


def read(path):
    with open(path, encoding="utf-8") as f:
        return f.read()


def load(rt, path, defines=None, hipify=False):
    """Compile a kernel file for the runtime.  hipify=True first runs the built-in CUDA-to-HIP table translation."""
    from cudaport import hipify as hp

    src = read(path)
    if hipify:
        src = hp.port(src).source
    return rt.load_module(rt.compile(src, os.path.basename(path), defines=defines))


def _free(*bufs):
    for b in bufs:
        b.free()


def decode_int8(rt, module, lo, hi, sc, inv_out, block=128):
    """Decode a Q5G16 tensor to int8 on the GPU.  lo, hi, sc as returned by reference.pack_q5."""
    n = len(sc)
    d_lo, d_hi, d_sc = rt.to_device(lo), rt.to_device(hi), rt.to_device(sc)
    d_out = rt.malloc(n * 16)
    try:
        module.function("q5_decode_int8").launch(((n + block - 1) // block,), (block,), [d_lo, d_hi, d_sc, d_out, float(inv_out), int(n)])
        return rt.to_host(d_out, (n * 16,), np.int8)
    finally:
        _free(d_lo, d_hi, d_sc, d_out)


def route(rt, module, x, w, bias, n_experts, k, scale):
    """Route one token on the GPU.  x (dim,), w (n_rows, dim), bias (n_rows,) float32; returns (logits, ids, weights)."""
    x = np.ascontiguousarray(x, np.float32)
    w = np.ascontiguousarray(w, np.float32)
    bias = np.ascontiguousarray(bias, np.float32)
    dim = x.shape[0]
    if not (0 <= n_experts <= min(MAX_EXPERTS, w.shape[0]) and 1 <= k <= MAX_K and bias.shape[0] >= n_experts and w.shape[1] == dim):
        raise ValueError("route: inconsistent sizes")
    d_x, d_w, d_b = rt.to_device(x), rt.to_device(w), rt.to_device(bias)
    d_logits = rt.malloc(max(1, n_experts) * 4)
    d_ids, d_weights = rt.malloc(k * 4), rt.malloc(k * 4)
    try:
        if n_experts:
            module.function("router_logits").launch((n_experts,), (32,), [d_x, d_w, d_logits, int(dim), int(n_experts)])
        module.function("router_select").launch((1,), (256,), [d_logits, d_b, d_ids, d_weights, int(n_experts), int(k), float(scale)])
        return (rt.to_host(d_logits, (n_experts,), np.float32), rt.to_host(d_ids, (k,), np.int32), rt.to_host(d_weights, (k,), np.float32))
    finally:
        _free(d_x, d_w, d_b, d_logits, d_ids, d_weights)
