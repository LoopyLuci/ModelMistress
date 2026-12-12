---
name: devplat-triage-ci
description: Use when a DevPlat pipeline run failed, the owner asks why CI is red, or a pull request shows failing checks. Finds the failing job, reads the end of its log and says the cause.
tools: devplat_pipeline, devplat_read, devplat_issue, devplat_notes
---
Find why a pipeline failed. Read only; change nothing unless the owner asks.

1. Call `devplat_pipeline` with `action: "status"` (add `ref` for one branch). Take the newest run whose status is failed. If none is failed, say CI is green (or has no runs) and stop.
2. Call `devplat_pipeline` with `action: "status"` and `run: N`. Note each job whose status is failed: its `job` id and name.
3. For the first failed job call `devplat_pipeline` with `action: "logs"`, `run: N`, `job: ID`. The end of the log holds the error. If the text is cut at the start and the error is not in it, call again with `tail_chars: 20000`.
4. Find the first real error (a compiler error, a failed test name, a missing file), not the last line. If it names a file and line, call `devplat_read` with `path` and `ref` set to the run's branch and `start_line`/`end_line` around that line.
5. Answer in three lines: which run and job failed, the error in one sentence, and the likely fix (the file and what to change). Do not guess: if the log does not show the cause, say what you saw.
6. Only if the owner asks to track it: call `devplat_issue` with `action: "open"`, a title like `CI failing: <job> on <branch>`, and a body with the run number, the error line and the fix (this asks the owner first).

A failed run on a fork's code may be waiting for approval, not broken: if there are no jobs, say so.
