### P1c: providers, vault reuse, policy, limits

- A cloud provider now carries a broker record (protocols, locality, data policy, limits). It starts switched off and
  covers no data class. A changed address resets it, and a changed address or a removal takes the provider off every
  project. Old `providers.json` files load; the `provider.*` operations and peer keys behave as before.
- Projects (`projects.json`) list the providers and lanes that may see them; own sign-in per lane is off until named.
- `broker::limits::Gate` implements `Admission`: policy, then concurrent, per-minute and per-day limits. Daily counts
  are kept in `provider-usage.json`.
- Run tokens (`Keys::runs`): in memory, hashed, loopback only, expiring, scoped and budgeted.
- Not here: hub operations and screens to set these (P4a, P4b). Privacy mode is `Gate::set_privacy`; the hub setting
  that drives it comes with the operations.
- `key_ref` is not a stored field: a provider's vault entry is its own id, so no record can point a key at another
  address.
- A spend cap counts only what the caller reports as `cost_usd`; the forwarder (P2a) has to price each call.
