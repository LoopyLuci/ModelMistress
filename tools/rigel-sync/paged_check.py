#!/usr/bin/env python3
"""Does Rigel's paged-experts path still give the same answer as loading every weight on the GPU?

The check a merge with llama.cpp must pass (docs/rigel-sync.md). It writes a tiny random mixture-of-experts model (a
Mixtral-style `llama` GGUF with separate gate, up and down expert tensors, so the pager accepts it), starts the given
rigel-server three ways (all weights on the GPU; paged with 36 slots; paged with 14 slots, fewer than the 16 experts)
and asks each for 300 greedy tokens after a short and a long (more than 64 tokens: it leaves the slot pool) prompt.
The three must produce the same tokens. The weights are random, so the text is noise; only the agreement matters.

  python tools/rigel-sync/paged_check.py --server path/to/rigel-server.exe [--work DIR]

Needs numpy, the gguf package of engines/llama.cpp (gguf-py) and a GPU Rigel can use. On Windows the HIP SDK's bin
folder must be on PATH (rigel-server.exe needs its DLLs). Do not pass `-lm none` to a paged run: that turns mmap off,
and a paged load then leaves the host copy of the experts empty, which a batch of more than 64 tokens reads.
Exit code 0 if all three agree, 1 if not, 2 if a server did not start.
"""
import argparse
import json
import subprocess
import sys
import time
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
N_LAYER, N_EMBD, N_HEAD, N_FF, N_EXPERT, N_USED = 6, 256, 8, 512, 16, 2
BAN = [[i, False] for i in list(range(0, 3)) + list(range(131, 259))]  # EOS and non-ASCII bytes: keep the text valid
PROMPTS = ["The quick brown fox", "Hello there, this is a longer prompt that has to be split over several chunks " * 4]


def make_model(path, gguf_py):
    import numpy as np

    sys.path.insert(0, str(gguf_py))
    import gguf
    from gguf import GGMLQuantizationType as Q

    rng = np.random.default_rng(1234)
    tokens = [b"<unk>", b"<s>", b"</s>"] + [f"<0x{i:02X}>".encode() for i in range(256)]
    types = [gguf.TokenType.UNKNOWN, gguf.TokenType.CONTROL, gguf.TokenType.CONTROL] + [gguf.TokenType.BYTE] * 256
    w = gguf.GGUFWriter(str(path), "llama")
    w.add_name("tiny-moe-test")
    w.add_context_length(2048)
    w.add_embedding_length(N_EMBD)
    w.add_block_count(N_LAYER)
    w.add_feed_forward_length(N_FF)
    w.add_head_count(N_HEAD)
    w.add_head_count_kv(N_HEAD // 2)
    w.add_layer_norm_rms_eps(1e-5)
    w.add_rope_dimension_count(N_EMBD // N_HEAD)
    w.add_expert_count(N_EXPERT)
    w.add_expert_used_count(N_USED)
    w.add_file_type(gguf.LlamaFileType.MOSTLY_Q8_0)
    w.add_tokenizer_model("llama")
    w.add_token_list(tokens)
    w.add_token_scores([0.0] * len(tokens))
    w.add_token_types(types)
    w.add_bos_token_id(1)
    w.add_eos_token_id(2)
    w.add_unk_token_id(0)
    w.add_add_bos_token(True)

    def rnd(*shape, std=0.0625):  # about 1/sqrt(fan in): the activations stay well scaled, so rounding stays small
        return (rng.standard_normal(shape) * std).astype(np.float32)

    def put(name, arr, q=None):
        w.add_tensor(name, arr) if q is None else w.add_tensor(name, gguf.quants.quantize(arr, q), raw_dtype=q)

    put("token_embd.weight", rnd(len(tokens), N_EMBD, std=1.0))
    put("output_norm.weight", np.ones(N_EMBD, dtype=np.float32))
    put("output.weight", rnd(len(tokens), N_EMBD, std=0.1))
    for i in range(N_LAYER):
        b = f"blk.{i}."
        put(b + "attn_norm.weight", np.ones(N_EMBD, dtype=np.float32))
        put(b + "attn_q.weight", rnd(N_EMBD, N_EMBD), Q.Q8_0)
        put(b + "attn_k.weight", rnd(N_EMBD // 2, N_EMBD), Q.Q8_0)
        put(b + "attn_v.weight", rnd(N_EMBD // 2, N_EMBD), Q.Q8_0)
        put(b + "attn_output.weight", rnd(N_EMBD, N_EMBD), Q.Q8_0)
        put(b + "ffn_norm.weight", np.ones(N_EMBD, dtype=np.float32))
        put(b + "ffn_gate_inp.weight", rnd(N_EXPERT, N_EMBD, std=0.3))
        put(b + "ffn_gate_exps.weight", rnd(N_EXPERT, N_FF, N_EMBD), Q.Q8_0)
        put(b + "ffn_up_exps.weight", rnd(N_EXPERT, N_FF, N_EMBD), Q.Q8_0)
        put(b + "ffn_down_exps.weight", rnd(N_EXPERT, N_EMBD, N_FF, std=0.044), Q.Q8_0)
    w.write_header_to_file()
    w.write_kv_data_to_file()
    w.write_tensors_to_file()
    w.close()


def run_case(server, model, log, port, extra):
    cmd = [server, "-m", str(model), "--port", str(port), "-c", "2048", "-ngl", "999", "-np", "1", "--no-warmup", *extra]
    with open(log, "wb") as lf:
        p = subprocess.Popen(cmd, stdout=lf, stderr=subprocess.STDOUT)
        try:
            t0 = time.time()
            while True:
                try:
                    with urllib.request.urlopen(f"http://127.0.0.1:{port}/health", timeout=2) as r:
                        if r.status == 200:
                            break
                except OSError:
                    pass
                if p.poll() is not None or time.time() - t0 > 240:
                    return None
                time.sleep(1)
            outs = []
            for prompt in PROMPTS:
                body = json.dumps({"prompt": prompt, "n_predict": 300, "temperature": 0, "top_k": 1, "seed": 1,
                                   "cache_prompt": False, "ignore_eos": True, "logit_bias": BAN,
                                   "return_tokens": True}).encode()
                req = urllib.request.Request(f"http://127.0.0.1:{port}/completion", body,
                                             {"Content-Type": "application/json"})
                with urllib.request.urlopen(req, timeout=600) as r:
                    outs.append(json.loads(r.read()).get("tokens") or [])
            return outs
        finally:
            p.kill()
            p.wait()


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--server", required=True, help="the rigel-server executable to check")
    ap.add_argument("--work", default=str(ROOT.parent / "rigel-paged-check"), help="where the model and the logs go")
    ap.add_argument("--gguf-py", default=str(ROOT / "engines" / "llama.cpp" / "gguf-py"))
    ap.add_argument("--port", type=int, default=7931)
    a = ap.parse_args()
    work = Path(a.work)
    work.mkdir(parents=True, exist_ok=True)
    model = work / "tiny-moe-q8.gguf"
    if not model.is_file():
        make_model(model, a.gguf_py)
    cases = [("plain", []), ("paged-36", ["--moe-direct-io", "--moe-slots", "36"]),
             ("paged-14", ["--moe-direct-io", "--moe-slots", "14"])]
    results = {}
    for i, (name, extra) in enumerate(cases):
        out = run_case(a.server, model, work / f"{name}.log", a.port + i, extra)
        if out is None:
            print(f"{name}: the server did not start (log: {work / (name + '.log')})")
            return 2
        results[name] = out
        print(f"{name}: {[len(o) for o in out]} tokens")
    ref = results["plain"]
    bad = False
    for name, out in results.items():
        for k, (x, y) in enumerate(zip(ref, out)):
            d = next((j for j in range(min(len(x), len(y))) if x[j] != y[j]), None)
            if d is not None or len(x) != len(y):
                print(f"FAIL {name}, prompt {k}: differs from plain at token {d} (lengths {len(x)} and {len(y)})")
                bad = True
    print("paged experts differ from plain" if bad else "paged experts give the same tokens as plain: OK")
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
