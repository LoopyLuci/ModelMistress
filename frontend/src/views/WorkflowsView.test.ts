import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount, type VueWrapper } from '@vue/test-utils'

vi.mock('@/transport', async (orig) => ({
  ...(await orig<typeof import('@/transport')>()),
  hubFetch: vi.fn(),
  sse: vi.fn(),
}))

import { hubFetch, sse } from '@/transport'
import { layoutGraph, toYaml, type WorkflowGraph } from '@/workflows'
import WorkflowsView from './WorkflowsView.vue'

const templates = [
  { name: 'prompt_chaining', title: 'Prompt chaining', summary: 'Outline, expand, then polish.' },
  { name: 'routing', title: 'Routing', summary: 'Classify, then take the matching specialist.' },
  { name: 'parallelization', title: 'Parallelization', summary: 'Fan a list out and join in order.' },
  { name: 'orchestrator_workers', title: 'Orchestrator and workers', summary: 'Plan, fan out, synthesize.' },
  { name: 'evaluator_optimizer', title: 'Evaluator and optimizer', summary: 'Draft and revise until it passes.' },
  { name: 'long_horizon_harness', title: 'Long-horizon harness', summary: 'Plan, compact, and verify.' },
]

const chain: WorkflowGraph = {
  id: 'prompt_chaining',
  name: 'Prompt chaining',
  description: 'Outline, expand, and polish.',
  entry: 'outline',
  nodes: [
    { id: 'outline', kind: 'llm_call', prompt: 'OUTLINE', output_key: 'outline' },
    { id: 'expand', kind: 'llm_call', prompt: 'EXPAND', output_key: 'draft' },
    { id: 'polish', kind: 'llm_call', prompt: 'POLISH', output_key: 'final' },
  ],
  edges: [
    { from: 'outline', to: 'expand', when: { op: 'always' }, role: 'normal' },
    { from: 'expand', to: 'polish', when: { op: 'always' }, role: 'normal' },
  ],
  budget: { max_steps: 500, max_tokens: 200000, max_tool_calls: 200, max_cost_micros: 10000000, max_wall_ms: 1800000 },
  version: 1,
}

const run = {
  id: 'run-abcdef123456',
  workflow_id: 'prompt_chaining',
  status: 'succeeded',
  current_node: 'polish',
  error: '',
  steps: 3,
  tokens: 24,
  tool_calls: 0,
  created_ms: 1_700_000_000_000,
  updated_ms: 1_700_000_000_500,
  state: { final: 'polished final' },
  parent_run_id: '',
  parent_checkpoint_id: '',
  cost_micros: 3,
  active_ms: 1200,
  definition: chain,
  input: { task: 'a short note' },
}

const checkpoint = {
  id: 'cp-1',
  run_id: run.id,
  seq: 2,
  node_id: 'expand',
  phase: 'after',
  created_ms: 1_700_000_000_400,
  stack: [{ prefix: '', node_id: 'expand', state: { outline: '1. intro', draft: 'notes' } }],
}

let failTemplates = false
let failValidate = false
const calls: { path: string; method: string; body: string }[] = []

function json(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), { status, headers: { 'Content-Type': 'application/json' } })
}

function respond(path: string, method: string, body: string): Response {
  const pathname = new URL(path, 'http://hub.local').pathname
  if (pathname === '/v1/workflows/templates' && method === 'GET') {
    if (failTemplates) return json({ error: { message: 'the hub is offline' } }, 503)
    return json({ templates })
  }
  if (pathname.startsWith('/v1/workflows/templates/')) return json({ template: 'prompt_chaining', workflow: chain })
  if (pathname === '/v1/workflows/validate') {
    if (failValidate) {
      return json(
        { error: { message: 'the workflow is not valid', fields: { issues: [{ path: 'graph.edges[0]', message: 'dangling edge' }] } } },
        400,
      )
    }
    return json({ ok: true, issues: [] })
  }
  if (pathname === '/v1/workflows/import') return json({ workflow: chain })
  if (pathname === '/v1/workflows' && method === 'GET') {
    return json({ workflows: [{ id: 'prompt_chaining', name: 'Prompt chaining', description: '', updated_ms: 10 }] })
  }
  if (pathname === '/v1/workflows' && method === 'POST') return json({ workflow: chain })
  if (pathname === '/v1/workflows/prompt_chaining' && method === 'GET') return json({ workflow: chain })
  if (pathname === '/v1/workflows/prompt_chaining' && method === 'PUT') return json({ workflow: chain })
  if (pathname === '/v1/workflows/runs' && method === 'GET') {
    return json({
      runs: [
        {
          id: run.id,
          workflow_id: run.workflow_id,
          status: run.status,
          current_node: run.current_node,
          error: '',
          steps: run.steps,
          tokens: run.tokens,
          tool_calls: run.tool_calls,
          created_ms: run.created_ms,
          updated_ms: run.updated_ms,
        },
      ],
    })
  }
  if (pathname === '/v1/workflows/runs' && method === 'POST') return json({ run })
  if (pathname === `/v1/workflows/runs/${run.id}`) return json({ run })
  if (pathname === `/v1/workflows/runs/${run.id}/checkpoints`) return json({ checkpoints: [checkpoint] })
  if (pathname === `/v1/workflows/runs/${run.id}/checkpoints/${checkpoint.id}`) return json({ checkpoint })
  if (pathname === `/v1/workflows/runs/${run.id}/events`) {
    return json({
      events: [{ id: 1, run_id: run.id, ts_ms: run.updated_ms, kind: 'node_finished', data: { node: 'polish' } }],
    })
  }
  if (pathname === `/v1/workflows/runs/${run.id}/plan`) return json({ markdown: '1. gather\n2. act\n3. verify' })
  if (pathname === `/v1/workflows/runs/${run.id}/progress`) return json({ markdown: '## 1. outline' })
  if (pathname === `/v1/workflows/runs/${run.id}/fork`) {
    return json({ run: { ...run, id: 'run-forked', parent_run_id: run.id, parent_checkpoint_id: checkpoint.id } })
  }
  if (pathname === '/v1/workflows/approvals' || pathname.startsWith('/v1/workflows/approvals?')) {
    return json({
      approvals: [
        {
          id: 'ap-1',
          run_id: run.id,
          node_id: 'ship',
          iteration: 1,
          prompt: 'Ship it?',
          status: 'pending',
          note: '',
          created_ms: 5,
          decided_ms: 0,
        },
      ],
    })
  }
  if (pathname === '/v1/workflows/approvals/ap-1') {
    return json({
      approval: {
        id: 'ap-1',
        run_id: run.id,
        node_id: 'ship',
        iteration: 1,
        prompt: 'Ship it?',
        status: 'approved',
        note: '',
        created_ms: 5,
        decided_ms: 9,
      },
    })
  }
  if (pathname === '/v1/workflows/schedules' && method === 'GET') {
    return json({
      schedules: [
        {
          id: 'sch-1',
          workflow_id: 'prompt_chaining',
          kind: 'webhook',
          spec: {},
          enabled: true,
          next_fire_ms: 0,
          last_fire_ms: 0,
          input: {},
          token: 'hook-token',
          created_ms: 4,
        },
      ],
    })
  }
  if (pathname === '/v1/workflows/schedules' && method === 'POST') {
    return json({
      schedule: {
        id: 'sch-2',
        workflow_id: 'prompt_chaining',
        kind: 'interval',
        spec: { every_ms: 60000 },
        enabled: true,
        next_fire_ms: 99,
        last_fire_ms: 0,
        input: {},
        token: '',
        created_ms: 8,
      },
    })
  }
  if (pathname.startsWith('/v1/workflows/schedules/') && method === 'DELETE') return json({ deleted: true })
  return json({ error: { message: `no route ${method} ${pathname}` } }, 404)
}

beforeEach(() => {
  failTemplates = false
  failValidate = false
  calls.length = 0
  vi.mocked(sse).mockReset()
  vi.mocked(sse).mockResolvedValue(undefined)
  vi.mocked(hubFetch).mockReset()
  vi.mocked(hubFetch).mockImplementation(async (path: string, init?: RequestInit) => {
    const method = init?.method || 'GET'
    const body = typeof init?.body === 'string' ? init.body : ''
    calls.push({ path, method, body })
    return respond(path, method, body)
  })
})

let wrapper: VueWrapper | undefined
afterEach(() => {
  wrapper?.unmount()
  wrapper = undefined
})

async function open() {
  wrapper = mount(WorkflowsView)
  await flushPromises()
  return wrapper
}

const button = (w: VueWrapper, text: string) => {
  const found = w.findAll('button').find((item) => item.text().replace(/\s+/g, ' ').trim() === text)
    ?? w.findAll('button').find((item) => item.text().includes(text))
  if (!found) throw new Error(`no button ${text}`)
  return found
}

describe('layout and yaml', () => {
  it('ranks a chain left to right and marks the back edge as a loop', () => {
    const laid = layoutGraph({
      ...chain,
      edges: [...chain.edges, { from: 'polish', to: 'outline', role: 'loop', when: { op: 'expr', expression: 'state.n < 3' } }],
    })
    const xs = Object.fromEntries(laid.nodes.map((node) => [node.id, node.x]))
    expect(xs.outline).toBeLessThan(xs.expand!)
    expect(xs.expand).toBeLessThan(xs.polish!)
    expect(laid.edges.find((edge) => edge.to === 'outline')?.loop).toBe(true)
    expect(laid.edges.find((edge) => edge.to === 'outline')?.label).toContain('state.n')
  })

  it('emits a readable yaml document', () => {
    const yaml = toYaml({ id: 'chain', nodes: [{ id: 'a', kind: 'code' }] })
    expect(yaml).toContain('id: chain')
    expect(yaml).toContain('- id: a')
    expect(yaml).toContain('kind: code')
  })
})

describe('studio', () => {
  it('shows the six templates and draws the chosen graph', async () => {
    const w = await open()
    expect(w.text()).toContain('Prompt chaining')
    expect(w.text()).toContain('Long-horizon harness')
    await button(w, 'Prompt chaining').trigger('click')
    await flushPromises()
    expect(w.text()).toContain('outline')
    expect(w.text()).toContain('expand')
    expect(w.text()).toContain('polish')
    expect(w.find('svg.graph').attributes('aria-label')).toContain('Prompt chaining')
  })

  it('adds a node onto the selected graph', async () => {
    const w = await open()
    await button(w, 'Prompt chaining').trigger('click')
    await flushPromises()
    await w.find('input[aria-label="New node id"]').setValue('extra')
    await button(w, 'Add node').trigger('click')
    expect(w.text()).toContain('extra')
  })

  it('shows validation issues from the hub', async () => {
    failValidate = true
    const w = await open()
    await button(w, 'Prompt chaining').trigger('click')
    await flushPromises()
    await button(w, 'Check').trigger('click')
    await flushPromises()
    expect(w.text()).toContain('dangling edge')
    expect(w.find('[aria-label="Validation issues"]').exists()).toBe(true)
  })

  it('reports a hub failure instead of an empty studio', async () => {
    failTemplates = true
    const w = await open()
    expect(w.find('[role="alert"]').text()).toContain('offline')
  })
})

describe('monitor, approvals, and schedules', () => {
  it('shows the budget, the plan, and forks from a checkpoint', async () => {
    const w = await open()
    await button(w, 'Monitor').trigger('click')
    await flushPromises()
    expect(w.text()).toContain('run-abcd')
    expect(w.text()).toContain('3 / 500')
    expect(w.text()).toContain('node finished')
    expect(w.text()).toContain('polish')
    expect(w.text()).toContain('1. gather')
    expect(w.text()).toContain('expand')
    await w.find('textarea[aria-label="State override"]').setValue('{"note":"forked"}')
    await button(w, 'Fork from here').trigger('click')
    await flushPromises()
    const fork = calls.find((call) => call.path.includes('/fork'))
    expect(fork?.method).toBe('POST')
    expect(fork?.body).toContain('cp-1')
    expect(fork?.body).toContain('forked')
  })

  it('approves a waiting step', async () => {
    const w = await open()
    await button(w, 'Approvals').trigger('click')
    await flushPromises()
    expect(w.text()).toContain('Ship it?')
    await button(w, 'Approve').trigger('click')
    await flushPromises()
    const decision = calls.find((call) => call.path.includes('/approvals/ap-1'))
    expect(decision?.method).toBe('POST')
    expect(JSON.parse(decision!.body).decision).toBe('approve')
  })

  it('lists a webhook and creates an interval trigger', async () => {
    const w = await open()
    await button(w, 'Schedules').trigger('click')
    await flushPromises()
    expect(w.text()).toContain('hook-token')
    expect(w.text()).toContain('x-workflow-token')
    await w.find('input[aria-label="Interval milliseconds"]').setValue('60000')
    await w.find('form').trigger('submit')
    await flushPromises()
    const created = calls.find((call) => call.path === '/v1/workflows/schedules' && call.method === 'POST')
    expect(JSON.parse(created!.body)).toMatchObject({ workflow_id: 'prompt_chaining', kind: 'interval', spec: { every_ms: 60000 } })
  })
})
