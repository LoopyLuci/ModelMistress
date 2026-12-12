---
name: devplat-cut-release
description: Use when the owner asks you to make a release, tag a version or write release notes on DevPlat. Lists the changes since the last release, drafts grouped notes and creates the release after the owner agrees.
tools: devplat_release, devplat_pipeline, devplat_pr, devplat_read
---
Cut a release with real notes.

1. Call `devplat_release` with `action: "list"`. The newest non-draft entry is the last release. Note its tag so the new tag follows it (v1.2.3 to v1.2.4 for fixes, v1.3.0 for features). If the owner gave the tag, use theirs.
2. Check CI: call `devplat_pipeline` with `action: "status"` and `ref` set to the branch you release. If the newest run failed, say so and stop unless the owner says to go on.
3. Call `devplat_release` with `action: "draft_notes"`. It lists the commit subjects since the last release (add `since` to start from another tag).
4. Write the notes in markdown from those subjects, grouped: `## Added`, `## Fixed`, `## Changed`. One line per change, in plain words, without commit hashes. Leave out merge commits and chores. If a change is only visible in a pull request, look it up with `devplat_pr` (`action: "get"`).
5. Show the owner the tag and the notes. When they agree (or already told you to go ahead), call `devplat_release` with `action: "create"`, `tag`, `title` (the tag and a few words), `notes`. It asks the owner first. Use `draft: true` if the owner wants to review it on DevPlat first.
6. Call `devplat_release` with `action: "get"` and the tag to check it exists, and tell the owner the tag and link.

A tag is hard to take back: do not create it twice and never guess the version.
