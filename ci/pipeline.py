#!/usr/bin/env python3
"""ModelMistress's local CI/CD pipeline: everything a change must pass before it is pushed, on this machine.

    python ci/pipeline.py              every stage
    python ci/pipeline.py --fast       preflight, static, dashboard, gui, tests
    python ci/pipeline.py --only smoke
    python ci/pipeline.py --install-hook   run it on every `git push` (skip once: MM_SKIP_PIPELINE=1)

Stages:
  preflight  cargo is new enough, disk space, the git state
  static     rustfmt on the core's files; clippy -D warnings on the core and CLI (the legacy modules' lints are
             allowed in src/lib.rs); no secret-shaped strings or files over 5 MB in the push
  dashboard  the web dashboard (frontend/): npm ci from the lock file, vue-tsc type-check, Vitest, vite build into
             frontend/dist, which the hub embeds in its next build
  gui        the Python desktop GUI (gui/): its pytest suite under the offscreen Qt platform (needs PySide6 and
             pytest: pip install -r gui/requirements-dev.txt)
  tests      cargo test on the core and CLI
  build      the release binary, with llama.cpp built in when engines/llama.cpp is checked out and cmake is here
  smoke      a real hub in a throwaway home: health, a refused caller without the token, 13+ operations, the
             catalog, the OpenAI model list, errors for unknown operations, models and bad input, the MCP bridge, a
             clean stop. With llama-server and a model of 2 GB or less on this machine (the settings in the user's
             ModelMistress home, or MM_SMOKE_CONFIG, are reused), also a real chat, a streamed chat, and no
             llama-server left after the stop.

Only one run at a time (a lock left by a crashed run is taken over); every command has a timeout that kills its
whole process tree; each run writes ci/logs/<time>.log and ci/reports/latest.json.
Set CARGO_TARGET_DIR to build somewhere else (fast storage).
"""
from __future__ import annotations

import argparse
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
LOGS, REPORTS = ROOT / "ci" / "logs", ROOT / "ci" / "reports"
LOCK = ROOT / "ci" / ".pipeline.lock"
FRONTEND = ROOT / "frontend"
STAGES = ["preflight", "static", "dashboard", "gui", "tests", "build", "smoke"]
FAST_STAGES = ["preflight", "static", "dashboard", "gui", "tests"]
FMT_CLEAN = ["src/catalog.rs", "src/engine.rs", "src/hub.rs", "src/client.rs", "src/lib.rs", "src/pull.rs", "src/build.rs",
             "src/bin/model-mistress/main.rs"]                    # grow this as legacy modules are rebuilt
SECRET = re.compile(r"(sk-[A-Za-z0-9_-]{20,}|ghp_[A-Za-z0-9]{30,}|github_pat_|AKIA[0-9A-Z]{16}|"
                    r"-----BEGIN [A-Z ]*PRIVATE KEY|xox[baprs]-[A-Za-z0-9-]{10,}|AIza[0-9A-Za-z_-]{30,})")
EXE = ".exe" if os.name == "nt" else ""
NO_WINDOW = 0x08000000 if os.name == "nt" else 0
log_lines: list[str] = []


def say(text: str = "") -> None:
    print(text, flush=True)
    log_lines.append(text)


def kill_tree(pid: int) -> None:
    if os.name == "nt":
        subprocess.run(["taskkill", "/PID", str(pid), "/T", "/F"], capture_output=True)
    else:
        try:
            os.killpg(os.getpgid(pid), 9)
        except OSError:
            pass


def run(cmd: list[str], timeout: float = 1800, env: dict | None = None, cwd: Path = ROOT) -> tuple[int, str]:
    p = subprocess.Popen(cmd, cwd=cwd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, encoding="utf-8",
                         errors="replace", env={**os.environ, **(env or {})}, creationflags=NO_WINDOW,
                         start_new_session=os.name != "nt")
    try:
        out, _ = p.communicate(timeout=timeout)
    except subprocess.TimeoutExpired:
        kill_tree(p.pid)
        out = (p.communicate()[0] or "") + f"\n[timed out after {timeout:.0f}s]"
        return 124, out
    return p.returncode, out


def target_dir() -> Path:
    return Path(os.environ.get("CARGO_TARGET_DIR") or ROOT / "target")


# ---- stages ------------------------------------------------------------------------------------------------------------
# Windows only: the deepest file stable-diffusion.cpp's nested sub-build writes, below cargo's OUT_DIR
# (<target>/release/build/model-mistress-<16 hex>/out). Keep in step with src/build.rs.
SD_BELOW_OUT = ("/stable-diffusion.cpp-build/ggml/src/ggml-vulkan/vulkan-shaders-gen-prefix/src/"
                "vulkan-shaders-gen-build/CMakeFiles/CMakeScratch/TryCompile-xxxxxx/CMakeFiles/cmTC_xxxxx.dir/manifest.rc")
SD_MAX_DEEPEST_PATH = 243      # 241 builds; 244 fails in rc.exe with RC2136 "missing '=' in EXSTYLE=<flags>"


def deepest_build_path(target: str) -> int:
    """Length of the deepest path the bundled sd.cpp build creates under this target directory."""
    return len(target) + len("/release/build/model-mistress-0123456789abcdef/out") + len(SD_BELOW_OUT)


def target_dir_problem(target: str, windows: bool = os.name == "nt") -> str:
    if not windows or deepest_build_path(target) <= SD_MAX_DEEPEST_PATH:
        return ""
    return (f"CARGO_TARGET_DIR is too long ({deepest_build_path(target)} characters for the deepest build file, "
            f"{SD_MAX_DEEPEST_PATH} at most; rc.exe fails with RC2136): set a shorter one, a short folder near a "
            "drive's root (for example <drive>:\\t)")


def preflight() -> tuple[bool, str]:
    code, out = run(["cargo", "--version"], 60)
    if code != 0:
        return False, "cargo is not installed (https://rustup.rs)"
    ver = tuple(int(x) for x in re.findall(r"(\d+)\.(\d+)", out)[0])
    if ver < (1, 85):
        return False, f"cargo {out.split()[1]} is older than 1.85 (rustup update)"
    problem = target_dir_problem(str(target_dir().resolve()))
    if problem:
        return False, problem
    where = target_dir()
    while not where.exists() and where.parent != where:  # the drive the build will go to, even before it exists
        where = where.parent
    free = shutil.disk_usage(where).free / 1e9
    if free < 5:
        return False, f"only {free:.1f} GB free where the build goes"
    say(f"  ->     {out.strip()}; {free:.0f} GB free for the build")
    return True, ""


def changed_files() -> list[str]:
    code, out = run(["git", "diff", "--name-only", "--diff-filter=AM", "@{upstream}...HEAD"], 60)
    if code != 0:
        code, out = run(["git", "ls-files"], 60)
    return [f for f in out.splitlines() if f.strip()]


def static() -> tuple[bool, str]:
    code, out = run(["rustfmt", "--check", "--edition", "2021", *FMT_CLEAN], 300)
    if code != 0:
        return False, "rustfmt: these files need formatting (rustfmt --edition 2021 <file>):\n" + "\n".join(
            sorted({ln.split(" at line")[0] for ln in out.splitlines() if ln.startswith("Diff in")})[:20])
    code, out = run(["cargo", "clippy", "-p", "model-mistress", "-p", "model-mistress-cli", "--all-targets", "--",
                     "-D", "warnings"], 1800)
    if code != 0:
        errors = [ln for ln in out.splitlines() if ln.startswith("error") or ln.lstrip().startswith("-->")]
        return False, "clippy:\n" + "\n".join(errors[:30])
    say("  ->     rustfmt clean; clippy -D warnings clean")
    bad = []
    for f in changed_files():
        p = ROOT / f
        if not p.is_file() or p.resolve() == Path(__file__).resolve():     # this file holds the patterns themselves
            continue
        if p.stat().st_size > 5_000_000:
            bad.append(f"{f}: over 5 MB")
            continue
        try:
            if SECRET.search(p.read_text(encoding="utf-8", errors="ignore")):
                bad.append(f"{f}: a secret-shaped string")
        except OSError:
            pass
    if bad:
        return False, "the push would add:\n" + "\n".join(bad)
    return True, ""


def dashboard() -> tuple[bool, str]:
    npm = shutil.which("npm")
    if not npm:
        return False, "npm is not installed (https://nodejs.org)"
    for args in (["ci"], ["run", "typecheck"], ["run", "test"], ["run", "build"]):
        code, out = run([npm, *args], 900, cwd=FRONTEND)
        if code != 0:
            return False, f"npm {' '.join(args)} failed:\n" + "\n".join(out.splitlines()[-25:])
    if not (FRONTEND / "dist" / "index.html").is_file():
        return False, "frontend/dist/index.html was not built"
    say("  ->     type-check, unit tests and build clean; frontend/dist is current")
    return True, ""


def gui_python() -> str:
    # The interpreter the GUI stage tests with: MM_GUI_PYTHON when set (a venv that holds the pinned gui requirements).
    return os.environ.get("MM_GUI_PYTHON") or sys.executable


def gui() -> tuple[bool, str]:
    text = "".join((ROOT / "gui" / name).read_text(encoding="utf-8") for name in ("requirements.txt", "requirements-dev.txt"))
    pins = dict(re.findall(r"^([A-Za-z0-9_.-]+)==(\S+)", text, re.MULTILINE))
    probe = "import importlib.metadata as m, json, sys; print(json.dumps({n: m.version(n) for n in sys.argv[1:]}))"
    code, out = run([gui_python(), "-c", probe, *pins], 120)
    try:
        installed = json.loads(out.strip().splitlines()[-1]) if code == 0 else {}
    except (ValueError, IndexError):
        installed = {}
    wrong = [f"{n} {installed.get(n, 'missing')} (pinned {v})" for n, v in pins.items() if installed.get(n) != v]
    if wrong:
        return False, "the GUI's packages differ from gui/requirements*.txt: " + ", ".join(wrong) + \
            f"\npip install -r gui/requirements-dev.txt   (into {gui_python()}; MM_GUI_PYTHON picks another)"
    code, out = run([gui_python(), "-m", "pytest", "gui/tests", "-q", "-p", "no:cacheprovider"], 900,
                    env={"QT_QPA_PLATFORM": "offscreen"})
    if code != 0:
        # The exit code says whether pytest failed or the process died (a Windows crash code shows as its hex value).
        return False, f"pytest exited with code {code} (0x{code & 0xFFFFFFFF:08X})\n" + "\n".join(out.splitlines()[-30:])
    say(f"  ->     {(out.strip().splitlines() or [''])[-1]}")
    return True, ""


def tests() -> tuple[bool, str]:
    code, out = run(["cargo", "test", "-p", "model-mistress", "-p", "model-mistress-cli", "--quiet"], 3600)
    results = re.findall(r"test result: (\w+)\. (\d+) passed; (\d+) failed", out)
    passed, failed = sum(int(r[1]) for r in results), sum(int(r[2]) for r in results)
    if code != 0:
        fails = [ln for ln in out.splitlines() if "FAILED" in ln or "panicked" in ln][:15]
        return False, f"{failed} failed, {passed} passed:\n" + "\n".join(fails or out.splitlines()[-25:])
    say(f"  ->     {passed} tests passed")
    return True, ""


def build() -> tuple[bool, str]:
    cmd = ["cargo", "build", "--release", "-p", "model-mistress"]
    if (ROOT / "engines" / "llama.cpp" / "CMakeLists.txt").is_file() and shutil.which("cmake"):
        cmd += ["--features", "bundled-engine"]   # llama.cpp built in, as it ships; the smoke test then uses it
        say("  ->     with the built-in llama.cpp")
    else:
        say("  [--]   without the built-in llama.cpp (no engines/llama.cpp checkout, or no cmake)")
    code, out = run(cmd, 3600)
    if code != 0:
        return False, "\n".join(out.splitlines()[-25:])
    if not (target_dir() / "release" / f"model-mistress{EXE}").is_file():
        return False, f"model-mistress{EXE} was not built"
    return True, ""


def http(method: str, url: str, token: str = "", body: bytes | None = None, timeout: float = 20) -> tuple[int, bytes]:
    headers = {"Content-Type": "application/json", **({"Authorization": f"Bearer {token}"} if token else {})}
    req = urllib.request.Request(url, data=body, method=method, headers=headers)
    try:
        with urllib.request.urlopen(req, timeout=timeout) as r:
            return r.status, r.read()
    except urllib.error.HTTPError as e:
        return e.code, e.read()


def user_home() -> Path:
    # Same rule as the hub's default_home(): MM_HOME (trimmed, not expanded) when set, else the platform folder.
    mm_home = os.environ.get("MM_HOME", "").strip()
    if mm_home:
        return Path(mm_home)
    if os.name == "nt":
        return Path(os.environ.get("LOCALAPPDATA", Path.home())) / "ModelMistress"
    return Path(os.environ.get("XDG_DATA_HOME", Path.home() / ".local" / "share")) / "ModelMistress"


def pids_alive(pids: list[int]) -> list[int]:
    alive = []
    for pid in pids:
        if os.name == "nt":
            out = subprocess.run(["tasklist", "/FI", f"PID eq {pid}", "/NH"], capture_output=True, text=True).stdout
            if str(pid) in out:
                alive.append(pid)
        else:
            try:
                os.kill(pid, 0)
                alive.append(pid)
            except OSError:
                pass
    return alive


NOT_CHAT_ARCH = {"clip", "sd", "sd3", "flux", "whisper", "wavtokenizer-dec"}
NOT_CHAT_NAME = re.compile(r"embed|rerank", re.IGNORECASE)


def chat_model(m: dict) -> bool:
    """A model a chat can talk to: the dashboard's rule (no speech, vision, image or embedding/reranking models)."""
    return (m.get("source") not in ("whisper", "vision") and not m.get("kind") and not m.get("vision")
            and m.get("architecture") not in NOT_CHAT_ARCH and not NOT_CHAT_NAME.search(str(m.get("id", ""))))


def smoke() -> tuple[bool, str]:
    exe = target_dir() / "release" / f"model-mistress{EXE}"
    home = Path(tempfile.mkdtemp(prefix="mm-smoke-"))
    settings = Path(os.environ.get("MM_SMOKE_CONFIG") or user_home() / "config.toml")
    if settings.is_file():
        shutil.copy(settings, home / "config.toml")
    proc = subprocess.Popen([str(exe), "--home", str(home), "serve"], stdout=subprocess.DEVNULL,
                            stderr=subprocess.DEVNULL, creationflags=NO_WINDOW, start_new_session=os.name != "nt")
    children: list[int] = []
    try:
        control = home / "control.json"
        for _ in range(300):
            if control.is_file():
                break
            time.sleep(0.1)
        else:
            return False, "the hub wrote no control file within 30 s"
        c = json.loads(control.read_text(encoding="utf-8"))
        url, tok = c["url"], c["token"]

        def call(op: str, args: dict | None = None, timeout: float = 20) -> tuple[int, dict]:
            status, body = http("POST", f"{url}/v1/call/{op}", tok, json.dumps(args or {}).encode(), timeout)
            return status, json.loads(body or b"{}")

        checks = []
        checks.append(("health", http("GET", url + "/v1/health")[0] == 200))
        checks.append(("a caller without the token is refused", http("GET", url + "/v1/models")[0] == 401))
        status, body = http("GET", url + "/v1/operations", tok)
        checks.append(("13+ operations", status == 200 and len(json.loads(body)["operations"]) >= 13))
        status, models = call("model.list")
        checks.append(("the catalog lists", status == 200 and isinstance(models.get("result"), list)))
        status, body = http("GET", url + "/v1/models", tok)
        checks.append(("the OpenAI model list", status == 200 and json.loads(body)["object"] == "list"))
        status, body = http("GET", url + "/api/tags", tok)
        checks.append(("the Ollama tag list", status == 200 and isinstance(json.loads(body).get("models"), list)))
        status, body = http("GET", url + "/api/version", tok)
        checks.append(("the Ollama version", status == 200 and "version" in json.loads(body)))
        checks.append(("the Ollama API needs the token", http("GET", url + "/api/tags")[0] == 401))
        checks.append(("an unknown operation is a 404", call("no.such")[0] == 404))
        checks.append(("an unknown model is a 404", call("model.info", {"model": "no-such-model:x"})[0] == 404))
        checks.append(("a malformed input is a 400", call("model.load", {"model": 5})[0] == 400))
        status, st = call("service.status")
        live = st.get("result", {}).get("llama_server")
        small = sorted((m for m in models.get("result", []) if m.get("size_gb", 99) <= 2.0 and chat_model(m)),
                       key=lambda m: m["size_gb"])
        if live and small:
            model = small[0]["id"]
            say(f"  ->     live: {model} through {live}")
            # On the CPU with a small context: another hub may hold the GPU's memory, and this check is about the chat
            # path, not the VRAM planner. chat.complete then reuses the loaded copy.
            status, _ = call("model.load", {"model": model, "gpu_layers": 0, "ctx_size": 2048, "parallel": 1}, 300)
            checks.append(("the chat model loads on the CPU", status == 200))
            status, r = call("chat.complete", {"model": model, "prompt": "Say hello.", "max_tokens": 64}, 300)
            res = r.get("result", {})   # a thinking model may spend a short budget on reasoning alone
            checks.append(("a real chat answers", status == 200 and bool(res.get("text") or res.get("reasoning"))
                           and res.get("usage", {}).get("completion_tokens", 0) > 0))
            children = [m["pid"] for m in call("model.loaded")[1].get("result", [])]
            body = json.dumps({"model": model, "stream": True, "max_tokens": 8,
                               "messages": [{"role": "user", "content": "Hi"}]}).encode()
            status, raw = http("POST", url + "/v1/chat/completions", tok, body, 120)
            checks.append(("a streamed chat sends events", status == 200 and raw.count(b"data: ") >= 2))
        else:
            say("  [--]   live chat skipped: " + ("no llama-server configured" if not live else "no model of 2 GB or less"))
        def mcp_tools(*flags: str) -> set[str]:
            # The bridge's tools/list answer: the core tools by default, every operation with --all-tools.
            mcp = subprocess.run([str(exe), "--home", str(home), "mcp", *flags], input=
                                 '{"jsonrpc":"2.0","id":1,"method":"tools/list"}\n', capture_output=True, text=True,
                                 timeout=30, creationflags=NO_WINDOW)
            try:
                return {t["name"] for t in json.loads(mcp.stdout.splitlines()[0])["result"]["tools"]}
            except (ValueError, IndexError, KeyError):
                return set()

        core, every = mcp_tools(), mcp_tools("--all-tools")
        checks.append(("the MCP bridge lists the core tools", {"model_list", "chat_complete"} <= core))
        checks.append(("--all-tools lists more than the core set", 13 <= len(every) and core < every))
        http("POST", url + "/v1/service/stop", tok, b"{}")
        try:
            proc.wait(timeout=20)
            stopped = not control.exists()
        except subprocess.TimeoutExpired:
            stopped = False
        checks.append(("stops cleanly and removes its control file", stopped))
        if children:
            time.sleep(1)
            checks.append(("no llama-server is left behind", not pids_alive(children)))
        for name, ok in checks:
            say(f"  {'->  ' if ok else '[ERR]'}   {name}")
        failed = [n for n, ok in checks if not ok]
        return (not failed), ("failed: " + ", ".join(failed)) if failed else ""
    finally:
        if proc.poll() is None:
            kill_tree(proc.pid)
        for pid in pids_alive(children):
            kill_tree(pid)
        for _ in range(10):   # a just-killed process can still hold a file for a moment
            shutil.rmtree(home, ignore_errors=True)
            if not home.exists():
                break
            time.sleep(0.5)


FUNCS = {"preflight": preflight, "static": static, "dashboard": dashboard, "gui": gui, "tests": tests, "build": build,
         "smoke": smoke}


def install_hook() -> int:
    hook = ROOT / ".git" / "hooks" / "pre-push"
    hook.write_text("#!/bin/sh\n# ModelMistress: run the local pipeline before every push (skip once: MM_SKIP_PIPELINE=1)\n"
                    '[ -n "$MM_SKIP_PIPELINE" ] && exit 0\nexec python ci/pipeline.py\n', encoding="utf-8")
    hook.chmod(0o755)
    print(f"installed {hook}")
    return 0


PASS_MARK = ROOT / "ci" / ".pipeline-pass.json"
PASS_MARK_MAX_AGE_S = 6 * 3600


def _git(*args: str) -> str:
    return subprocess.run(["git", *args], cwd=ROOT, capture_output=True, text=True, encoding="utf-8",
                          errors="replace").stdout.strip()


def _tree_state() -> dict:
    # The commit, plus anything uncommitted, so a marker only counts for exactly the files that passed.
    return {"head": _git("rev-parse", "HEAD"),
            "dirty": _git("status", "--porcelain", "--untracked-files=all")}


def cached_pass_ok() -> bool:
    """True when a full pipeline run passed on exactly this commit and working tree recently."""
    try:
        mark = json.loads(PASS_MARK.read_text(encoding="utf-8"))
    except Exception:  # noqa: BLE001
        return False
    if not mark.get("passed") or mark.get("full") is not True:
        return False
    if time.time() - float(mark.get("time", 0)) > PASS_MARK_MAX_AGE_S:
        return False
    state = _tree_state()
    return mark.get("head") == state["head"] and mark.get("dirty") == state["dirty"]


def write_pass_mark(passed: bool, full: bool) -> None:
    try:
        if passed and full:
            PASS_MARK.write_text(json.dumps({**_tree_state(), "passed": True, "full": True, "time": time.time()}),
                                 encoding="utf-8")
        else:
            PASS_MARK.unlink(missing_ok=True)
    except Exception:  # noqa: BLE001
        pass


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--fast", action="store_true")
    ap.add_argument("--only", action="append", choices=STAGES)
    ap.add_argument("--install-hook", action="store_true")
    ap.add_argument("--pre-push", action="store_true",
                    help="hook mode: accept a recent full pass on this exact commit and tree, else run everything")
    a = ap.parse_args()
    if a.install_hook:
        return install_hook()
    if a.pre_push:
        # git opens the connection to the remote before this hook runs. A full run takes 10+ minutes, and
        # github.com (and other servers) close a connection that sits idle that long, so the push then dies
        # with exit 141 after the pipeline passed. If the same commit and tree already passed a full run,
        # return at once so the connection is not left idle.
        try:
            sys.stdin.read()  # drain the ref list git writes to the hook
        except Exception:  # noqa: BLE001
            pass
        if not a.only and not a.fast and cached_pass_ok():
            print(f"pre-push: reusing the full pipeline pass for {_git('rev-parse', '--short', 'HEAD')}")
            return 0
    for stream in (sys.stdout, sys.stderr):
        try:
            stream.reconfigure(errors="replace")
        except (AttributeError, ValueError):
            pass
    if LOCK.exists():
        try:
            pid = int(LOCK.read_text().strip() or 0)
            import psutil  # noqa: PLC0415
            alive = psutil.pid_exists(pid)
        except Exception:  # noqa: BLE001
            alive = False
        if alive:
            print(f"another pipeline run (pid {pid}) is going; wait for it", file=sys.stderr)
            return 1
    LOCK.write_text(str(os.getpid()))
    stages = a.only or (FAST_STAGES if a.fast else STAGES)
    results, t0 = [], time.time()
    try:
        for name in STAGES:
            say(f"\n=== {name} ===")
            if name not in stages:
                say("  [--]   not asked for")
                results.append((name, None, 0.0, ""))
                continue
            t = time.time()
            ok, msg = FUNCS[name]()
            dt = time.time() - t
            say(f"  {'[ok]' if ok else '[ERR]'}   {name} ({dt:.1f}s){' ' + msg if msg and ok else ''}")
            if not ok:
                say("  " + msg.replace("\n", "\n  "))
            results.append((name, ok, dt, msg))
            if not ok:
                break
    finally:
        LOCK.unlink(missing_ok=True)
    passed = all(ok is not False for _, ok, _, _ in results)
    say(f"\n=== Summary ===\n" + "\n".join(f"  {'[ok]' if ok else '[--]' if ok is None else '[ERR]'}   {n:<10} {dt:6.1f}s"
                                         for n, ok, dt, _ in results))
    say(f"\n  {'PASSED' if passed else 'FAILED'} in {time.time() - t0:.1f}s")
    LOGS.mkdir(parents=True, exist_ok=True)
    REPORTS.mkdir(parents=True, exist_ok=True)
    stamp = time.strftime("%Y%m%d-%H%M%S")
    (LOGS / f"{stamp}.log").write_text("\n".join(log_lines), encoding="utf-8")
    report = {"passed": passed, "at": stamp, "seconds": round(time.time() - t0, 1),
              "stages": [{"stage": n, "ok": ok, "seconds": round(dt, 1), "message": m} for n, ok, dt, m in results]}
    (REPORTS / "latest.json").write_text(json.dumps(report, indent=1), encoding="utf-8")
    with open(REPORTS / "history.jsonl", "a", encoding="utf-8") as f:
        f.write(json.dumps(report) + "\n")
    write_pass_mark(passed, not a.only and not a.fast)
    return 0 if passed else 1


if __name__ == "__main__":
    sys.exit(main())
