import { beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'

vi.mock('@/transport', async (orig) => ({ ...(await orig<typeof import('@/transport')>()), hubFetch: vi.fn() }))

import { hubFetch } from '@/transport'
import ProtocolsPanel from './ProtocolsPanel.vue'

const PROTOCOLS = {
  base: 'http://127.0.0.1:8000',
  protocols: [
    { id: 'mcp', name: 'MCP', summary: 'Model Context Protocol.', command: 'model-mistress mcp',
      config: { mcpServers: { modelmistress: { command: 'model-mistress', args: ['mcp'] } } } },
    { id: 'api', name: 'HTTP API', summary: 'OpenAI-compatible routes.', endpoint: 'http://127.0.0.1:8000/v1' },
    { id: 'cli', name: 'CLI', summary: 'The same operations from a terminal.', command: 'model-mistress' },
    { id: 'a2a', name: 'A2A', summary: 'Agent2Agent 1.0.', endpoint: 'http://127.0.0.1:8000/a2a',
      card: 'http://127.0.0.1:8000/.well-known/agent-card.json' },
    { id: 'acp', name: 'ACP', summary: 'Agent Client Protocol 1.', command: 'model-mistress acp' },
  ],
}

const CHECK = {
  ok: false,
  protocols: [
    { protocol: 'api', ok: true, detail: 'health answers' },
    { protocol: 'cli', ok: true, detail: 'status answered' },
    { protocol: 'mcp', ok: true, detail: '12 core tools' },
    { protocol: 'a2a', ok: false, detail: 'GetTask answered something else' },
    { protocol: 'acp', ok: true, detail: 'initialize answers protocol 1' },
  ],
}

function json(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), { status, headers: { 'Content-Type': 'application/json' } })
}

/** Answers each hub route the panel calls, and records the calls. */
function hub(routes: Record<string, () => Response>) {
  const calls: { path: string; init?: RequestInit }[] = []
  vi.mocked(hubFetch).mockImplementation(async (path: string, init?: RequestInit) => {
    calls.push({ path, init })
    const route = routes[path]
    if (!route) return json({ error: { message: `no test route for ${path}` } }, 404)
    return route()
  })
  return calls
}

beforeEach(() => {
  vi.mocked(hubFetch).mockReset()
})

describe('the Protocols panel', () => {
  it('lists the five protocols with their address or command, and the config snippets', async () => {
    hub({ '/v1/protocols': () => json(PROTOCOLS) })
    const wrapper = mount(ProtocolsPanel)
    await flushPromises()
    for (const name of ['MCP', 'HTTP API', 'CLI', 'A2A', 'ACP']) {
      expect(wrapper.find(`[aria-label="${name}"]`).exists(), name).toBe(true)
    }
    expect(wrapper.text()).toContain('http://127.0.0.1:8000/a2a')
    expect(wrapper.text()).toContain('model-mistress acp')
    expect(wrapper.find('pre.snippet').text()).toContain('"mcpServers"')
    expect(wrapper.text()).toContain('Not checked')
  })

  it('runs Check all with a POST and shows each protocol as working or failed', async () => {
    const calls = hub({ '/v1/protocols': () => json(PROTOCOLS), '/v1/protocols/check': () => json(CHECK) })
    const wrapper = mount(ProtocolsPanel)
    await flushPromises()
    await wrapper.find('button.btn.primary').trigger('click')
    await flushPromises()
    expect(calls.some((c) => c.path === '/v1/protocols/check' && c.init?.method === 'POST')).toBe(true)
    expect(wrapper.text()).toContain('4 of 5 protocols passed')
    expect(wrapper.find('[aria-label="A2A"]').text()).toContain('Failed')
    expect(wrapper.find('[aria-label="ACP"]').text()).toContain('Working')
    expect(wrapper.find('[aria-label="A2A"]').text()).toContain('GetTask answered something else')
  })

  it('sends a typed message through A2A and shows the answer the hub gives', async () => {
    const calls = hub({
      '/v1/protocols': () => json(PROTOCOLS),
      '/v1/protocols/try': () => json({ protocol: 'a2a', ok: true, result: { task: 't1', state: 'TASK_STATE_COMPLETED', answer: 'fig' } }),
    })
    const wrapper = mount(ProtocolsPanel)
    await flushPromises()
    const a2a = wrapper.find('[aria-label="A2A"]')
    await a2a.find('input[type="text"]').setValue('  Reply with: fig  ')
    await a2a.find('button.btn.primary').trigger('click')
    await flushPromises()
    const sent = calls.find((c) => c.path === '/v1/protocols/try')
    expect(JSON.parse(String(sent?.init?.body))).toEqual({ protocol: 'a2a', text: 'Reply with: fig' })
    expect(a2a.find('pre.snippet').text()).toBe('fig')
  })

  it('shows the hub\'s reason when a message fails, such as no model loaded', async () => {
    hub({
      '/v1/protocols': () => json(PROTOCOLS),
      '/v1/protocols/try': () => json({ protocol: 'acp', ok: false, error: 'no model is loaded: load one' }),
    })
    const wrapper = mount(ProtocolsPanel)
    await flushPromises()
    const acp = wrapper.find('[aria-label="ACP"]')
    await acp.find('input[type="text"]').setValue('hi')
    await acp.find('button.btn.primary').trigger('click')
    await flushPromises()
    expect(acp.find('pre.snippet').text()).toBe('Failed: no model is loaded: load one')
  })

  it('does not send an empty message, and sends the CLI status command without one', async () => {
    const calls = hub({
      '/v1/protocols': () => json(PROTOCOLS),
      '/v1/protocols/try': () => json({ protocol: 'cli', ok: true, result: { command: 'model-mistress status', answer: '{}' } }),
    })
    const wrapper = mount(ProtocolsPanel)
    await flushPromises()
    const api = wrapper.find('[aria-label="HTTP API"]')
    await api.find('button.btn.primary').trigger('click')
    await flushPromises()
    expect(api.find('pre.snippet').text()).toBe('Type a message first.')
    expect(calls.filter((c) => c.path === '/v1/protocols/try')).toHaveLength(0)

    const cli = wrapper.find('[aria-label="CLI"]')
    const run = cli.findAll('button').find((b) => b.text().includes('Run model-mistress status'))
    expect(run, 'the CLI card has its run button').toBeDefined()
    await run?.trigger('click')
    await flushPromises()
    const sent = calls.find((c) => c.path === '/v1/protocols/try')
    expect(JSON.parse(String(sent?.init?.body))).toEqual({ protocol: 'cli' })
  })
})
