import { describe, expect, it } from 'vitest'
import {
  addressOf,
  answerText,
  checkRow,
  checkSummary,
  configText,
  failureText,
  statusLabel,
  statusOf,
  takesMessage,
  tryBody,
  type CheckResult,
  type ProtocolInfo,
} from './protocols'

const mcp: ProtocolInfo = {
  id: 'mcp',
  name: 'MCP',
  summary: 'Model Context Protocol over stdio.',
  command: 'model-mistress mcp',
  config: { mcpServers: { modelmistress: { command: 'model-mistress', args: ['mcp'] } } },
}
const a2a: ProtocolInfo = {
  id: 'a2a',
  name: 'A2A',
  summary: 'Agent2Agent 1.0.',
  endpoint: 'http://127.0.0.1:8000/a2a',
  card: 'http://127.0.0.1:8000/.well-known/agent-card.json',
  protocol_version: '1.0',
}

const passed: CheckResult = {
  ok: false,
  protocols: [
    { protocol: 'api', ok: true, detail: 'health answers' },
    { protocol: 'a2a', ok: false, detail: 'GetTask answered something else' },
  ],
}

describe('the protocols panel reads what the hub answers', () => {
  it('gives the endpoint for a protocol that has one, else its command', () => {
    expect(addressOf(a2a)).toBe('http://127.0.0.1:8000/a2a')
    expect(addressOf(mcp)).toBe('model-mistress mcp')
  })

  it('shows a config snippet only for a protocol that has one, as pretty JSON', () => {
    expect(configText(a2a)).toBeNull()
    expect(JSON.parse(configText(mcp) ?? 'null')).toEqual(mcp.config)
    expect(configText(mcp)).toContain('\n  "mcpServers"')
  })

  it('reads one protocol out of a check, and says not checked when the check has no row for it', () => {
    expect(checkRow(passed, 'api')?.detail).toBe('health answers')
    expect(statusOf(passed, 'api')).toBe('ok')
    expect(statusOf(passed, 'a2a')).toBe('failed')
    expect(statusOf(passed, 'acp')).toBe('unchecked')
    expect(statusOf(null, 'mcp')).toBe('unchecked')
    expect(statusLabel('unchecked')).toBe('Not checked')
  })

  it('summarises a check by how many passed, and says so when none has run', () => {
    expect(checkSummary(null)).toBe('No check has run yet.')
    expect(checkSummary(passed)).toBe('1 of 2 protocols passed; see the failures below.')
    expect(checkSummary({ ok: true, protocols: passed.protocols.slice(0, 1) })).toBe('1 of 1 protocols passed.')
  })
})

describe('sending one message', () => {
  it('builds the body for a message protocol from the trimmed text, and nothing for an empty one', () => {
    expect(tryBody('acp', '  hello  ', 'service_status')).toEqual({ protocol: 'acp', text: 'hello' })
    expect(tryBody('a2a', '   ', 'service_status')).toBeNull()
    expect(takesMessage('api')).toBe(true)
    expect(takesMessage('cli')).toBe(false)
  })

  it('names one of the core MCP tools, and falls back to service_status for any other name', () => {
    expect(tryBody('mcp', '', 'model_list')).toEqual({ protocol: 'mcp', tool: 'model_list' })
    expect(tryBody('mcp', '', 'shutdown_everything')).toEqual({ protocol: 'mcp', tool: 'service_status' })
  })

  it('sends the CLI status command without a message', () => {
    expect(tryBody('cli', '', '')).toEqual({ protocol: 'cli' })
  })

  it('shows the answer text when the protocol gives one, and the fields as JSON when it does not', () => {
    expect(answerText({ protocol: 'a2a', ok: true, result: { task: 't1', state: 'TASK_STATE_COMPLETED', answer: 'Hi.' } })).toBe('Hi.')
    expect(answerText({ protocol: 'cli', ok: true, result: { command: 'model-mistress status' } })).toContain('"command"')
  })

  it('shows the hub\'s reason when a try fails', () => {
    expect(failureText({ protocol: 'api', ok: false, error: 'no model is loaded' })).toBe('Failed: no model is loaded')
    expect(failureText({ protocol: 'api', ok: false })).toBe('Failed.')
  })
})
