# P2b: WSL2 backend and relay

- `crates/agent-sandbox/src/relay.rs`: the stdio relay between host and guest (frames: open, data, close, stdout,
  stderr, exit, ready; bounded sizes and channel counts; a violating guest ends the run), the allow-list CONNECT
  proxy (default deny, exact or `*.domain` hosts with ports, no wildcard over a top-level name, targets that resolve
  to loopback, LAN, Tailscale, link-local or reserved space refused), and the broker route.
- `crates/agent-sandbox/src/wsl.rs`: `WslSandbox` (backend `wsl`). One distro per run named `mm-agent-<id>`, imported
  from a base image, no Windows drives, no interop, no network interface (the guest helper runs under
  `unshare --net`), caps by cgroup, task as the unprivileged user `mm`. The three folders are copied in and back as
  tar (plain files and folders only; no deletes, no links, no escapes, no reserved names). Own probe (host mounts,
  writes outside, interfaces, a connect to a host listener). `build_base` builds the image from an owner-supplied
  Debian-family rootfs. The distro is always destroyed; only `mm-agent-*` names are ever unregistered.
- `crates/agent-sandbox/guest/guest.py` (guest helper, stdlib Python) and `guest/build-base.sh` (image build, the one
  network step).
- `Cargo.toml` of the crate: `tar` (already in the lockfile). `.gitattributes`: guest files are LF.
- Tests: `cargo test -p mm-agent-sandbox -- wsl relay` (22 unit tests, no WSL needed); live tests in
  `tests/wsl.rs` run only with `MM_LIVE_WSL=1`, `MM_WSL_BASE`, `MM_WSL_ROOT` (and `MM_WSL_ROOTFS` to build the base).

Notes for P3a: a broker route's `base_url` must point at `127.0.0.1:8800` (`relay::GUEST_RELAY_PORT`) inside the
guest; a proxy route gets `HTTPS_PROXY` set to it unless the spec sets one. Paths in argv/env under the host folders
are rewritten to `/work`, `/scratch`, `/output`.
Not done: the live path has not been run against a real WSL distro (no base image was built here); `lib.rs` gained one
`pub use` line for `WslSandbox`.
