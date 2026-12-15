### P2e: privacy profiles and internet settings

- Profiles per project, with a hub default (`<home>/broker-defaults.json`) and a per-project override:
  `local_only` (default), `trusted` (listed providers with zero retention and no training that cover the data class),
  `open` (any enabled provider, public data only). Unreadable defaults mean the strictest.
- A model on this machine or the owner's devices sees every project under any profile, without being listed and with
  no data class needed (fixes the P2a gap). The provider still has to be enabled and the project to have a record; an
  address that is not this machine, and `:cloud` models, are not local.
- A model that is not local and not marked free (`Record.free`) needs the project (or the hub default) to allow paid
  use. Privacy mode still refuses every third-party model.
- Internet per project: `none` (default), `allowlist` (+ `internet_domains`), `read_only_fetch`, `open`.
  `policy::effective_internet` cuts it to `none` for private data (above `public`) under `local_only`, and `open`
  to `none` for private data under any profile.
- `allow_loopback_no_token`: while any run token works, a request with no credentials is refused (401), so a sandbox
  that drops its token is not the owner. `tokenless_during_runs` (default off) restores the old behaviour.
- Lane tools: `policy::lane_tools` says what a lane's harness may use that the provider runs. Provider-hosted web search
  is allowed only when the effective internet setting is `open` and the model is not local; code execution and remote
  MCP never. The broker's egress check uses the same answer, so a lane that ignores its config is still refused.
- Operations (every setting readable and changeable): `broker.defaults.get/set`, `broker.project.list/set`,
  `broker.provider.set` (enabled, free, locality, max data class, training, retention), `broker.lane.tools`.

Open:

- The allow-list and read-only fetch levels are recorded and exposed, but the broker's fetch path and the sandbox's
  proxy that enforce them come with the lane runner (P3a); nothing grants a sandbox network today.
- Lane config files are not generated yet (P3a); they must read `broker.lane.tools`.
- No screen yet (P4a).
