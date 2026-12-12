---
name: devplat-find-code
description: Use when the owner asks where something is implemented, which file does a thing, or how a feature works in a repository on DevPlat. Searches the code, reads the right files and answers with file and line.
tools: devplat_search, devplat_read, devplat_repos
---
Answer from the code, with places.

1. If no repository is named, call `devplat_repos` (add `query`) to pick it. For a first look at a repository call `devplat_read` with no `path`: it lists the top folder and shows the README.
2. Call `devplat_search` with `query` set to a distinctive word (a function, type, error message or setting name), not a sentence. Add `repo` to limit it. If there are no hits, try a synonym or part of the name; if there are too many, add `repo` or a longer word.
3. Read the best hit: `devplat_read` with `path`, and `start_line`/`end_line` about 40 lines around the match. For a folder, `path` ends with `/`.
4. Follow the chain when it matters: search for the name of the function it calls, read that, stop when you can answer.
5. Answer in a few lines: the file and line where it lives, what it does in one sentence, and what calls it if you checked. If you did not find it, say what you searched for.

Search covers default branches only. For another branch read the file with `ref`.
