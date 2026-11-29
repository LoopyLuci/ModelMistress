"""The Python half of Nemotron image generation (docs/nemotron.md).

The hub runs this file with the interpreter of its own virtual environment, once per stage:

    python sidecar.py <command> <request.json>

and reads the last line of standard output that starts with `MM_RESULT ` (a JSON object with `ok`). Commands:

  probe    what is installed: torch, transformers, the device the decoder would use
  prompt   the chat prompt of a request as token ids, and the token ranges of the image vocabulary
  decode   visual codes to a PNG with NVIDIA's L24SQ decoder

The hub checks the SHA-256 of NVIDIA's own code files before it runs this (trust_remote_code runs them), and this file
never opens a network connection: every model is loaded with local_files_only.
"""

import json
import os
import sys
import time

os.environ.setdefault("HF_HUB_OFFLINE", "1")
os.environ.setdefault("TRANSFORMERS_OFFLINE", "1")

SYSTEM_PROMPT = (
    "Generate an image matching the requested resolution "
    "by detailing the color, quantity, text, shape, size, "
    "texture, spatial relationships of the objects and background."
)


def _tokenizer(hf_dir):
    from transformers import AutoTokenizer

    return AutoTokenizer.from_pretrained(hf_dir, trust_remote_code=True, local_files_only=True)


def probe(req):
    import torch
    import transformers

    device = "cpu"
    name = None
    if torch.cuda.is_available():  # ROCm builds of torch answer here too
        device = "cuda"
        name = torch.cuda.get_device_name(0)
    return {
        "torch": torch.__version__,
        "hip": getattr(torch.version, "hip", None),
        "cuda": torch.version.cuda,
        "transformers": transformers.__version__,
        "device": device,
        "device_name": name,
    }


def prompt(req):
    tok = _tokenizer(req["hf_dir"])
    messages = [
        {"role": "system", "content": SYSTEM_PROMPT},
        {"role": "user", "content": f"Generate a {req['width']}x{req['height']} image.\n\n{req['prompt']}"},
    ]
    ids = tok.apply_chat_template(
        messages,
        tokenize=True,
        add_generation_prompt=True,
        enable_thinking=False,
        return_tensors=None,
    )
    if hasattr(ids, "keys"):
        ids = ids["input_ids"]
    if hasattr(ids, "tolist"):
        ids = ids.tolist()
    if len(ids) and isinstance(ids[0], list):
        ids = ids[0]
    header = tok.encode(f"height={req['height']} width={req['width']}", add_special_tokens=False)
    # what the model writes before the header: a newline and the image start marker. Giving it the header as well
    # fixes the size (left to itself it wrote another width for sizes other than 1024 x 1024).
    newline = tok.encode(chr(10), add_special_tokens=False)
    start = tok.convert_tokens_to_ids("<|img_start|>")
    return {
        "prefill_ids": [int(x) for x in newline] + [int(start)] + [int(x) for x in header],
        "ids": [int(x) for x in ids],
        "ranges": tok.unitron_token_ranges,
        "header_ids": [int(x) for x in header],
    }


def decode(req):
    import re

    import torch
    from PIL import Image
    from transformers import AutoModel

    hf_dir = req["hf_dir"]
    width, height = int(req["width"]), int(req["height"])

    # the size the model wrote into its header must be the size that was asked for
    header = _tokenizer(hf_dir).decode(req["header_ids"], skip_special_tokens=False)
    m = re.search(r"height=(\d+)\s+width=(\d+)", header)
    if not m:
        return {"ok": False, "kind": "header", "error": f"no size in the header: {header!r}"}
    if (int(m.group(1)), int(m.group(2))) != (height, width):
        return {
            "ok": False,
            "kind": "header",
            "error": f"the model wrote {m.group(2)}x{m.group(1)} in its header, not {width}x{height}",
        }

    want = req.get("device", "auto")
    device = "cuda" if want in ("auto", "cuda") and torch.cuda.is_available() else "cpu"
    t0 = time.perf_counter()
    decoder = (
        AutoModel.from_pretrained(
            os.path.join(hf_dir, "Nemotron-Labs-Image-Tokenizer"),
            trust_remote_code=True,
            local_files_only=True,
            dtype=torch.bfloat16,
        )
        .to(device)
        .eval()
    )
    loaded = time.perf_counter() - t0
    grid = (height // 16, width // 16)
    indices = torch.tensor(req["codes"], dtype=torch.long, device=device)
    t1 = time.perf_counter()
    with torch.inference_mode():
        out = decoder.pack_decode(indices_list=[indices], grid_sizes=[grid])[0]
    if device == "cuda":
        torch.cuda.synchronize()
    seconds = time.perf_counter() - t1
    if not torch.isfinite(out).all().item():
        return {"ok": False, "kind": "pixels", "error": "the decoder returned non-finite pixels"}
    pixels = ((out.float().clamp(-1, 1) + 1) / 2 * 255).round().to(torch.uint8).permute(1, 2, 0).cpu().numpy()
    image = Image.fromarray(pixels)
    if image.size != (width, height):
        return {"ok": False, "kind": "pixels", "error": f"decoded {image.size}, wanted {(width, height)}"}
    image.save(req["out"], format="PNG")
    return {"device": device, "load_seconds": round(loaded, 2), "decode_seconds": round(seconds, 2)}


COMMANDS = {"probe": probe, "prompt": prompt, "decode": decode}


def main():
    if len(sys.argv) != 3 or sys.argv[1] not in COMMANDS:
        print("MM_RESULT " + json.dumps({"ok": False, "error": "usage: sidecar.py probe|prompt|decode request.json"}))
        return 2
    with open(sys.argv[2], encoding="utf-8") as f:
        req = json.load(f)
    try:
        out = COMMANDS[sys.argv[1]](req)
        out.setdefault("ok", True)
    except Exception as e:  # reported to the hub, which says it in the error
        out = {"ok": False, "kind": "exception", "error": f"{type(e).__name__}: {e}"}
    print("MM_RESULT " + json.dumps(out), flush=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
