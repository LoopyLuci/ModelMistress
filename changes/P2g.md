### P2g: usage and spend records, price table, spend caps

- `src/broker/usage.rs`. Every finished broker call is appended to `<home>/broker-usage.jsonl`: task, project,
  provider, model, UTC day, input/output/reasoning tokens, cost and where the cost came from. No prompt, answer, key
  or token is ever written. Records survive a restart; a torn line is skipped on read.
- Cost: `free` (provider marked free, or the model runs on this machine or the owner's devices), else `reported` by
  the harness, else `priced` (tokens times the price table), else `unknown`. An unpriced paid model is `unknown`
  (`cost_usd` null, counted in `unknown_cost_calls`), never zero. Reasoning tokens are priced apart only when the price
  has `reasoning_per_mtok`; otherwise they are taken as part of the output tokens.
- Price table `<home>/broker-prices.json`, dollars per million tokens, key `provider/model` or a bare model name.
  Empty by default (free and local models need no entry).
- Spend caps `<home>/broker-spend.json`, dollars per UTC day: all together, per project, per provider. The gate
  (`limits.rs`) refuses a call once the day's spend has reached a cap, with a quota error that names the cap and says
  when to retry (next UTC day). Like the provider limits, the call that crosses the cap is served (spend is known
  afterwards). Day sums are loaded from the log on first use. Unreadable settings refuse rather than pass.
- Switches: `record_usage` (default on), `limits_enabled` (default on, no caps set), `refuse_unpriced` (default off:
  refuse a paid model with no price while a cap applies to the call, since its spend could not be counted).
- Operations: `broker.usage.query` (filters project, provider, model, task, from, to; group_by task, project,
  provider, model or day; otherwise the latest records), `broker.limits.get/set` (a number sets a cap, `null`
  removes it; a bad value changes nothing), `broker.prices.get/set` (`null` removes a price).
- The provider-level limits in `limits.rs` (per-provider tokens and spend) stay as they were.

Open:

- The query reads the whole log on each call and the day sums are read once per day; rotation/compaction of the log
  is not done.
- No screen yet (P4a). Tasks' own run records (P1) are not yet cross-linked to usage records beyond the task id.
