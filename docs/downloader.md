# ModelDownloader in the hub

ModelDownloader is a separate app (`C:\Projects\ModelDownloader`) that downloads Hugging Face models within a monthly
allowance, in resumable parallel chunks. The hub does not download for it and never touches its files; it reads the app's
local REST API (`src/downloader.rs`) and passes start, pause, resume and cancel through.

## Finding it

1. `MM_DOWNLOADER_URL` (`http://127.0.0.1:PORT`) when set. Only a loopback address is ever called.
2. Otherwise the localhost port a process named `ModelDownloader*` listens on (read from `netstat -ano` on Windows,
   `ss -ltnp` elsewhere), each tried with `GET /api/health` until one answers `{ok, version, schema}`.

ComputeFabric uses the same rule (`docs/MODELDL-DESIGN.md` there), so the two always find the same app.

## Operations

| Operation | What it does | Gate |
|---|---|---|
| `download.status` | Jobs with progress, speed, `eta_secs`, `idle_secs`, `dest_free`; the monthly allowance; the folders models land in; `warnings` | read |
| `download.add` | `{link, variant?, dest?}` starts a download from a `https://huggingface.co/<org>/<repo>` link | changes state |
| `download.pause` / `download.resume` | `{job}` | changes state |
| `download.cancel` | `{job}` | changes state, destructive |

`download.status` answers `{"reachable": false, "message": ...}` when the app is not running, not an error.

Warnings: a failed job; failed files in a live job; a paused-at-allowance job; a job that needs more than its drive has free
(free space is measured on the drive the job writes to, because the app's own `disk_free` is for its default folder); a
running job that has recorded nothing for 30 minutes (it can mean a very large file is being verified, so check the app).

## Half-finished models are not listed

A split GGUF (`name-00001-of-00044.gguf`) is listed as a model only when every part is in its folder. Before, the first part
alone made a 1 TB model look like a 2 GB one, and the smoke test tried to load it on the CPU.

## Not done

The Android app's Hugging Face panel still downloads to the phone itself. Sending it to the desktop's downloader, and adding
the downloader's folders to the model folders automatically, are open.
