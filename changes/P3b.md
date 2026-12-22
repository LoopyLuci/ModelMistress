### P3b: publisher

- `crates/agent-publish/src/`: `publish` (`publish(request, settings, forge)`), `checks` (path hygiene, scope, flagged
  paths, credential rules: pure), `git` (host git runner), `forge` (the `Forge` trait), `github` (`GitHubForge`, `gh`
  CLI), `settings`.
- Flow (design 4.7): the bundle is fetched into a bare mirror made with an empty template (no hooks, no checkout); the
  base comes from the remote. Every git call sets `core.hooksPath` to an empty folder, no fsmonitor, no `ext::`
  transport, fsck on transfer, no prompts. Checks: `git bundle verify`, the commits descend from the base, commit count,
  net diff paths (no `.git` part in any spelling, `..`, absolute, backslash, colon, control characters), no symlinks,
  submodules or odd modes, scope, file/total/bundle size, credential rules (reported by rule name, never the text),
  flagged paths (CI workflows, hooks, git config, agent rules, `scripts/`, `ci/`) which return `NeedsOwner` until
  `owner_approved_flags` is set. Then a clean clone, the bundle squashed onto the base as one commit
  (`--no-verify`), the tree compared with the bundle's, and a push of `agent/<task-id>` only (never forced, so a
  second publish of the same task fails). The agent's own commits and history are never pushed.
- Forge: the trait has `name` and `open_pull_request` only; no merge, tag, release or deploy. A test reads the trait
  source and fails if a method name suggests otherwise. `GitHubForge` runs `gh pr create` (draft by default); the token
  goes in `GH_TOKEN` of the child, never in arguments or logs, and is scrubbed from errors. Remote addresses with
  credentials are scrubbed from messages; `PublishRequest.secrets` adds more strings to scrub.
- Switches (`PublishSettings::set`): `enabled`, `scope-check`, `secret-scan`, `flag-check`, `open-pr`, `draft`;
  size and count limits and the commit identity are values. Path hygiene, symlink and submodule refusal are not
  switchable.
- Tests: `cargo test -p mm-agent-publish` against a local bare remote and a fake forge: good bundle, open-pr off,
  disabled, out-of-scope, secret, workflow change (refused, then approved), symlink, oversize, unrelated history, junk
  and missing bundle, bad ids and remotes, no overwrite, no hook run with a hostile global hooks path, trait surface.

Open:

- `GitHubForge` is not run live (no `gh` in tests). Secret rules are a short regex list, not entropy based. The
  vault and hub wiring (reading the publishing token, `owner_approved_flags` from an approval) are P4a's.
- Only the net diff of the bundle is checked and pushed (squash); a per-commit review trail is dropped on purpose.
