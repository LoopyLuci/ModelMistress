# The desktop app

`desktop-app/` is a Tauri 2 shell (Vue frontend in `frontend/`) over the hub's API. It has no model server of its own and
does not talk to Ollama: models, loading, downloads, chat (streamed), speech, peer keys and usage all go through the hub
with its token.

## Install (Windows)

Run `ModelMistress_<version>_x64-setup.exe` (per-user, no administrator rights; silent: `/S`, folder: `/D=C:\path`).
An `.msi` is built next to it. The installer puts two programs in the install folder: the app and `model-mistress.exe`,
the hub. Uninstall from Windows "Apps" (or the `uninstall.exe` in the install folder); it leaves your models and the hub
home alone.

## What it starts

1. It looks for a hub that already runs: `<home>/control.json` (`MM_HOME`, else `%LOCALAPPDATA%\ModelMistress`) and
   `GET /v1/health`. A hub found is used and **left running** when the app quits.
2. Otherwise it starts the `model-mistress.exe` next to the app (`serve --port 0`, loopback only, no console window),
   waits for `/v1/health` (up to 90 s), and **stops that hub when the app quits** (gracefully, so models unload).
   Set `{"stop_hub_on_quit": false}` in `<home>/desktop.json`, or `MM_STOP_HUB_ON_QUIT=0`, to keep it running.
3. A development build without the hub next to it runs the hub inside the app.
4. **Only attach, never start:** set `{"start_hub": false}` in `<home>/desktop.json`, or `MM_DESKTOP_START_HUB=0` (the
   environment variable wins when set), and the app starts no hub at all, so steps 2 and 3 are off. When no hub answers
   it waits: it checks `<home>/control.json` and `GET /v1/health` every 2 seconds for up to 90 seconds and shows
   "Waiting for the ModelMistress hub (started by the Scheduled Task)...". A hub that starts in that time is used like
   any other. If none does, the window shows the error screen below. "Try again" checks again and never starts a hub.
   Use this when a Scheduled Task or a service runs the hub, so the app does not start a second one. The default is
   `true` (steps 2 and 3 as above).

While it starts or waits the window shows "Starting the ModelMistress hub..." or the waiting text; if it cannot find or
start one, the window shows the reason (with the tail of `<home>/desktop-hub.log`) and a "Try again" button. The tray
icon has Open, Stop hub (only a hub the app started, so never in the mode of step 4) and Quit.

## Files

`<home>` holds `control.json`, settings, `desktop-hub.log` (the hub's output when the app started it), `desktop-app.log` and (unless configured otherwise) downloads. The app itself
writes nothing else; the webview's own cache lives under `%LOCALAPPDATA%\dev.modelmistress.app`.

## For the frontend

`frontend/src/transport.ts` is the one place that talks to the hub. In the app, `hub_info` returns `{url, token, hub_url}`
and the page calls the hub with `fetch`: `hubFetch(path, init)` and `sse(path, body, onEvent, signal)` (chat
`stream:true`, `/v1/native/stream`, job progress) work the same in the app and in a browser. `call(op, args)` goes
through the `hub_call` command. `url` is a loopback relay inside the app (`proxy.rs`): it forwards to the hub, streams included, and adds CORS headers
for the app's own origin only, because the webview's origin (`http://tauri.localhost`) is not the hub's. The content
security policy lets the webview connect to `http://127.0.0.1:*` only.

Other commands: `execute_command` (slash commands), `hub_models`, `hub_chat_stream` (`chat-delta` events),
`hub_status`, `retry_hub`.

## Build

```
cd frontend && npm ci && npm run check
cargo build --release -p model-mistress --features bundled-engine
copy target\release\model-mistress.exe desktop-app\binaries\model-mistress-x86_64-pc-windows-msvc.exe
target\release\model-mistress.exe engines install-sidecars --dir desktop-app\sidecars
cd desktop-app && cargo tauri build --bundles nsis,msi
```
The installers appear under `target/release/bundle/`. NSIS and WiX are fetched by `cargo tauri` on first use.

The installer ships the engine programs beside `model-mistress.exe`, so the hub finds them with no setup. The
`engines install-sidecars` step stages the programs the hub has built in: llama-server, llama-bench, llama-quantize,
llama-tts and sd-cli into `desktop-app/sidecars/engines/llama.cpp/`, and rigel-server into `engines/rigel/` when the hub
was also built with `--features rigel-engine` (that needs the HIP SDK and `MM_RIGEL_GPU_TARGETS`). `tauri.conf.json`
maps those two folders to the same names under the install folder (`bundle.resources`). On Windows an app's resource
folder is its own folder, so they land beside `ModelMistress.exe` and `model-mistress.exe`, where the hub looks first
(see [serving.md](serving.md#where-the-engine-programs-come-from)).

The staged programs are git-ignored; each folder keeps a README so Tauri always finds it. A release build (`cargo build
--release -p model-mistress-desktop`, or `cargo tauri build`) stops with a message when
`desktop-app/sidecars/engines/llama.cpp/llama-server.exe` is not there, so an installer never goes out without llama-server.
Debug builds and `cargo test` do not need the staged programs.

`npm run check` is the dashboard's gate: a vue-tsc type-check, the Vitest unit tests, then the build into
`frontend/dist`, which the hub embeds when it is built (`src/trace/ui.rs`). `src/build.rs` rebuilds the hub when
`frontend/dist` changes and warns when it is missing. `python ci/pipeline.py` runs the same checks as its `dashboard`
stage.

## Tests

`cargo test -p model-mistress-desktop`: the lifecycle decisions (`hub_proc`) and the app's `api`, `commands` and
`config` modules, which start a hub in the test process on a free port with a stand-in for `llama-server`.

`npm run check` in `frontend/` covers the dashboard (type-check, then unit tests, then the build).

## The Python window

`gui/` is a desktop window written entirely in Python (PySide6). It is a client of the hub, like the desktop app but
without Node or Rust: it reads the hub's control file and calls the same HTTP API. See [gui/README.md](../gui/README.md).
