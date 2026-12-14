### P2c: queue

- `mm-agent-queue`: `Queue` (SQLite file) and `Dispatcher`, which runs each task through an `Attempt` trait: place,
  run, publish, fallback, sandbox probe. An attempt is stopped by dropping its future, so it must end its processes
  then (P3a).
- A task is held by a lease the dispatcher renews; an expired one means the process is gone, and the task is queued
  again with an attempt counted. One interrupted while publishing goes to `needs_owner` instead.
- Retries end at `max_attempts`. Lane changes, quota waits, `Retry-After` delays and a missing sandbox use none.
- A task with an empty write scope locks nothing. Scopes are compared within one project, ignoring case.
- A recurring task is one row with an interval in seconds (no calendar expressions); missed rounds are skipped.
- Slot limits, pause, watchdog interval, backoff and quota wait are in `Config`; hub settings come with P4a. The
  default slot counts (4 in all, 2 per lane and project, 4 per provider) are the queue's own choice.
