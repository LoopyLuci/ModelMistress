# DevPlat tools for Misty and the hub's agents

Ten `devplat_*` tools and seven skills let an agent that runs through ModelMistress work with a DevPlat server (the
cluster's self-hosted source host): repositories, files and diffs, issues, pull requests, releases, CI, notes, the journal
and search. The code is `src/misty/devplat.rs`; the skills are `src/misty/skills/devplat-*.md`. They use the mechanisms
Misty already has (the tool registry in `toolbox.rs`, the policy gate in `agent.rs`, the skill book). Nothing parallel.
How a person sets it up is in `docs/misty/USER_GUIDE.md` ("DevPlat"); the two ops are in `docs/misty/API.md`.

## Set up

```bash
model-mistress call misty.devplat.set '{"url": "http://127.0.0.1:7900", "token_ref": "file:/path/to/token", "repo": "owner/name"}'
model-mistress call misty.devplat.status      # reachable? who am I? which scopes?
```

- The settings are `<home>/misty/devplat.json`: `url`, `token` (a reference) and `repo` (the default repository).
- A reference is `env:NAME`, `file:PATH` or `secret:NAME` (`secret:devplat` is the sealed store, `misty.devplat.set` with
  `token` seals a value into it). A literal token in the settings is refused.
- The token is sent only as `Authorization: Bearer` to the configured address (no redirects). The model cannot choose the
  address. Every result and error is scrubbed of `dpt_…` tokens and of the exact token; the run log never holds it.
- A token needs the scopes of what it should do: `repo:read` / `api` for reading, `repo:write` for issues and pull
  requests, `notes:write` for notes, `journal:read` for the journal. The error for a missing scope names it.

## The tools

| Tool | Actions | Class |
|---|---|---|
| `devplat_whoami` | who the token is, its scopes, the server version | read |
| `devplat_repos` | list repositories (counts of open issues and pulls) | read |
| `devplat_read` | a file (line range), a folder, a pull request diff, a commit, or a compare of two refs | read |
| `devplat_issue` | `list`, `get` read; `open`, `comment`, `close`, `reopen` write. `open` reads the issue back itself | read / write |
| `devplat_pr` | `list`, `get` read; `open`, `review`, `comment` write. **There is no merge**: merging stays with the owner | read / write |
| `devplat_release` | `list`, `get`, `draft_notes` read; `create` write | read / write |
| `devplat_pipeline` | `status` of runs, `logs` of a job (tail) | read |
| `devplat_notes` | `list`, `search` read; `add`, `pin`, `unpin` write | read / write |
| `devplat_journal` | what changed since a time (`6h`, `2d`, an RFC 3339 time, or `#<last_id>`) | read |
| `devplat_search` | code, issues, or both | read |

- **Approval.** The tools are `read` in the registry. A call that can change something (anything that is not a known
  read action) is gated as `write` for that call (`devplat::for_call`), so the owner's write policy applies (`ask` by
  default), as do environments and `classes`. A deny comes back as an ordinary denied tool result.
- **Results** are short JSON: lists use `{items, count, truncated, next}` with at most 30 rows, files are cut at 12 000
  characters, diffs at 16 000, logs keep the tail. A cut says what to ask for next. They are wrapped as untrusted data
  like every other tool result.
- **Errors** say what to do next: 401 → fix the token reference (`misty.devplat.status`), 403 → which scope is missing,
  404 → check the name with `devplat_repos`, 409 → read the current state first, 429 → wait, 5xx or unreachable →
  `misty.devplat.status`.
- **Offering.** The definitions are prompt text, so only the tools a request's words point at are offered (`focus`),
  with `skill_find` and `skill_load`. A request that names DevPlat counts as a tool request for the router
  (`devplat::mentions`). The five tools of a first look are offered when it names DevPlat without more.
- **Idempotence.** Creates send an `Idempotency-Key` (a hash of tool and arguments), so a retry does not open a second
  issue. A model that merges `title` and `body` into one string (a small model did) is repaired (`unmerge`).

## Skills

`devplat-triage-ci`, `devplat-review-pr`, `devplat-open-issue`, `devplat-cut-release`, `devplat-project-notes`,
`devplat-find-code`, `devplat-hand-over`. Same markdown format as every Misty skill (front matter `name`, `description`,
`tools`; numbered steps naming the tools in order). They are built in (`devplat::SKILLS`, listed by `skill_find`, loaded
by `skill_load`) and cannot be overwritten by `skill_save`.

## Tests

| What | Result |
|---|---|
| `cargo test --lib misty::` | 227 passed, 0 failed (16 are the `devplat` tests, one is the agent integration test) |
| `cargo test --lib` (everything) | 1228 passed, 1 failed: `bots::tests::run_polls_from_the_last_update_…` (another area; it passes when run alone, so it is order-dependent) |
| `cargo clippy --all-targets -- -D warnings` | nothing in the files this work touches; 9 errors, all in `src/downloader.rs` (another session's file, not touched) |
| `rustfmt --check` | clean for `devplat.rs`, `agent.rs`, `ops.rs`, `toolbox.rs`, `skillbook.rs`, `router.rs`, `mod.rs` (checked per file; the tree has other sessions' unformatted work) |

The unit tests use a fake DevPlat (an axum server in the test module): the three-step job, the token never in a result,
a log or the settings, errors that name the next step, cut lists and files, pull request read and review, pipeline,
release, journal, notes, search, and the approval gate (read runs on its own, write is denied under Deny and runs under
Auto).

**Real run** against a throwaway DevPlat (a copy of the DevPlat binary, its own data folder and port, user `ada`, repository
`ada/demo`) and a throwaway hub (its own home, port 7973), with `Qwen3VL-4B-Instruct-Q4_K_M` (2.5 GB, on the CPU) as
Misty's `fast` role. Approvals were on `ask`; the operator (this work) approved the one write.

| Job | Tool calls | Seconds | Result |
|---|---|---|---|
| list repositories | 1 (`devplat_repos`) | 45.6 (with the model load) | right |
| list repositories, open an issue, read it back (before `read_back`) | 2 | 33.2 and 39.5 | issue opened; the model skipped the read |
| the same job, after `open` reads the issue back by itself | 2 (`devplat_repos`, `devplat_issue` open) | 44.4 | issue #4 "Crash on start" opened, answer gives number, title, url |
| read issue 4 back | 1 (`devplat_issue` get) | 20.1 | right title and author |
| all issues including closed | 1 (`devplat_issue` list) | 41.0 | 3 issues, right |

Each model call carried about 2.3–4.5 thousand prompt tokens. The three-step job takes **2 tool calls, 44 seconds**: the
small model does not make a separate third `get` call on its own, so the read-back is done by the `open` call, which
returns what DevPlat stored. A separate `get` works (row 4).

Found by the real run, and fixed: DevPlat has no `state=all` (it answers an empty list; no `state` returns every state),
so `all` now sends nothing; the router did not offer tools to a request that names DevPlat with no verb of its own.

## Not done, and known limits

- **Merge is not offered** (a decision, not a gap): a merge is the one step the owner keeps. Add it as a `write` action in
  `devplat_pr` if that changes.
- **Review verbs:** DevPlat's REST accepts `approved|changes|commented` today and the documented ones are
  `approve|request_changes|comment`; `review` tries the old verb first and retries the other on a 400.
- **Older servers:** notes and journal fall back (a message `no_notes`; the journal falls back to the repository activity)
  when the server has no such route. The throwaway DevPlat had both.
- **Ternary Bonsai** (the models in `home/models`) were not in the throwaway hub's catalog, so the real run used
  Qwen3VL-4B. Not measured with the Needle reflex or with `role: main` / `deep`.
- **Pull request merge state, `devplat_pipeline` logs, releases and the journal were exercised only against the fake**
  (and the journal, notes, whoami and pull request `get` once by hand against the throwaway server), not in a model run.
- **The MCP route (`/mcp`) is not used:** everything goes over REST, which has the same operations.
- **Git:** the work is in the tree but not committed: every `git` command in the session that did it failed with "dubious
  ownership" (the repository belongs to a different account), and changing `safe.directory` was not allowed there. Commit
  the new files (`src/misty/devplat.rs`, `src/misty/skills/devplat-*.md`, this note) and the registration edits
  (`mod.rs`, `toolbox.rs`, `skillbook.rs`, `agent.rs`, `ops.rs`, `router.rs`, the two docs and `CHANGELOG.md`) in small
  commits; `agent.rs`, `ops.rs`, `toolbox.rs`, `router.rs` and `CHANGELOG.md` may also hold other sessions' unrelated
  edits, so stage with `git add -p`.
