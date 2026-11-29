# Nemotron image generation

ModelMistress draws images with NVIDIA's **Nemotron-Labs-Image-30B-A3B**, an autoregressive model: a language model that
writes a picture as visual tokens (196,560 codes, one per 16 x 16 pixels), and a decoder that turns the codes into pixels.
It needs no CUDA: the token stage is the built-in llama.cpp (Vulkan on AMD), the decoder is PyTorch (CPU, or the GPU when
torch has one).

Measured here (RX 7900 XTX, 24 GB, Windows, Q4_0 GGUF, 1024 x 1024): 4,176 tokens in 56 s (74.6 tokens a second), then
47 s for the decoder on the CPU; a fox in a snowy forest from "A cinematic photograph of a red fox ...".

## What you need

| | |
|---|---|
| the GGUF | `AtomicChat/Nemotron-Labs-Image-30B-A3B-GGUF`, one file of 18.8 GB (Q4_0, Q2_K, Q3_K_S) to 65 GB (BF16); put it in a model folder. The whole file must fit on the card with room for the compute buffers (Q4_0 does on 24 GB; BF16 does not). |
| NVIDIA's folder | `nvidia/Nemotron-Labs-Image-30B-A3B` at revision `d7c2ba6a59a384080f0bdd5b1e846da03804cdd1`: the `*.json`, `*.py` and `*.jinja` files and `Nemotron-Labs-Image-Tokenizer/` (2.6 GB, the decoder). Put it in `<home>/nemotron/source`, or in a folder named `Nemotron-Labs-Image-30B-A3B-source` beside the GGUF, or name it with `MM_NEMOTRON_DIR`. The 60 GB of generator weights in that repository are **not** needed. |
| the decoder environment | `nemotron.install` makes a Python virtual environment in `<home>/nemotron/venv` (torch, transformers, einops, pillow, safetensors, numpy, jinja2, pinned). About 1 GB from PyPI. |

`nemotron.status` says what is found and what is missing. Nothing is downloaded by the hub: you fetch the model files
(and the install asks for `confirm: true` before it uses the network).

## Using it

```bash
model-mistress call nemotron.install '{"confirm": true, "wait": true}'
model-mistress call nemotron.status '{"probe": true}'
curl -H "Authorization: Bearer $TOKEN" http://127.0.0.1:7871/v1/images/generations \
     -d '{"model": "Nemotron-Labs-Image-30B-A3B-Q4_0", "prompt": "a red fox in the snow", "size": "1024x1024"}'
```

The model name is the GGUF's id (its file name without `.gguf`). `image.generate` and `/v1/images/generations` take the
same request as for the other image models, with these differences: `size` is a multiple of 16 on each side and the picture is about one megapixel
(0.85 to 1.2 times 1024 x 1024 pixels): 1024 x 1024, 880 x 1184 and 1248 x 832 were drawn, 768 x 768 and 512 x 512 came out
unfinished in three seeds each, so they are refused (400) before the model loads, `n` is at most 4 (the images are made one after another), `seed` works, and
`steps`, `cfg_scale`, `sampler` and `negative_prompt` do not apply (the card's sampling is fixed: temperature 0.9). Set the
`image_model` setting to the model's id to make it the answer to `dall-e-3` and an empty `model`.

## How it runs

1. The prompt is built by NVIDIA's own tokenizer and chat template (a short system prompt, then `Generate a WxH
   image.` and your text) in the Python sidecar.
2. **Every loaded chat model is unloaded**: the token stage wants the card. They load again on their next request.
3. The prompt is followed by the image start marker and the header (`height=H width=W`), so the model writes only the rows:
   left to write the header itself it chose another width for every size but 1024 x 1024 (880 x 1184 failed, then
   worked with the header given).
4. A `llama-server` of its own is started on a free port with the whole model on the GPU (`-ngl 99`, `-b 256 -ub 128`),
   asked once on `/completion` for the token ids, and stopped.
5. The tokens are checked: the start and end markers, the header, a grid of exactly `height / 16` rows of `width / 16`
   codes, every code in the image vocabulary. A sequence that is not the asked size is **refused and tried again with the
   next seed** (three tries), never decoded.
6. NVIDIA's L24SQ decoder makes the PNG, on the GPU when the environment's torch has one, else on the CPU.

Two things were measured that the arguments follow from: with only some layers on the GPU the generation fell from 75 to 0.03
tokens a second (a stall, not a slowdown), and at the default batch size the Vulkan buffers did not allocate beside 19 GB of
weights; the small batches fix that.

## Safety

`trust_remote_code` runs Python files from NVIDIA's repository. The hub checks the SHA-256 of every file that is code, the
tokenizer, and the chat template against the revision that was read (`nemotron.status` shows a mismatch), before every
run, and runs the sidecar with `python -I` and `HF_HUB_OFFLINE=1`. The sidecar is a file of the hub's own source (`src/nemotron/sidecar.py`)
that opens no network connection and starts no process. A folder that differs is refused with 422.

## Faster decoding

The decoder is 47 s on the CPU. Giving the environment a GPU torch makes it seconds: `nemotron.install` takes
`torch_index` (a ROCm or CUDA wheel index) and the decoder uses `cuda` whenever `torch.cuda.is_available()` (ROCm builds
answer there too). `nemotron.status {"probe": true}` reports the device. A native port of the decoder to ggml is not built.

## The GPTQ checkpoint

`StudioYebisu-ship-it/Nemotron-Labs-Image-30B-A3B-W5W4-GPTQ-24GB-ComfyUI` uses NVRTC CUDA kernels in a patched ComfyUI node
and cannot run on an AMD card without porting them (see `tools/cuda-port`, if present on your branch). ModelMistress does
not run it; the GGUF path above makes the same model on the GPU.

## Tests

The size, grid and token checks, the server and request arguments, the hash check of NVIDIA's folder and the sidecar
are unit tests (no GPU). The real model is an ignored test:

```bash
MM_TEST_NEMOTRON_GGUF=D:/Models/Nemotron-Labs-Image-30B-A3B-Q4_0.gguf \
MM_TEST_NEMOTRON_DIR=D:/Models/Nemotron-Labs-Image-30B-A3B-source \
MM_TEST_NEMOTRON_HOME=/path/to/a/home/with/nemotron/venv \
  cargo test -p model-mistress -- --ignored the_real_model_draws_a_picture
```
