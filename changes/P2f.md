# P2f: QEMU sandbox backend

- `crates/agent-sandbox/src/qemu.rs`: `QemuSandbox` (backend `qemu`). One disposable VM per run. The command line
  (`build_args`) has no network device (`-nic none`), no share (no 9p/virtfs), no default devices, no display, monitor
  or console, `-snapshot` plus `snapshot=on` on the one drive, an explicit image format, `-m`/`-smp` from the limits,
  and the seccomp `-sandbox` on Linux hosts. The image is the only host path in it (a comma in the path is refused).
  The workspace, scratch and output go in and out as tar over a virtio-serial port (`mm.relay`) whose host end is
  QEMU's stdio; the run then continues as the same relay session as WSL (`relay::serve`: broker or allow-list proxy,
  no new protocol). The guest tar is unpacked with WSL's `unpack` (plain files and folders only, no escapes).
  A wall-clock timer kills the QEMU process; the process is also killed on every other exit path.
  Binary from config (`with_qemu`) or `qemu-system-x86_64` on PATH (absolute PATH entries only). Own probe (same
  checks as WSL's: host mounts, writes outside, interfaces, connect to a host listener); `run` refuses unless it
  passes. Missing QEMU or image, or a bad accelerator name, is `Unavailable`; there is no unconfined fallback.
- `guest/qemu-guest.py` (boot helper in the image: receives the run, runs the shared `guest.py` with the port as its
  stdio, sends the folders back, powers off) and `guest/qemu-install.sh` (image build step, run by the owner in a
  Debian-family machine; the one network step).
- `wsl.rs`: helpers (`pack`, `unpack`, `guest_spec`, `probe_script`, `judge_probe`, `lf`, ...) are now `pub(crate)`
  so the backends share them. `lib.rs`: `pub mod qemu`, `pub use QemuSandbox`.
- Tests: `cargo test -p mm-agent-sandbox -- qemu` (9 unit tests, no QEMU: args never hold host paths other than the
  image, no hostfwd/9p/netdev, injection refused, PATH lookup, frame streams round-trip and are bounded, embedded
  guest files agree with the host constants, missing install is never a host run). Live tests in `tests/qemu.rs` run
  only with `MM_LIVE_QEMU=1`, `MM_QEMU_IMAGE` (and optionally `MM_QEMU`, `MM_QEMU_ACCEL`).

Not done: no VM was started (no image built); the stdio-chardev channel on a Windows host and the seccomp option are
untested. x86_64 guests only. A run cut off by the wall time returns no files. Host-side CPU/RAM cap of the QEMU
process itself (job object, cgroup) is not added: limits are `-m`, `-smp`, the guest cgroup and the timer. Not wired
into `agent-cli`'s backend list (`sandbox.rs`).
