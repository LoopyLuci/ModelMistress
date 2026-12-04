"""python -m cudaport <command>   (run from tools/cuda-port)

  doctor                          what tools and which HIP device this machine has
  extract FILE                    list CUDA kernel strings in a .py / .patch / .cu
  scan FILE [--json]              static report of constructs that do not port mechanically
  port FILE [-o OUT] [--report R] [--clang]   CUDA -> HIP source + JSON report
  compile FILE [--define K=V]     compile with hiprtc on this machine (CUDA text unchanged + prelude); exit 1 on failure
  vulkan FILE.comp                compile GLSL to SPIR-V and validate it
"""
from __future__ import annotations

import argparse
import json
import os
import shutil
import sys

from . import extract as ex, hipify, scan as sc, vulkan
from .shim import CompileError, HipRuntime, HipUnavailable


def _sources(path):
    items = ex.extract(path)
    if not items:
        sys.exit(f"{path}: no CUDA kernel source found")
    return items


def cmd_doctor(_):
    info = {"hipify-clang": hipify.find_hipify_clang(), "hipcc": shutil.which("hipcc"), "nvcc": shutil.which("nvcc"),
            "cuda_path": os.environ.get("CUDA_PATH"), "hip_path": os.environ.get("HIP_PATH")}
    try:
        rt = HipRuntime.load()
        info["hip_runtime"] = rt.bin_dir
        info["offload_arch"] = rt.arch
    except HipUnavailable as e:
        info["hip_runtime"] = f"unavailable: {e}"
    info["vulkan_tools"] = {k: bool(v) for k, v in vulkan.tools().items()}
    ok, why = hipify.run_hipify_clang("__global__ void k(){}\n") if info["hipify-clang"] else (False, "not installed")
    info["hipify-clang_runs"] = ok if ok else f"no: {why.splitlines()[0][:160]}"
    print(json.dumps(info, indent=2))


def cmd_extract(a):
    for it in _sources(a.file):
        print(f"{it.name}  ({it.origin})  {len(it.source.splitlines())} lines  complete={it.complete}")


def cmd_scan(a):
    out = {}
    for it in _sources(a.file):
        f = sc.scan(it.source)
        out[it.name] = {"summary": sc.summarize(f), "findings": [x.asdict() for x in f if x.severity != "info"]}
        if not a.json:
            print(sc.render_text(f, it.name))
    if a.json:
        print(json.dumps(out, indent=2))


def cmd_port(a):
    results = []
    for it in _sources(a.file):
        r = hipify.port(it.source, prefer_clang=a.clang, name=it.name)
        results.append((it, r))
    if a.output:
        with open(a.output, "w", encoding="utf-8") as f:
            for it, r in results:
                f.write(f"// ---- {it.name} ({r.engine}) ----\n{r.source}\n")
    if a.report:
        with open(a.report, "w", encoding="utf-8") as f:
            json.dump({it.name: r.report() for it, r in results}, f, indent=2)
    for it, r in results:
        s = r.report()["scan"]["counts"]
        print(f"{it.name}: engine={r.engine} replaced={sum(r.replacements.values())} unconverted={len(r.unconverted)} "
              f"blockers={s['blocker']} warnings={s['warn']}")
        for n in r.notes:
            print("  note:", n)
    if not a.output:
        for it, r in results:
            print(r.source)


def cmd_compile(a):
    defs = dict(d.split("=", 1) for d in a.define)
    try:
        rt = HipRuntime.load()
    except HipUnavailable as e:
        sys.exit(f"no HIP runtime: {e}")
    for it in _sources(a.file):
        try:
            code = rt.compile(it.source, it.name.replace(":", "_") + ".cu", defines=defs, nvrtc_options=["--gpu-architecture=compute_80"])
            print(f"{it.name}: OK, {len(code.data)} bytes of code object for {rt.arch}")
        except CompileError as e:
            print(f"{it.name}: FAILED\n{e.log}")
            sys.exit(1)


def cmd_vulkan(a):
    blob = vulkan.glsl_to_spirv(open(a.file, encoding="utf-8").read())
    print(f"{a.file}: SPIR-V OK, {len(blob)} bytes")
    if a.output:
        open(a.output, "wb").write(blob)


def main(argv=None):
    p = argparse.ArgumentParser(prog="cudaport", description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = p.add_subparsers(dest="cmd", required=True)
    sub.add_parser("doctor").set_defaults(fn=cmd_doctor)
    for name, fn in (("extract", cmd_extract), ("scan", cmd_scan), ("port", cmd_port), ("compile", cmd_compile)):
        s = sub.add_parser(name)
        s.add_argument("file")
        s.set_defaults(fn=fn)
        if name == "scan":
            s.add_argument("--json", action="store_true")
        if name == "port":
            s.add_argument("-o", "--output")
            s.add_argument("--report")
            s.add_argument("--clang", action="store_true", help="try hipify-clang first (needs a CUDA SDK)")
        if name == "compile":
            s.add_argument("--define", action="append", default=[])
    s = sub.add_parser("vulkan")
    s.add_argument("file")
    s.add_argument("-o", "--output")
    s.set_defaults(fn=cmd_vulkan)
    a = p.parse_args(argv)
    a.fn(a)


if __name__ == "__main__":
    main()
