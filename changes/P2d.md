### P2d: project setup, protocols, subagents, hooks

- `core::project`: the installer. It detects the host from the folder (`CLAUDE.md`/`.claude`, `AGENTS.md`, `GEMINI.md`;
  none means `AGENTS.md`), shows a plan, and (in `mm-agent project apply`) asks once; `--yes` skips the question,
  `--dry-run` writes nothing, `--json` prints the report.
- Three levels: `docs` (marked rules block, protocols, box rules, generated delegation table, context and decision
  templates), `agents` (adds the eight subagents), `full` (adds the four hooks). Every part is also a setting with an
  on/off option (`--on`/`--off`: rules, protocols, agents, route-gate, session-start, subagent-context, metrics,
  always-on, codecalc, reliquary-tc, context7). Companions are never on by a level.
- Files go only inside the project. Home-level configuration (the home folder, or a dot folder in it) is refused.
  Existing files that are changed are copied to `.mm-agent/backups/<time>/` first. Hook and MCP entries are merged
  into `.claude/settings.json` and `.mcp.json` (other keys are kept; key order in those two files becomes
  alphabetical when we rewrite them).
- `.mm-agent/manifest.json` holds a hash of everything written. Update, a changed setting and uninstall only touch
  what still matches its hash: edited files and blocks are reported as `keep_edited`, and a user's own hook or MCP
  entry is `keep_existing`. `update --part docs|runtime|all`.
- Post-install health check (files, blocks, hooks, MCP entries, `mm-agent` and companion programs on PATH) and a
  "left for you" list (sign-in, context file, other hosts' agents, always-on steps). The chat-app paste block is
  `mm-agent project chat-block`.
- Hosts other than Claude Code get the subagents as plain text in `.mm-agent/agents/`; hooks and MCP merges are
  Claude Code only for now.
- `mm-agent hook route-gate|session-start|subagent-context|metrics`: fail open, input capped at 256 KiB, 3 s limit,
  4000 characters of output at most, read-only except the metrics hook's own log. `MM_AGENT_HOOKS=off` silences all.
- `mm-agent export --format plugin|skills --out DIR`: plugin manifest, marketplace file, agents, skills and hooks, or
  skills only. It refuses to overwrite without `--force` and never publishes.
- `mm-agent metrics summary [--file] [--since]`.
- The codecalc and reliquary-tc MCP entries (`<program> mcp`) are assumptions about those programs' command lines;
  Context7 is `npx -y @upstash/context7-mcp`.
- Verify: `cargo test -p mm-agent-core project`, `cargo test -p mm-agent-cli`.
