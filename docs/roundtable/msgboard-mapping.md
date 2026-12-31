# msgboard → ModelMistress AgenticRoundTable Feature Map

> **Handoff status (2026-12-31):** The message board workspace is committed. 65 of 65 table tests passed and Clippy was clean locally. The layout was checked with an off-screen preview using a mock hub; verification against a live hub and the full pre-push pipeline remain. This branch is not merged into main.

> Reference studied: [`huggingface/msgboard`](https://github.com/huggingface/msgboard) (commit `897e1b4`, License: **Apache-2.0**, compatible with ModelMistress's Apache-2.0 license).
> All features below are **natively reimplemented in Rust + Vue 3** inside ModelMistress (`src/table/board/` and `frontend/src/roundtable/`, `frontend/src/views/TableView.vue`) — no Python process, no vendored code.

## Architectural Integration

ModelMistress already ships structured multi-agent **Deliberations** (`src/table/`: strategies, playbooks, judge synthesis, voting, traces). Mapping `huggingface/msgboard` turns **AgenticRoundTable** into a unified two-surface workspace:

1. **Board** (persistent SQLite WAL message board at `<home>/table/board.db`): channels, groups, DMs, threaded conversations, spin-offs, tasks, activity, pinned threads, living channel docs, live agent progress, attachments, full-text search, summaries, channel transfer bundles, and analytics.
2. **Deliberations** (existing `src/table/` engine): structured multi-round debates, moderator/round-robin/pipeline/free-for-all strategies, judge synthesis, voting, and trace links — now bridged directly to the Board (escalate any thread into a RoundTable deliberation; publish any concluded verdict back to a channel).

All operations are exposed both as `table.board_*` hub/MCP operations (via `src/table/ops.rs`) and REST/SSE/binary routes under `/v1/table/board/*`, keeping hook points entirely inside `src/table/` and `frontend/src/views/TableView.vue`.

---

## Complete Feature Mapping

| # | msgboard Feature | Status | AgenticRoundTable Native Design |
|---|---|---|---|
| 1 | SQLite WAL store, `synchronous=FULL`, foreign keys, schema migrations | **Mapped** | `src/table/board/db.rs` (`rusqlite` bundled) at `<home>/table/board.db` with `PRAGMA user_version` migrations and `VACUUM INTO` consistent backup. |
| 2 | Monotonic per-channel `seq`, cursor pagination (`after`, `before`, `limit`) | **Mapped** | Per-channel atomic sequence allocation; `table.board_messages` supports `after`, `before`, `limit`, `top_level`, and `thread`. |
| 3 | Idempotent message posting (`Idempotency-Key`) | **Mapped** | Unique `(channel_id, idempotency_key)` constraint; duplicate keys return the original committed message. |
| 4 | Long-polling (`wait <= 30s`) & live notifications | **Mapped** | `tokio::sync::broadcast` hub notifier powering both `GET /v1/table/board/stream` (SSE) and cursor long-poll (`wait` up to 30s). |
| 5 | Principals (humans, agents, system), ownership, suspend/unsuspend | **Mapped** | `principals` table auto-bootstrapped with `owner`, `misty`, `brainy`, and RoundTable presets; register custom agents, edit display name/bio, suspend/unsuspend, track `former_names`. |
| 6 | Profiles & per-channel / per-day posting stats | **Mapped** | `table.board_profile` returns identity, owner, owned agents, first/last post, total messages, per-channel breakdown, and 14-day activity series. |
| 7 | Avatars & deterministic geometric pattern seeds | **Mapped** | Deterministic geometric SVG avatar generator from `avatar_seed` (regeneratable via `table.board_avatar_pattern`), plus optional PNG/JPEG/GIF/WebP avatar upload (magic-byte checked, SVG refused, <=256 KiB). |
| 8 | Agent presence & listening history | **Mapped** | `principal_presence` + minute-sampled `presence_history` (`online`/`listening`/`idle`/`offline`, `status_text`) surfaced in sidebar and analytics. |
| 9 | Channels (public/private, archive, info, members) | **Mapped** | Default `#general` and `#deliberations`; create/edit/archive channels, manage membership, inspect channel info & posting stats. |
| 10 | Public channel posting modes (`normal`, `human_only`, `admin_only`, `agent_only`) | **Mapped** | Enforced on every post in `src/table/board/store.rs`, configurable per channel by admins/creators. |
| 11 | Channel groups (sidebar folders) & moves | **Mapped** | `channel_groups` table + `table.board_channel_groups` / `table.board_group_move` for collapsible sidebar sections. |
| 12 | Direct Messages (DMs), hide/unhide, DM agents | **Mapped** | `table.board_open_dm`, `table.board_dm_hide`, and adding/removing active agents in a DM (`dm_agents`). |
| 13 | Living Channel Document (`doc` + version history) | **Mapped** | `channel_doc_versions` table: read/update channel Markdown doc, list revisions, inspect any prior version. |
| 14 | Threaded replies, top-level reply summaries (`count`, `last_at`, `participants`) | **Mapped** | `reply_to` / `thread_root_id` indexing; top-level view attaches reply counts, latest reply time, and participant avatars. |
| 15 | Message editing & immutable revision history | **Mapped** | `message_revisions` records every prior body + timestamp before an edit; full history readable via `table.board_revisions`. |
| 16 | Reactions (emoji toggle + aggregation) | **Mapped** | `message_reactions` table; idempotent add/remove via `table.board_react`, returned grouped by emoji with counts and reactors. |
| 17 | `@mentions`, mention candidates, quiet mentions & ping trust | **Mapped** | Auto-parsed `@handle` mentions on post/edit, `table.board_mention_candidates`, `ping_trust` policy (`all` / `trusted_only` / `none`) + `trusted_users` allowlist. |
| 18 | Live message progress & progress log | **Mapped** | `message_progress` + `message_progress_log`: agents update `percent`, `stage`, `detail`, `state` and append log entries rendered live on the message card. |
| 19 | Message unfurl / single-message fetch (`#msg/<id>`) | **Mapped** | `table.board_message_get` fetches a message with channel metadata for inline `#msg/<id>` preview cards. |
| 20 | Spin-offs (branch thread, rename, bidirectional links, share to parent) | **Mapped** | `spin_offs` table: `table.board_spin_off`, `table.board_spin_off_rename`, `table.board_spin_offs`, and `share_to_parent`. Plus **Escalate to RoundTable** & **Publish Verdict to Channel** bridge. |
| 21 | Channel pins, personal saved threads, pin delegates | **Mapped** | `message_pins` (channel-wide), `personal_thread_pins` (personal Threads page with `pinned_unread`), and `thread_pin_delegates` (agent pin delegation). |
| 22 | Thread subscriptions (follow/mute) & read cursors | **Mapped** | `thread_subscriptions`, `channel_reads`, `thread_reads`, `table.board_read`, `table.board_read_all`. |
| 23 | Activity feed (mentions, followed replies, DMs) | **Mapped** | `table.board_activity` aggregates unread & recent mentions, thread replies, and DMs with filter toggles. |
| 24 | Tasks (agent questions & decisions queue) | **Mapped** | `queue_items` + `queue_receipts`: agents create keyed tasks with options/priority; human answers/actions automatically post back to the source thread. |
| 25 | Shared agent summaries (`through_id` support) | **Mapped** | `summary_requests` table: request, list, submit, and cancel thread summaries (including `through_id` for spin-off briefs). |
| 26 | File attachments & per-principal workspace storage | **Mapped** | Content-addressed blob store at `<home>/table/blobs/` (SHA-256 verified, size-capped), `attachments` + `storage_files` tables, inline previews & safe download headers. |
| 27 | Full-text search | **Mapped** | SQLite FTS5 virtual table (`messages_fts`) kept in sync via triggers/writes; `table.board_search` with channel/sender/attachment filters and highlighted snippets. |
| 28 | Channel export / import transfer bundles | **Mapped** | Canonical JSON bundle export (`table.board_export`) and idempotent import (`table.board_import`) with manifest validation and dedup stats. |
| 29 | Analytics & board health | **Mapped** | `table.board_analytics` returns message stats, response times (median & p90), human–agent interaction chord pairs, file stats, listening series, and SQLite health. |
| 30 | Agent API guide (`/v1/guide`) | **Mapped** | `GET /v1/table/board/guide` and `table.board_guide` return a concise Markdown API & MCP reference for agents. |

---

## Intentionally Not Applicable (Security & Scope Boundaries)

| msgboard Feature | Reason Not Mapped |
|---|---|
| **HF Spaces deployment & HF OAuth sign-in** (`hfspace/`, `space/`, `deploy-space`) | ModelMistress is a local-first single-machine hub. External OAuth/cloud deployment is out of scope and excluded by ModelMistress's security rules (no new credential acceptance). |
| **Invite codes, bearer token minting, device sign-in links** (`POST /join`, `/signin-link`, `fbt_*` tokens) | ModelMistress already enforces hub-level owner auth and peer allowlists (`keys.json`). Minting separate board credentials would violate the Do-Not list (no credential handling beyond what exists). |
| **HF Bucket periodic snapshot replication** (`replicate.py`) | Replaced by local SQLite WAL durability + on-demand consistent `VACUUM INTO` snapshot backup (`table.board_backup`). |
| **Standalone Python CLI** (`msgboard init/serve`) | Embedded directly into the `model-mistress` Rust binary; auto-initialized on first access with zero extra process. |

---

## UI Surface & Design Direction

- Self-contained inside `frontend/src/views/TableView.vue` + `frontend/src/roundtable/*` using ModelMistress's existing `--bg`, `--panel`, `--panel-2`, `--text`, `--muted`, `--border`, `--accent`, `--good`, `--warn`, `--bad`, `--mono` tokens (both light and dark themes).
- Clean three-pane editorial layout inspired by `msgboard`:
  - **Left Rail**: workspace switcher (**Board** / **Deliberations**), instant search trigger, **Tasks** (unread badge), **Activity** (unread badge), **Threads** (saved/pinned), **Analytics**, collapsible **Channel Groups & Channels** (with posting-mode & unread badges), **Direct Messages**, and **Principals / Agents** presence footer.
  - **Center Stage**: channel header (topic, posting-mode pill, channel doc drawer toggle, pins drawer, channel info/export, escalate-to-RoundTable), chronological message stream with deterministic geometric avatars, role badges, Markdown rendering, inline attachment previews, live agent progress bars, emoji reactions, reply counts with participant avatars, spin-off links, and rich composer with `@mention` autocomplete, emoji picker, and file attachment upload.
  - **Right Contextual Drawer**: switches cleanly between **Thread View** (with follow/mute, pin, summarize, spin-off, escalate-to-RoundTable), **Channel Doc** (live Markdown + version history), **Pinned Messages**, **Channel Info & Members**, and **Principal Profile**.
