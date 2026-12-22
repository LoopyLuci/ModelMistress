- `mm-agent-sandbox`: the `linux` backend (bubblewrap, Landlock, cgroup v2) and the `appcontainer` backend (a
  container and a job object per run), with probes that must pass before a backend runs anything. A missing part
  refuses the run; there is no unconfined fallback.
- `linux` needs a program that calls `linux::init_if_requested()` first thing in `main` (`LinuxSandbox::new(path)`); the
  `mm-agent` helper has to do this.
- `linux` needs a cgroup it may make children of, with memory, pids and cpu enabled for them. The default is the
  process's own cgroup, which is one only at the root of the tree: an ordinary service needs a delegated subtree in
  `cgroup_parent`, or every run is refused.
- `linux` runs only `Network::None` for now. The relay (P2b) has to be wired into `linux.rs`.
- `appcontainer`: `argv[0]` is an absolute path. `cmd.exe` in a container cannot start a program in the foreground
  ("Access is denied"; seen on Windows 10), so verify commands must not rely on it. Unlike ABP's runner it grants
  nothing on parent folders and has no extra read-only folders, so a toolchain outside the system folders is not
  visible. `LOCALAPPDATA` is added when the environment lacks it (Windows requires it).
- `landlock` crate added. Linux tests use their own `main` (`harness = false`) and fail, not skip, without bubblewrap
  and a usable cgroup (run as root, or set `MM_SANDBOX_CGROUP`).
- Not covered by a test: the CPU cap (only its conversion), and connections to addresses other than this machine.
