---
name: devplat-hand-over
description: Use when you end a session, switch to another agent, or start work someone else began on DevPlat. Writes what was done and what is next into a pinned note, and reads the journal and notes when taking over.
tools: devplat_notes, devplat_journal, devplat_issue, devplat_pr, devplat_pipeline
---
Hand work over so the next agent loses nothing.

Handing over:
1. Collect the facts, do not recall: `devplat_pr` (`action: "list"`) for your open pull requests, `devplat_issue` (`action: "list"`) for the issues you worked on, `devplat_pipeline` (`action: "status"`) for the state of CI.
2. Call `devplat_journal` (`since: "1h"`) once and keep its `last_id`: the next agent can start from `#<last_id>`.
3. Search for the old hand-over: `devplat_notes` with `action: "search"` and `query: "hand-over"`. If one exists, you will replace its pin.
4. Write one note: `devplat_notes` with `action: "add"`, `title: "Hand-over <date>"`, `tags: ["hand-over"]`, `text` in four parts: Done (what changed, with pull request and issue numbers); Not done; Next (the first step, concrete); Watch out (failing checks, things you could not verify); end it with the line `journal: #<last_id>`. Short lines, no secrets. It asks the owner first.
5. Pin it (`action: "pin"`, `id`) and unpin the old hand-over, so only the current one is pinned.

Taking over:
6. Call `devplat_notes` with `action: "list"`: read the pinned hand-over first. Then `devplat_journal` with `since` set to when the last session ended (`6h`, `2d`, or `#<last_id>` if the note gave one): it lists what changed since, by kind and by who. Anything you did not expect is the first thing to look at.
7. Say back to the owner what you understood the state to be before you change anything.
