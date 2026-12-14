- Orchestrator core: one judge per lane, run expectations (file, JSON, JSON Schema), verify commands and the acceptance
  checks file (both run in a sandbox with no network), the task brief and project templates, the run log (hashes only)
  and route metrics.
- The lane fixtures are written from documented output formats, not recorded from live runs.
- New dependency of `mm-agent-core`: `jsonschema`, with remote and file references off.
- The `abp` judge expects ABP's headless lane (P5b) to end with a `{"type":"result"}` line, as in the fixtures.
