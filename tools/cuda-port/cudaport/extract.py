"""Pull CUDA kernel source out of Python files (NVRTC source strings) and unified diffs (.patch)."""
from __future__ import annotations

import ast
import re
from dataclasses import dataclass

_KERNEL_HINT = re.compile(r"__global__|__device__|__shared__")


@dataclass
class Extracted:
    name: str          # variable name, or "patch:<file>@<hunk>"
    origin: str        # file (and line) it came from
    source: str
    complete: bool     # False for patch fragments: only the lines the patch adds or touches
    defines: dict      # names the Python loader passes as -D (best effort, empty when unknown)


def from_python(text: str, origin: str = "<python>"):
    """String constants (plain, raw, implicit-concatenated) that look like CUDA kernels.  f-strings are skipped: their
    holes are runtime values, so the text is not the kernel."""
    tree = ast.parse(text)
    out = []
    for node in ast.walk(tree):
        if isinstance(node, (ast.Assign, ast.AnnAssign)):
            value = node.value
            targets = node.targets if isinstance(node, ast.Assign) else [node.target]
            if isinstance(value, ast.Constant) and isinstance(value.value, str) and _KERNEL_HINT.search(value.value):
                for t in targets:
                    if isinstance(t, ast.Name):
                        out.append(Extracted(t.id, f"{origin}:{node.lineno}", value.value, True, {}))
    # bare strings passed straight to an NVRTC-ish call
    for node in ast.walk(tree):
        if isinstance(node, ast.Call):
            fn = ast.unparse(node.func)
            if re.search(r"nvrtc|Program|compile_kernel|RawModule|RawKernel|load_inline|hiprtc", fn, re.I):
                for a in node.args:
                    if isinstance(a, ast.Constant) and isinstance(a.value, str) and _KERNEL_HINT.search(a.value):
                        out.append(Extracted(f"{fn}@{node.lineno}", f"{origin}:{node.lineno}", a.value, True, {}))
    return out


def from_patch(text: str, origin: str = "<patch>"):
    """New-side text of every hunk of a unified diff that mentions CUDA constructs.  Hunks are fragments, not whole
    kernels, so `complete` is False: scan them, but do not expect them to compile alone."""
    out, cur_file, hunk = [], None, None
    body, n = [], 0

    def flush():
        nonlocal body, n
        src = "\n".join(body)
        if body and _KERNEL_HINT.search(src) or re.search(r"\b(FMT|__byte_perm|__ldcs|__shfl\w*|atomicAdd|extern \"C\")", src):
            out.append(Extracted(f"patch:{cur_file}@{n}", f"{origin} {cur_file}", src, False, {}))
        body = []

    for line in text.splitlines():
        if line.startswith("diff --git"):
            flush()
            cur_file = line.split(" b/")[-1]
        elif line.startswith("@@"):
            flush()
            n += 1
        elif line.startswith("+++") or line.startswith("---"):
            continue
        elif line.startswith("+"):
            body.append(line[1:])
        elif line.startswith(" "):
            body.append(line[1:])
    flush()
    return out


def extract(path: str):
    text = open(path, encoding="utf-8", errors="replace").read()
    if path.endswith((".patch", ".diff")):
        return from_patch(text, path)
    if path.endswith(".py"):
        return from_python(text, path)
    return [Extracted(path, path, text, True, {})]
