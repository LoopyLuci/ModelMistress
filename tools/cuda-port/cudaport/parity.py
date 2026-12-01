"""Numeric parity: compare a ported kernel's output with a reference (CPU maths, or outputs recorded on a CUDA machine).

No NVIDIA GPU is needed: `Recording` stores inputs and outputs of the *original* kernel as an .npz with the sha256 of the
CUDA source, so a recording made once on any CUDA box becomes a permanent test vector here.
"""
from __future__ import annotations

import hashlib
import json
from dataclasses import dataclass, field

import numpy as np


@dataclass
class Tolerance:
    atol: float = 0.0
    rtol: float = 0.0
    max_ulp: int | None = None      # for float outputs: allowed distance in representable values
    exact: bool = False             # integer / bit-exact outputs
    max_bad_fraction: float = 0.0   # fraction of elements allowed outside tolerance (non-deterministic atomics, ties)


@dataclass
class Report:
    name: str
    ok: bool
    n: int
    n_bad: int
    max_abs: float
    max_rel: float
    max_ulp: int | None
    first_bad: list = field(default_factory=list)
    note: str = ""

    def __str__(self):
        s = "PASS" if self.ok else "FAIL"
        u = f" max_ulp={self.max_ulp}" if self.max_ulp is not None else ""
        return f"{s} {self.name}: {self.n_bad}/{self.n} bad, max_abs={self.max_abs:.3g} max_rel={self.max_rel:.3g}{u} {self.note}".strip()


def _ulp_distance(a, b):
    a, b = np.asarray(a, np.float32), np.asarray(b, np.float32)
    ia, ib = a.view(np.int32).astype(np.int64), b.view(np.int32).astype(np.int64)
    ia = np.where(ia < 0, np.int64(-(2 ** 31)) - ia, ia)
    ib = np.where(ib < 0, np.int64(-(2 ** 31)) - ib, ib)
    return np.abs(ia - ib)


def compare(actual, expected, tol: Tolerance, name="output"):
    a, e = np.asarray(actual), np.asarray(expected)
    if a.shape != e.shape:
        return Report(name, False, int(e.size), int(e.size), float("inf"), float("inf"), None, [],
                      f"shape {a.shape} != {e.shape}")
    if tol.exact or a.dtype.kind in "iub":
        bad = a != e
        d = np.abs(a.astype(np.float64) - e.astype(np.float64))
        max_abs = float(d.max()) if d.size else 0.0
        return _finish(name, a, e, bad, max_abs, 0.0, None, tol)
    af, ef = a.astype(np.float64), e.astype(np.float64)
    nan_mismatch = np.isnan(af) != np.isnan(ef)
    both_nan = np.isnan(af) & np.isnan(ef)
    inf_mismatch = (np.isinf(af) != np.isinf(ef)) | (np.isinf(af) & np.isinf(ef) & (af != ef))
    diff = np.where(both_nan, 0.0, np.abs(af - ef))
    diff = np.where(np.isinf(diff), 0.0, diff)
    denom = np.maximum(np.abs(ef), 1e-30)
    ok = both_nan | (diff <= tol.atol + tol.rtol * np.abs(np.where(np.isfinite(ef), ef, 0.0)))
    ulp = None
    if tol.max_ulp is not None and a.dtype == np.float32 and e.dtype == np.float32:
        ulp_arr = _ulp_distance(a, e)
        ulp = int(ulp_arr.max()) if ulp_arr.size else 0
        ok = ok | (ulp_arr <= tol.max_ulp)
    bad = ~ok | nan_mismatch | inf_mismatch
    return _finish(name, a, e, bad, float(diff.max()) if diff.size else 0.0, float((diff / denom).max()) if diff.size else 0.0, ulp, tol)


def _finish(name, a, e, bad, max_abs, max_rel, ulp, tol):
    n, nb = int(e.size), int(bad.sum())
    ok = nb <= tol.max_bad_fraction * n
    first = [(tuple(int(i) for i in idx), a[tuple(idx)].item(), e[tuple(idx)].item()) for idx in np.argwhere(bad)[:5]]
    return Report(name, ok, n, nb, max_abs, max_rel, ulp, first)


def sha256_text(text):
    return hashlib.sha256(text.encode()).hexdigest()


class Recording:
    """Inputs/outputs of the original kernel, saved as .npz (arrays) with a JSON meta entry."""

    def __init__(self, kernel_sha256, inputs, outputs, meta=None):
        self.kernel_sha256, self.inputs, self.outputs, self.meta = kernel_sha256, inputs, outputs, meta or {}

    def save(self, path):
        data = {f"in__{k}": v for k, v in self.inputs.items()}
        data.update({f"out__{k}": v for k, v in self.outputs.items()})
        data["meta__"] = np.frombuffer(json.dumps({"kernel_sha256": self.kernel_sha256, "meta": self.meta}).encode(), np.uint8)
        np.savez_compressed(path, **data)

    @classmethod
    def load(cls, path):
        z = np.load(path, allow_pickle=False)
        meta = json.loads(bytes(z["meta__"]).decode())
        ins = {k[4:]: z[k] for k in z.files if k.startswith("in__")}
        outs = {k[5:]: z[k] for k in z.files if k.startswith("out__")}
        return cls(meta["kernel_sha256"], ins, outs, meta["meta"])


def run_case(name, run_ported, reference, inputs, tolerances, default_tol=None):
    """run_ported(inputs)->dict and reference(inputs)->dict of output arrays; tolerances: {output name: Tolerance}."""
    got, want = run_ported(inputs), reference(inputs)
    reports = []
    for k, w in want.items():
        reports.append(compare(got[k], w, tolerances.get(k, default_tol or Tolerance(exact=True)), f"{name}.{k}"))
    return reports
