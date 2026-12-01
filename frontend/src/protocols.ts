/**
 * The protocols a hub speaks, as the Protocols panel shows them. The hub gives the list (GET /v1/protocols), runs each
 * protocol once on request (POST /v1/protocols/check), and sends one message through one (POST /v1/protocols/try). The
 * functions here are pure: they read those answers and build the bodies, and the panel makes the requests.
 */

export type ProtocolId = 'mcp' | 'api' | 'cli' | 'a2a' | 'acp'

/** One protocol as GET /v1/protocols describes it. Each protocol has an address, a command, or both. */
export interface ProtocolInfo {
  id: ProtocolId
  name: string
  summary: string
  endpoint?: string
  ollama_endpoint?: string
  control_endpoint?: string
  card?: string
  command?: string
  all_tools_command?: string
  examples?: string[]
  /** A config snippet for a client, as a JSON object (MCP and ACP). */
  config?: Record<string, unknown>
  protocol_version?: string | number
}

export interface ProtocolsReply {
  base: string
  protocols: ProtocolInfo[]
}

/** One line of the check: the protocol, whether it passed, and what the check saw. */
export interface CheckRow {
  protocol: string
  ok: boolean
  detail: string
}

export interface CheckResult {
  ok: boolean
  protocols: CheckRow[]
}

/** The answer to one message (POST /v1/protocols/try). `result` holds the protocol's own fields; `error` the reason. */
export interface TryReply {
  protocol: string
  ok: boolean
  result?: Record<string, unknown>
  error?: string
}

export type Status = 'ok' | 'failed' | 'unchecked'

/** The tools the MCP try can call: the core tools that read and need no argument. */
export const MCP_TRY_TOOLS = ['service_status', 'model_list', 'model_loaded'] as const

/** The address or command a user needs to reach a protocol, as one line of text. */
export function addressOf(p: ProtocolInfo): string {
  return p.endpoint ?? p.card ?? p.command ?? ''
}

/** A config snippet for a client, as the text a user pastes into its settings file. Null when there is none. */
export function configText(p: ProtocolInfo): string | null {
  return p.config ? JSON.stringify(p.config, null, 2) : null
}

/** The check row for one protocol, or null when no check has run (or the check did not include it). */
export function checkRow(result: CheckResult | null, id: ProtocolId): CheckRow | null {
  return result?.protocols.find((row) => row.protocol === id) ?? null
}

/** What the panel shows for a protocol: passed, failed, or not checked yet. */
export function statusOf(result: CheckResult | null, id: ProtocolId): Status {
  const row = checkRow(result, id)
  if (!row) return 'unchecked'
  return row.ok ? 'ok' : 'failed'
}

/** The words a status shows. */
export function statusLabel(status: Status): string {
  return status === 'ok' ? 'Working' : status === 'failed' ? 'Failed' : 'Not checked'
}

/** A one-line summary of a check: how many protocols passed, or that none has run. */
export function checkSummary(result: CheckResult | null): string {
  if (!result) return 'No check has run yet.'
  const passed = result.protocols.filter((row) => row.ok).length
  return `${passed} of ${result.protocols.length} protocols passed${result.ok ? '.' : '; see the failures below.'}`
}

/**
 * The body of one try. Null when there is nothing to send (a message protocol with an empty message). For MCP the body
 * names the tool; the CLI sends its status command.
 */
export function tryBody(id: ProtocolId, text: string, tool: string): Record<string, string> | null {
  switch (id) {
    case 'mcp':
      return { protocol: 'mcp', tool: (MCP_TRY_TOOLS as readonly string[]).includes(tool) ? tool : 'service_status' }
    case 'cli':
      return { protocol: 'cli' }
    case 'api':
    case 'a2a':
    case 'acp': {
      const message = text.trim()
      return message ? { protocol: id, text: message } : null
    }
  }
}

/** The text to show for a successful try: the protocol's answer, or its fields as JSON when it has no answer text. */
export function answerText(reply: TryReply): string {
  const answer = reply.result?.answer
  if (typeof answer === 'string') return answer
  return JSON.stringify(reply.result ?? {}, null, 2)
}

/** The text to show for a try that failed: the reason the hub gave. */
export function failureText(reply: TryReply): string {
  return reply.error ? `Failed: ${reply.error}` : 'Failed.'
}

/** Whether a protocol takes a message typed in the panel (the others have a button). */
export function takesMessage(id: ProtocolId): boolean {
  return id === 'api' || id === 'a2a' || id === 'acp'
}
