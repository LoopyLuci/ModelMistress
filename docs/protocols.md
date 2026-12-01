# The protocols: MCP, HTTP API, CLI, A2A and ACP

One hub, five ways in. Each one reaches the same models, with the same settings, the same keys and the same owner's
checks. The desktop app's **Protocols** panel (the Connect tab on Models) lists them, runs a check of each against the
running hub, and sends one message through each.

| Protocol | For | Where | Start with |
|---|---|---|---|
| **MCP** (Model Context Protocol) | agents such as Claude Code | `model-mistress mcp` over stdio | `model-mistress mcp` (`--all-tools` for every operation) |
| **HTTP API** | programs: OpenAI-compatible `/v1`, Ollama-compatible `/api`, and the control API `/v1/call/{op}` | `http://127.0.0.1:<port>` | the [API section of the README](../README.md#api) |
| **CLI** | a terminal | `model-mistress` | `model-mistress status` |
| **A2A** (Agent2Agent 1.0) | other agents | agent card `/.well-known/agent-card.json`, endpoint `POST /a2a` | the card, then `SendMessage` |
| **ACP** (Agent Client Protocol 1) | editors such as Zed | `model-mistress acp` over stdio | the editor's agent settings |

The hub must be running for each one (the CLI and the MCP and ACP commands find it through `control.json`, or start it
with `--start`).

## A2A

The hub is an A2A agent whose skill is chat. A **task** is one chat turn with a loaded model. Messages that share a
`contextId` are one conversation: the earlier turns go to the model with the new message.

- **Agent card:** `GET /.well-known/agent-card.json`, public (no token). It gives the endpoint
  (`supportedInterfaces[0].url`, the protocol binding `JSONRPC`, version `1.0`), the capabilities (streaming yes, push
  notifications no, extended card no), the skill, and the scheme (the hub's token).
- **Endpoint:** `POST /a2a`, JSON-RPC 2.0, with `Authorization: Bearer <token>`. The owner's token only: a peer key cannot
  use it. An `A2A-Version` header other than `1.0` is refused with `VERSION_NOT_SUPPORTED` (an absent header means 1.0).
- **Operations:** `SendMessage`, `SendStreamingMessage`, `GetTask` (with `historyLength`), `ListTasks` (filter by
  `contextId` and `status`), `CancelTask`, `SubscribeToTask` (polls the task until it finishes, at most 15 minutes).
- **Refused by name:** the push-notification methods (`PUSH_NOTIFICATION_NOT_SUPPORTED`) and `GetExtendedAgentCard`
  (`EXTENDED_AGENT_CARD_NOT_CONFIGURED`).
- **Messages:** the parts `text` and `data` are read; `raw` and `url` files are refused (`CONTENT_TYPE_NOT_SUPPORTED`).
  The answer is one artifact with one text part. The model is the `metadata.model` of the message, else the first loaded
  model. With no model loaded the task is `TASK_STATE_FAILED` and its status says why.
- **States:** `TASK_STATE_SUBMITTED`, `WORKING`, `COMPLETED`, `FAILED`, `CANCELED`, `REJECTED`. A task that finished
  cannot be canceled (`TASK_NOT_CANCELABLE`).
- **Limits, stated plainly:** tasks are kept in memory, the latest 200, so a restart forgets them (the protocol allows
  it). The chat is not streamed inside a task: `SendStreamingMessage` sends its events once the answer is ready.
  `returnImmediately` starts the turn in the background; `GetTask` shows the answer when it lands.
- **Errors** are JSON-RPC errors with HTTP 200, each with an `ErrorInfo` in `data` that names the reason
  (`TASK_NOT_FOUND`, `METHOD_NOT_FOUND`, `INVALID_PARAMS`, ...). A body that is not JSON answers with a parse error.
- **Spec:** the 1.0 names (PascalCase methods, `ROLE_USER`, `TASK_STATE_*`, parts with no `kind`) from
  <https://a2a-protocol.org/latest/specification/>. The legacy 0.3 names are not spoken.

## ACP (Agent Client Protocol)

`model-mistress acp` is an agent for an editor that speaks ACP. It reads JSON-RPC 2.0 messages on stdin, one per line,
and writes the answers and the `session/update` notifications on stdout. Its answers come from the running hub's chat
route, so the models and the owner's settings stay where they are.

```bash
model-mistress acp                  # the hub must be running
model-mistress acp --start          # starts one for this home when none answers
model-mistress acp --model qwen3    # answers with this model unless a session names another
```

- **Version:** 1 (the integer `initialize` negotiates; a newer client is answered with 1).
- **Methods:** `initialize`, `authenticate` (refused: no methods), `session/new` (needs an absolute `cwd`), `session/prompt`
  (streams `agent_message_chunk` updates, then `stopReason` `end_turn`), `session/cancel` (a notification that stops a
  running turn: its `stopReason` is `cancelled`).
- **Not offered, so not advertised:** `session/load`, session modes and config options, images and audio, MCP servers
  from the editor, and the agent's requests to the editor (file reads, writes, terminals, permission prompts). The
  prompt accepts text, text resources and resource links.
- **Context:** each session keeps its own history for the turns it runs.
- **Editor setting:** the desktop panel shows the snippet for a custom agent server (`agent_servers`). Check it against
  the current Zed documentation before relying on it; the snippet has not been run in Zed.

The spec pages used: <https://agentclientprotocol.com/protocol/overview>, the v1 initialization, session-setup and
prompt-turn pages, and the schema. The transport (newline-delimited JSON over stdio) is what this agent and Zed use; the
transport page was not among those read.

## The checks and the try

The desktop panel calls three owner-only routes:

- `GET /v1/protocols`: each protocol, its address, command and config snippet.
- `POST /v1/protocols/check`: runs each protocol once against this hub. The API lists the models; the CLI runs
  `model-mistress status` as the hub's own executable; MCP lists its tools over the same code `model-mistress mcp` runs;
  A2A fetches the card over HTTP and asks `GetTask` for a task that does not exist; ACP initializes and opens a session.
  A check does not generate text.
- `POST /v1/protocols/try` with `{"protocol": "mcp" | "api" | "cli" | "a2a" | "acp", "text": "...", "tool": "..."}`: sends
  one message through the protocol and returns its answer, or `ok: false` with the reason (for example "no model is
  loaded"). Only a try generates text, and only when a model is loaded.

## Tests

- Rust: `src/a2a.rs` (8 tests), `src/acp.rs` (8), `src/protocols.rs` (1): the card, the parts, the task states and their
  errors, the stream events, and ACP over an in-memory pipe (initialize, the session checks, parse errors, notifications).
- Frontend: `frontend/src/protocols.test.ts` (9): the panel's pure helpers. `frontend/src/components/ProtocolsPanel.test.ts`
  (5): the panel with the hub mocked: the list, Check all (a POST, with working and failed rows), a message through A2A,
  a failed message shown with the hub's reason, and an empty message not sent.
- On a running hub, with a real model (LFM2.5-1.2B-Instruct on the GPU, through the bundled `llama-server`):
  - **A2A:** `SendMessage` answers ("pong", "fig", "plum"). A second message in the same `contextId` recalls an earlier
    fact, and a new context does not. `SendStreamingMessage` sends its events. `returnImmediately` plus `GetTask` polling
    shows the answer when it lands. `CancelTask` stops a running task (it stays `CANCELED`); a finished task answers
    `TASK_NOT_CANCELABLE`. The card is public, `/a2a` needs the token, and a wrong `A2A-Version` is refused.
  - **ACP over stdio:** `initialize` answers protocol 1. A turn streams its `agent_message_chunk` updates. A second turn in
    the same session uses the first one's history (it answered "Mango"). A `session/cancel` during a turn ends it with
    `cancelled`, and the agent exits 0 when its input closes.
  - **MCP over stdio:** `chat_complete` answers ("kiwi"). `tools/list` gives the 12 core tools; `--all-tools` gives 159.
  - **Checks and tries:** all five checks pass, and each protocol's try answers.
  - **Peer keys (`mmk_`):** 403 on the protocol and A2A routes, 200 on `/v1/models`, the public card still 200, and a bad
    token 401.
- **Not checked:** an external A2A client or an editor (Zed) talking to the agent. The Zed snippet has not been run, and
  the A2A `securitySchemes` shape has not been checked against the proto. The desktop window was launched and its sidecar
  hub served the routes, but the window itself was not clicked (no computer-use access in that run).
