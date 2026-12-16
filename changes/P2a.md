### P2a: protocol adapters and the broker's model path

- New `POST /v1/responses` (OpenAI Responses) on the hub, for the owner, peer keys and run tokens.
- A run token is served by the broker on `/v1/chat/completions`, `/v1/responses` and `/v1/messages` only: policy and
  limits on every call, the provider's key added by the hub, errors redacted, streaming.
- A provider that speaks the client's protocol gets the request as sent. Otherwise it is translated (Chat, Responses,
  Messages in any direction); what the target cannot express is refused by name. Cache and identity hints are dropped,
  and the reasoning text of a translated answer is not passed on (its tokens are counted).
- Refused from a sandbox: provider-hosted tools (web search, code execution, MCP), remote or stored files and images,
  stored conversations, background runs.
- Every call sent is recorded in `provider-calls.jsonl`: task, project, provider, model, tokens, cost. Figures the
  provider did not give are estimated and marked.
- Prices come from `provider-prices.json` (`{provider: {model prefix: {input, cached_input, output}}}`, US dollars per
  million tokens); none ship. A provider with a spend cap refuses a model with no price. An engine verified local costs
  zero.
- A provider said to be local must resolve to this machine or to a configured host (devices, Ollama, fabric); the call
  is pinned to those addresses and uses no proxy.

Open:

- Local engines receiving any project's context without being listed: `broker/policy.rs` still asks for the project to
  list them and for a data class that covers it.
- With the setting `allow_loopback_no_token` on, a sandbox that drops its token is treated as the owner.
- The hub's own chat (not a task) writes no record in `provider-calls.jsonl`.
- No screen or operation yet for prices or the call record (P4a, P4b).
