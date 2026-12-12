---
name: devplat-open-issue
description: Use when the owner asks you to report a bug, record a task or open an issue on DevPlat. Checks for a duplicate, then opens one well-formed issue and reads it back.
tools: devplat_repos, devplat_issue, devplat_search
---
Open one good issue, once.

1. Pick the repository. If the owner named it, use it. Otherwise call `devplat_repos` (add `query`) and use the one that matches; if several match, ask which.
2. Look for a duplicate: call `devplat_issue` with `action: "list"`, `state: "all"`, `query` set to two or three key words of the title. If an open issue already covers it, call `devplat_issue` with `action: "comment"` on that one (what is new) and stop.
3. Write the issue. `title`: one line, under 100 characters, saying what is wrong or wanted (`Crash on start when config is empty`, not `Bug`). `body`: markdown with these parts, each only if you know it: What happens; What should happen; Steps to reproduce (numbered); Where (file, version, run number); Evidence (the exact error text).
4. Call `devplat_issue` with `action: "open"`, `repo`, `title`, `body`. It asks the owner first. Do not call it twice for the same issue.
5. Read it back: call `devplat_issue` with `action: "get"` and the `number` it returned. Tell the owner the number, the title and the link (`url`).

Never put a password, a token or a private key in an issue. Do not invent steps you did not see.
