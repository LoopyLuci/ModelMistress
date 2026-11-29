#!/usr/bin/env python3
"""Keep Rigel's model architectures in step with the llama.cpp that ModelMistress bundles.

Rigel is llama.cpp plus ModelMistress's own changes (HIP on Windows, paged experts, layer read-ahead). It lags the
bundled llama.cpp, and a model whose architecture Rigel does not know fails to load. Three commands:

  report [--rigel DIR] [--llama DIR]
      Which architectures llama.cpp has that Rigel lacks. Exit code 1 if there are any, so CI can run it.
  base   [--rigel DIR] [--llama DIR]
      The llama.cpp commit Rigel was cut from (best match by file contents).
  merge  [--rigel DIR] [--llama DIR] [--work DIR] [--upstream REV] [--base REV]
      Set up the merge: a scratch worktree of the llama.cpp repository at Rigel's base, Rigel's tree committed over
      it, and the upstream commit merged in. Prints the conflicted files. Resolving them is the work; see
      docs/rigel-sync.md for how and for what Rigel changes.

Defaults: --rigel engines/rigel, --llama engines/llama.cpp (the repository's submodules), --upstream HEAD of --llama.
Needs git and Python 3.
"""
import argparse
import os
import re
import shutil
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
ARCH_RE = re.compile(r'\{\s*LLM_ARCH_([A-Z0-9_]+)\s*,\s*"([^"]+)"\s*\}')

# Files Rigel did not change: a commit whose copy equals Rigel's is a candidate for the base.
STABLE_FILES = [
    "src/llama-vocab.cpp", "src/llama-sampler.cpp", "src/unicode.cpp", "src/llama-grammar.cpp",
    "ggml/src/ggml-quants.c", "src/llama-chat.cpp", "src/llama-impl.cpp", "ggml/src/ggml-alloc.c",
]
# Files Rigel did change, but only a little: the base is where they differ from Rigel's least.
PROBE_FILES = [
    "src/llama-model.cpp", "src/llama-graph.cpp", "src/llama-arch.cpp", "src/llama-model-loader.cpp",
    "src/llama-hparams.cpp", "src/models/models.h",
]


def git(repo, *args, check=True, env=None):
    cmd = ["git", "-c", "safe.directory=*", "-C", str(repo), *args]
    r = subprocess.run(cmd, capture_output=True, text=True, encoding="utf-8", errors="replace", env=env)
    if check and r.returncode != 0:
        raise SystemExit(f"git {' '.join(args)} failed in {repo}:\n{r.stderr.strip()}")
    return r.stdout


def archs(src_dir):
    """Architecture names of a llama.cpp tree, from the name table in src/llama-arch.cpp."""
    text = (Path(src_dir) / "src" / "llama-arch.cpp").read_text(encoding="utf-8", errors="replace")
    table = text.split("LLM_ARCH_NAMES", 1)[-1].split("};", 1)[0]
    return {name: enum for enum, name in ARCH_RE.findall(table) if name != "(unknown)"}


def cmd_report(a):
    rigel, llama = archs(a.rigel), archs(a.llama)
    missing = sorted(set(llama) - set(rigel))
    extra = sorted(set(rigel) - set(llama))
    print(f"llama.cpp: {len(llama)} architectures; Rigel: {len(rigel)}")
    if missing:
        print(f"\nRigel cannot load {len(missing)} architectures that llama.cpp can:")
        for n in missing:
            print(f"  {n}")
    if extra:
        print(f"\nOnly in Rigel: {', '.join(extra)}")
    if not missing:
        print("Rigel knows every architecture llama.cpp knows.")
    return 1 if missing else 0


def find_base(llama, rigel):
    """The llama.cpp commit closest to Rigel: fewest differing lines over PROBE_FILES, among the commits around the
    ones whose copy of a STABLE_FILES file equals Rigel's."""
    llama, rigel = Path(llama), Path(rigel)
    hits = {}
    for f in STABLE_FILES:
        h = git(llama, "hash-object", str(rigel / f), check=False).strip()
        if not h:
            continue
        for c in git(llama, "log", "--format=%H", f"--find-object={h}", "--", f, check=False).split("\n")[:3]:
            if c:
                hits[c] = hits.get(c, 0) + 1
    if not hits:
        raise SystemExit("no llama.cpp commit matches Rigel's unmodified files; pass --base")
    seeds = sorted(hits, key=hits.get, reverse=True)[:3]
    window = []
    for s in seeds:
        window += git(llama, "rev-list", "--max-count=400", s).split()
    env = dict(os.environ, GIT_DIR=git(llama, "rev-parse", "--absolute-git-dir").strip(), GIT_WORK_TREE=str(rigel))
    best = None
    for c in list(dict.fromkeys(window))[::3]:
        out = subprocess.run(["git", "-c", "safe.directory=*", "diff", "--numstat", c, "--", *PROBE_FILES],
                             capture_output=True, text=True, env=env).stdout
        n = sum(int(x) for line in out.splitlines() for x in line.split()[:2] if x.isdigit())
        if best is None or n < best[0]:
            best = (n, c)
    return best[1], best[0]


def cmd_base(a):
    commit, n = find_base(a.llama, a.rigel)
    print(f"{commit}  ({n} differing lines over the core files)")
    print(git(a.llama, "log", "-1", "--format=%h %ad %s", "--date=short", commit).strip())
    return 0


def copy_tree(src, dst):
    for item in Path(src).iterdir():
        if item.name == ".git":
            continue
        target = Path(dst) / item.name
        if item.is_dir():
            shutil.copytree(item, target, dirs_exist_ok=True)
        else:
            shutil.copy2(item, target)


def cmd_merge(a):
    llama, rigel, work = Path(a.llama), Path(a.rigel), Path(a.work)
    base = a.base or find_base(llama, rigel)[0]
    up = git(llama, "rev-parse", a.upstream).strip()
    if work.exists():
        raise SystemExit(f"{work} exists; remove it (git worktree remove) or pass --work")
    branch = "rigel-merge-" + up[:8]
    git(llama, "worktree", "add", "-b", branch, str(work), base)
    # Rigel's tree over the base: drop the base's files, copy Rigel's
    for p in git(work, "ls-files").split("\n"):
        if p:
            try:
                (work / p).unlink()
            except OSError:
                pass
    copy_tree(rigel, work)
    ident = ["-c", "user.name=rigel-sync", "-c", "user.email=rigel-sync@localhost"]
    git(work, "add", "-A")
    git(work, *ident, "commit", "-q", "-m", f"Rigel snapshot over llama.cpp {base[:9]}")
    git(work, *ident, "merge", "--no-commit", up, check=False)
    conflicts = [p for p in git(work, "diff", "--name-only", "--diff-filter=U").split("\n") if p]
    print(f"base {base[:9]}, upstream {up[:9]}, worktree {work} (branch {branch})")
    print(f"{len(conflicts)} conflicted files (hunks, file):")
    for p in conflicts:
        text = (work / p).read_text(encoding="utf-8", errors="replace")
        print(f"  {text.count(chr(10) + '<<<<<<< ') + text.startswith('<<<<<<< '):3d}  {p}")
    print("\nResolve them (docs/rigel-sync.md), build (docs/rigel.md), test, then commit the merge and copy the tree to Rigel.")
    return 0


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("command", choices=["report", "base", "merge"])
    ap.add_argument("--rigel", default=str(ROOT / "engines" / "rigel"))
    ap.add_argument("--llama", default=str(ROOT / "engines" / "llama.cpp"))
    ap.add_argument("--work", default=str(ROOT.parent / "rigel-merge"))
    ap.add_argument("--upstream", default="HEAD")
    ap.add_argument("--base", default=None)
    a = ap.parse_args()
    sys.exit({"report": cmd_report, "base": cmd_base, "merge": cmd_merge}[a.command](a))


if __name__ == "__main__":
    main()
