/** Sample telemetry for the Sentinel view when the hub is not asked (`?demo=1` and the preview route). */

export interface TelEvent {
  seq: number
  event_id: string
  trace_id: string
  span_id: string
  parent_span_id: string | null
  agent_id: string
  session_id: string
  kind: string
  name: string
  status: string
  ts_wall_ms: number
  ts_mono_ns: number
  duration_ms: number | null
  attrs: Record<string, unknown>
  body: string
  audit: boolean
}

const TRACE = 'aabbccddeeff00112233445566778899'
const T0 = 1_767_225_600_000

function ev(p: Partial<TelEvent> & Pick<TelEvent, 'seq' | 'kind' | 'name'>): TelEvent {
  return {
    event_id: `e${p.seq}`,
    trace_id: TRACE,
    span_id: p.span_id || p.seq.toString(16).padStart(16, '0'),
    parent_span_id: p.parent_span_id ?? '0000000000000001',
    agent_id: 'misty',
    session_id: 'demo',
    status: 'ok',
    ts_wall_ms: T0 + p.seq * 40,
    ts_mono_ns: p.seq * 1_000_000,
    duration_ms: 12,
    attrs: {},
    body: '',
    audit: false,
    ...p,
  }
}

export const DEMO_EVENTS: TelEvent[] = [
  ev({ seq: 1, span_id: '0000000000000001', parent_span_id: null, kind: 'hub.op', name: 'misty.chat', duration_ms: 860, agent_id: 'hub', body: '', attrs: { op: 'misty.chat' } }),
  ev({ seq: 2, span_id: '0000000000000002', kind: 'agent.route', name: 'main', duration_ms: 4, attrs: { role: 'main', reasons: ['a short question', 'the main model is already loaded'] }, body: 'a short question' }),
  ev({ seq: 3, span_id: '0000000000000003', kind: 'agent.plan', name: 'route', duration_ms: 2, attrs: { tools: true, rag: false }, body: 'answer with tools' }),
  ev({ seq: 4, span_id: '0000000000000004', parent_span_id: '0000000000000002', kind: 'gen_ai.chat', name: 'misty-main', duration_ms: 420, attrs: { 'gen_ai.system': 'llama.cpp', 'gen_ai.request.model': 'misty-main', 'gen_ai.usage.input_tokens': 180, 'gen_ai.usage.output_tokens': 96, 'gen_ai.response.finish_reasons': 'stop', ttft_ms: 48, tokens_per_second: 42.1 }, body: '' }),
  ev({ seq: 5, span_id: '0000000000000005', parent_span_id: '0000000000000004', kind: 'gen_ai.reasoning', name: 'reasoning', duration_ms: 90, body: 'The folder listing is enough. I will not run a shell.' }),
  ev({ seq: 6, span_id: '0000000000000006', kind: 'gen_ai.tool', name: 'fs_list', duration_ms: 6, status: 'ok', attrs: { args: { path: '.' }, 'tool.name': 'fs_list' }, body: '' }),
  ev({ seq: 7, span_id: '0000000000000007', kind: 'agent.side_effect', name: 'fs_list', duration_ms: 6, attrs: { class: 'file' }, body: '' }),
  ev({ seq: 8, span_id: '0000000000000008', kind: 'agent.approval', name: 'shell_run', status: 'denied', duration_ms: 1, attrs: { decision: 'denied' }, body: 'the owner said no' }),
  ev({ seq: 9, span_id: '0000000000000009', kind: 'agent.memory', name: 'rag_search', duration_ms: 8, attrs: { op: 'read' }, body: '' }),
  ev({ seq: 10, span_id: '000000000000000a', kind: 'agent.skill', name: 'skill_read', duration_ms: 3, attrs: { name: 'notes' }, body: '' }),
  ev({ seq: 11, span_id: '000000000000000b', kind: 'roundtable.message', name: 'turn', agent_id: 'ada', session_id: 'table-demo', duration_ms: 0, attrs: { text: 'Ship the telemetry store first.' }, body: 'Ship the telemetry store first.' }),
  ev({ seq: 12, span_id: '000000000000000c', kind: 'roundtable.vote', name: 'vote', agent_id: 'ada', session_id: 'table-demo', duration_ms: 0, attrs: { vote: 'approve' }, body: 'approve' }),
  ev({ seq: 13, span_id: '000000000000000d', kind: 'roundtable.vote', name: 'vote', agent_id: 'bea', session_id: 'table-demo', duration_ms: 0, attrs: { vote: 'approve' }, body: 'approve' }),
  ev({ seq: 14, span_id: '000000000000000e', kind: 'roundtable.verdict', name: 'table.concluded', agent_id: 'table', session_id: 'table-demo', duration_ms: 0, attrs: { outcome: 'approved' }, body: 'approved' }),
  ev({ seq: 15, span_id: '000000000000000f', kind: 'agent.handoff', name: 'fast->main', agent_id: 'fast', duration_ms: 0, attrs: { from: 'fast', to: 'main', why: 'the answer was thin' }, body: 'the answer was thin' }),
  ev({ seq: 16, span_id: '0000000000000010', kind: 'workflow.node', name: 'ask', agent_id: 'workflow', session_id: 'pipe-1', status: 'ok', duration_ms: 200, attrs: { attempt: 1 }, body: '' }),
  ev({ seq: 17, span_id: '0000000000000011', kind: 'workflow.loop', name: 'map[0]', agent_id: 'workflow', session_id: 'pipe-1', status: 'ok', duration_ms: 40, attrs: { attempt: 1 }, body: '' }),
  ev({ seq: 18, span_id: '0000000000000012', kind: 'gen_ai.invoke', name: 'cloud/openai/gpt', agent_id: 'hub', duration_ms: 900, attrs: { 'gen_ai.system': 'openai', 'gen_ai.request.model': 'gpt', 'gen_ai.usage.input_tokens': 40, 'gen_ai.usage.output_tokens': 20, 'gen_ai.usage.cost': 0.002 }, body: '' }),
  ev({ seq: 19, span_id: '0000000000000013', kind: 'host.sample', name: 'host', agent_id: 'host', session_id: 'host', duration_ms: 0, attrs: { cpu_pct: 6.2, ram_used_mb: 18400, ram_total_mb: 64000, vram_used_mb: null }, body: '' }),
  ev({ seq: 20, span_id: '0000000000000014', kind: 'roundtable.escalation', name: 'table.awaiting', agent_id: 'table', session_id: 'table-demo', status: 'waiting', duration_ms: 0, body: 'waiting for the owner' }),
]

export function visibleRange(scrollTop: number, viewH: number, itemH: number, n: number, overscan = 6): { start: number; end: number } {
  const start = Math.max(0, Math.floor(scrollTop / itemH) - overscan)
  const end = Math.min(n, Math.ceil((scrollTop + viewH) / itemH) + overscan)
  return { start, end }
}

export function matches(ev: TelEvent, f: { kind: string; agent: string; status: string; q: string }): boolean {
  if (f.kind && !ev.kind.includes(f.kind.trim())) return false
  if (f.agent && ev.agent_id !== f.agent.trim()) return false
  if (f.status && ev.status !== f.status.trim()) return false
  if (f.q) {
    const blob = `${ev.kind} ${ev.name} ${ev.body} ${ev.agent_id}`.toLowerCase()
    if (!blob.includes(f.q.trim().toLowerCase())) return false
  }
  return true
}

export interface Bar {
  seq: number
  name: string
  kind: string
  status: string
  left: number
  width: number
  depth: number
  label: string
}

export function waterfall(events: TelEvent[]): Bar[] {
  if (!events.length) return []
  const t0 = Math.min(...events.map((e) => e.ts_wall_ms))
  const ends = events.map((e) => e.ts_wall_ms + (e.duration_ms || 1))
  const span = Math.max(1, Math.max(...ends) - t0)
  const depthOf = (e: TelEvent): number => {
    let d = 0
    let p = e.parent_span_id
    const guard = new Set<string>()
    while (p && !guard.has(p) && d < 8) {
      guard.add(p)
      const parent = events.find((x) => x.span_id === p)
      if (!parent) break
      d += 1
      p = parent.parent_span_id
    }
    return d
  }
  return events.map((e) => ({
    seq: e.seq,
    name: e.name,
    kind: e.kind,
    status: e.status,
    left: ((e.ts_wall_ms - t0) / span) * 100,
    width: Math.max(1.2, ((e.duration_ms || 1) / span) * 100),
    depth: depthOf(e),
    label: `${e.kind} ${e.name}`,
  }))
}

export function rollup(events: TelEvent[]): { kind: string; n: number; prompt: number; completion: number; cost: number }[] {
  const map = new Map<string, { kind: string; n: number; prompt: number; completion: number; cost: number }>()
  for (const e of events) {
    const row = map.get(e.kind) || { kind: e.kind, n: 0, prompt: 0, completion: 0, cost: 0 }
    row.n += 1
    if (e.kind === 'gen_ai.chat' || e.kind === 'gen_ai.invoke') {
      row.prompt += Number(e.attrs['gen_ai.usage.input_tokens'] || 0)
      row.completion += Number(e.attrs['gen_ai.usage.output_tokens'] || 0)
      row.cost += Number(e.attrs['gen_ai.usage.cost'] || 0)
    }
    map.set(e.kind, row)
  }
  return [...map.values()]
}
