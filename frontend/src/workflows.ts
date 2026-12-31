// Client for the workflow engine: graphs, runs, approvals, and schedules.
// The hub is the source of truth. This module only shapes requests and lays a graph out for the studio.

import { hubFetch, sse } from '@/transport'

export interface TemplateInfo {
  name: string
  title: string
  summary: string
}

export interface LoopSpec {
  max_iterations?: number
  convergence_key?: string
  convergence_delta?: number
  verifier_key?: string
}

export interface GraphNode {
  id: string
  kind: string
  description?: string
  loop_spec?: LoopSpec
  [key: string]: unknown
}

export interface GraphEdge {
  from: string
  to: string
  when?: { op?: string; key?: string; value?: unknown; expression?: string } | string
  role?: string
}

export interface Budget {
  max_tokens: number
  max_wall_ms: number
  max_cost_micros: number
  max_steps: number
  max_tool_calls: number
}

export interface WorkflowGraph {
  id: string
  name: string
  description?: string
  entry: string
  nodes: GraphNode[]
  edges: GraphEdge[]
  channels?: { key: string; reducer: string; initial?: unknown }[]
  budget?: Partial<Budget>
  safety?: { require_approval_for_risky?: boolean; loop_guard?: boolean }
  harness?: { plan_key?: string; compact_after_chars?: number }
  version?: number
}

export interface WorkflowSummary {
  id: string
  name: string
  description: string
  updated_ms: number
}

export interface RunSummary {
  id: string
  workflow_id: string
  status: string
  current_node: string
  error: string
  steps: number
  tokens: number
  tool_calls: number
  created_ms: number
  updated_ms: number
}

export interface StoredRun extends RunSummary {
  state: Record<string, unknown>
  parent_run_id: string
  parent_checkpoint_id: string
  cost_micros: number
  active_ms: number
  definition: WorkflowGraph
  input: unknown
}

export interface Checkpoint {
  id: string
  run_id: string
  seq: number
  node_id: string
  phase: string
  created_ms: number
  stack: { prefix: string; node_id: string; state: Record<string, unknown> }[]
}

export interface Approval {
  id: string
  run_id: string
  node_id: string
  iteration: number
  prompt: string
  status: string
  note: string
  created_ms: number
  decided_ms: number
}

export interface Schedule {
  id: string
  workflow_id: string
  kind: string
  spec: unknown
  enabled: boolean
  next_fire_ms: number
  last_fire_ms: number
  input: unknown
  token: string
  created_ms: number
}

export interface RunEvent {
  id: number
  run_id: string
  ts_ms: number
  kind: string
  data: Record<string, unknown>
}

export interface ValidationIssue {
  path: string
  message: string
}

export class HubError extends Error {
  status: number
  fields: Record<string, unknown> | null

  constructor(message: string, status: number, fields: Record<string, unknown> | null) {
    super(message)
    this.name = 'HubError'
    this.status = status
    this.fields = fields
  }
}

const DEFAULT_BUDGET: Budget = {
  max_tokens: 200_000,
  max_wall_ms: 30 * 60 * 1000,
  max_cost_micros: 10_000_000,
  max_steps: 500,
  max_tool_calls: 200,
}

export const NODE_KINDS: { kind: string; label: string }[] = [
  { kind: 'llm_call', label: 'LLM call' },
  { kind: 'tool_call', label: 'Tool' },
  { kind: 'sub_agent', label: 'Sub-agent' },
  { kind: 'code', label: 'Code' },
  { kind: 'human_approval', label: 'Approval' },
  { kind: 'parallel_fan_out', label: 'Fan-out' },
  { kind: 'subgraph', label: 'Subgraph' },
  { kind: 'agent_handoff', label: 'Handoff' },
  { kind: 'evaluator', label: 'Evaluator' },
  { kind: 'router', label: 'Router' },
  { kind: 'compactor', label: 'Compactor' },
]

export function kindLabel(kind: string): string {
  return NODE_KINDS.find((item) => item.kind === kind)?.label ?? kind
}

export function blankGraph(): WorkflowGraph {
  return {
    id: 'untitled',
    name: 'Untitled workflow',
    description: '',
    entry: 'start',
    nodes: [{ id: 'start', kind: 'code', expression: '1', output_key: 'n' }],
    edges: [],
    channels: [],
    budget: { ...DEFAULT_BUDGET },
    safety: { require_approval_for_risky: true, loop_guard: true },
    harness: {},
    version: 1,
  }
}

export function budgetOf(graph: WorkflowGraph | undefined): Budget {
  return { ...DEFAULT_BUDGET, ...(graph?.budget ?? {}) }
}

export function gaugePercent(used: number, max: number): number {
  if (!max || max <= 0) return 0
  return Math.max(0, Math.min(100, (used / max) * 100))
}

export function formatDuration(ms: number): string {
  if (!Number.isFinite(ms) || ms <= 0) return '0 s'
  if (ms < 1000) return `${Math.round(ms)} ms`
  const seconds = Math.round(ms / 1000)
  if (seconds < 60) return `${seconds} s`
  const minutes = Math.floor(seconds / 60)
  const rest = seconds % 60
  if (minutes < 60) return rest ? `${minutes} min ${rest} s` : `${minutes} min`
  const hours = Math.floor(minutes / 60)
  return `${hours} h ${minutes % 60} min`
}

export function formatWhen(ms: number): string {
  if (!ms) return '—'
  const date = new Date(ms)
  if (Number.isNaN(date.getTime())) return '—'
  return date.toLocaleString()
}

export function eventLine(event: RunEvent): string {
  const data = event.data || {}
  const node = typeof data.node === 'string' ? data.node : ''
  const message = typeof data.message === 'string' ? data.message : ''
  const error = typeof data.error === 'string' ? data.error : ''
  const status = typeof data.status === 'string' ? data.status : ''
  const prompt = typeof data.prompt === 'string' ? data.prompt : ''
  return [node, status, message, error, prompt].filter(Boolean).join(' · ')
}

async function readJson<T>(path: string, init: RequestInit = {}): Promise<T> {
  const headers = new Headers(init.headers || {})
  headers.set('Accept', 'application/json')
  if (init.body && !headers.has('Content-Type')) headers.set('Content-Type', 'application/json')
  const response = await hubFetch(path, { ...init, headers })
  const text = await response.text()
  let body: unknown = null
  if (text) {
    try {
      body = JSON.parse(text)
    } catch {
      body = null
    }
  }
  if (!response.ok) {
    const record = body && typeof body === 'object' ? (body as { error?: { message?: string; fields?: unknown } }) : {}
    const message = record.error?.message || text || `${response.status}`
    const fields =
      record.error?.fields && typeof record.error.fields === 'object'
        ? (record.error.fields as Record<string, unknown>)
        : null
    throw new HubError(message, response.status, fields)
  }
  return body as T
}

export function listTemplates(): Promise<{ templates: TemplateInfo[] }> {
  return readJson('/v1/workflows/templates')
}

export function getTemplate(name: string): Promise<{ template: string; workflow: WorkflowGraph }> {
  return readJson(`/v1/workflows/templates/${encodeURIComponent(name)}`)
}

export function listWorkflows(): Promise<{ workflows: WorkflowSummary[] }> {
  return readJson('/v1/workflows')
}

export function getWorkflow(id: string): Promise<{ workflow: WorkflowGraph }> {
  return readJson(`/v1/workflows/${encodeURIComponent(id)}`)
}

export function saveWorkflow(graph: WorkflowGraph, exists: boolean): Promise<{ workflow: WorkflowGraph }> {
  const path = exists ? `/v1/workflows/${encodeURIComponent(graph.id)}` : '/v1/workflows'
  return readJson(path, { method: exists ? 'PUT' : 'POST', body: JSON.stringify(graph) })
}

export function importWorkflow(text: string, format: string): Promise<{ workflow: WorkflowGraph }> {
  return readJson('/v1/workflows/import', { method: 'POST', body: JSON.stringify({ text, format }) })
}

export function exportWorkflow(id: string, format: 'json' | 'yaml'): Promise<string> {
  return hubFetch(`/v1/workflows/${encodeURIComponent(id)}/export?format=${format}`).then(async (response) => {
    const text = await response.text()
    if (!response.ok) throw new HubError(text || `${response.status}`, response.status, null)
    return text
  })
}

export async function validateGraph(graph: WorkflowGraph): Promise<ValidationIssue[]> {
  try {
    await readJson('/v1/workflows/validate', { method: 'POST', body: JSON.stringify(graph) })
    return []
  } catch (err) {
    if (err instanceof HubError && Array.isArray(err.fields?.issues)) {
      return err.fields.issues as ValidationIssue[]
    }
    throw err
  }
}

export function startRun(body: {
  workflow_id?: string
  graph?: WorkflowGraph
  input: unknown
  wait?: boolean
}): Promise<{ run: StoredRun }> {
  return readJson('/v1/workflows/runs', { method: 'POST', body: JSON.stringify({ wait: false, ...body }) })
}

export function listRuns(): Promise<{ runs: RunSummary[] }> {
  return readJson('/v1/workflows/runs')
}

export function getRun(id: string): Promise<{ run: StoredRun }> {
  return readJson(`/v1/workflows/runs/${encodeURIComponent(id)}`)
}

export function controlRun(id: string, action: 'pause' | 'resume' | 'cancel'): Promise<{ run: StoredRun }> {
  return readJson(`/v1/workflows/runs/${encodeURIComponent(id)}/${action}`, { method: 'POST', body: '{}' })
}

export function listCheckpoints(id: string): Promise<{ checkpoints: Checkpoint[] }> {
  return readJson(`/v1/workflows/runs/${encodeURIComponent(id)}/checkpoints`)
}

export function getCheckpoint(runId: string, checkpointId: string): Promise<{ checkpoint: Checkpoint }> {
  return readJson(
    `/v1/workflows/runs/${encodeURIComponent(runId)}/checkpoints/${encodeURIComponent(checkpointId)}`,
  )
}

export function forkRun(
  runId: string,
  checkpointId: string,
  stateOverride: unknown,
): Promise<{ run: StoredRun }> {
  return readJson(`/v1/workflows/runs/${encodeURIComponent(runId)}/fork`, {
    method: 'POST',
    body: JSON.stringify({ checkpoint_id: checkpointId, state_override: stateOverride, wait: false }),
  })
}

export function listEvents(id: string): Promise<{ events: RunEvent[] }> {
  return readJson(`/v1/workflows/runs/${encodeURIComponent(id)}/events`)
}

export function getPlan(id: string): Promise<{ markdown: string }> {
  return readJson(`/v1/workflows/runs/${encodeURIComponent(id)}/plan`)
}

export function getProgress(id: string): Promise<{ markdown: string }> {
  return readJson(`/v1/workflows/runs/${encodeURIComponent(id)}/progress`)
}

export function listApprovals(status: string): Promise<{ approvals: Approval[] }> {
  const query = status ? `?status=${encodeURIComponent(status)}` : ''
  return readJson(`/v1/workflows/approvals${query}`)
}

export function decideApproval(
  id: string,
  decision: 'approve' | 'reject',
  note: string,
): Promise<{ approval: Approval }> {
  return readJson(`/v1/workflows/approvals/${encodeURIComponent(id)}`, {
    method: 'POST',
    body: JSON.stringify({ decision, note }),
  })
}

export function listSchedules(): Promise<{ schedules: Schedule[] }> {
  return readJson('/v1/workflows/schedules')
}

export function createSchedule(body: {
  workflow_id: string
  kind: string
  spec: unknown
  input: unknown
  token?: string
}): Promise<{ schedule: Schedule }> {
  return readJson('/v1/workflows/schedules', { method: 'POST', body: JSON.stringify(body) })
}

export function deleteSchedule(id: string): Promise<{ deleted: boolean }> {
  return readJson(`/v1/workflows/schedules/${encodeURIComponent(id)}`, { method: 'DELETE' })
}

export function watchRun(
  id: string,
  after: number,
  onEvent: (event: RunEvent) => void,
  signal: AbortSignal,
): Promise<void> {
  return sse(`/v1/workflows/runs/${encodeURIComponent(id)}/stream?after=${after}`, null, (data) => {
    if (data && typeof data === 'object' && typeof (data as RunEvent).kind === 'string') onEvent(data as RunEvent)
  }, signal)
}

export interface LaidNode {
  id: string
  kind: string
  x: number
  y: number
  w: number
  h: number
  entry: boolean
}

export interface LaidEdge {
  from: string
  to: string
  role: string
  loop: boolean
  label: string
  labelX: number
  labelY: number
  path: string
}

export interface Layout {
  nodes: LaidNode[]
  edges: LaidEdge[]
  width: number
  height: number
}

const NODE_W = 168
const NODE_H = 58
const COL_GAP = 96

function edgeLabel(edge: GraphEdge): string {
  const when = edge.when
  if (!when || when === 'always') return ''
  if (typeof when === 'string') return when
  if (when.op === 'always' || !when.op) return ''
  if (when.op === 'state_eq' || when.op === 'state_neq') {
    return typeof when.value === 'string' ? when.value : JSON.stringify(when.value)
  }
  if (when.op === 'state_truthy') return `${when.key}?`
  if (when.op === 'state_falsy') return `not ${when.key}`
  if (when.op === 'expr') return when.expression || 'expr'
  return when.op
}

function curve(from: LaidNode, to: LaidNode, loop: boolean, slot: number, slots: number): string {
  const x1 = from.x + from.w
  const spread = (slot - (slots - 1) / 2) * 14
  const y1 = from.y + from.h / 2 + spread
  const x2 = to.x
  const y2 = to.y + to.h / 2
  if (loop || x2 <= x1 + 8) {
    const drop = Math.max(from.y + from.h, to.y + to.h) + 36
    const mid = (x1 + x2) / 2
    return `M ${x1} ${y1} C ${x1 + 28} ${drop}, ${mid} ${drop}, ${x2 - 8} ${y2}`
  }
  const dx = Math.max(36, (x2 - x1) / 2)
  return `M ${x1} ${y1} C ${x1 + dx} ${y1}, ${x2 - dx} ${y2}, ${x2 - 8} ${y2}`
}

/** Left-to-right ranks from the entry node. Back edges become loops instead of stretching the rank. */
export function layoutGraph(graph: WorkflowGraph): Layout {
  const ids = graph.nodes.map((node) => node.id)
  const known = new Set(ids)
  const outgoing = new Map<string, string[]>()
  for (const id of ids) outgoing.set(id, [])
  for (const edge of graph.edges) {
    if (outgoing.has(edge.from) && known.has(edge.to)) outgoing.get(edge.from)!.push(edge.to)
  }
  const rank = new Map<string, number>()
  const entry = known.has(graph.entry) ? graph.entry : ids[0]
  if (entry) {
    rank.set(entry, 0)
    const queue = [entry]
    while (queue.length) {
      const id = queue.shift()!
      const here = rank.get(id) ?? 0
      for (const to of outgoing.get(id) || []) {
        if (!rank.has(to)) {
          rank.set(to, here + 1)
          queue.push(to)
        }
      }
    }
  }
  let tail = Math.max(0, ...rank.values(), 0)
  for (const id of ids) {
    if (!rank.has(id)) rank.set(id, ++tail)
  }
  const columns = new Map<number, string[]>()
  for (const id of ids) {
    const column = rank.get(id) ?? 0
    const list = columns.get(column) ?? []
    list.push(id)
    columns.set(column, list)
  }
  const order = [...columns.keys()].sort((a, b) => a - b)
  const pos = new Map<string, LaidNode>()
  let height = 120
  for (const column of order) {
    const list = columns.get(column) ?? []
    list.forEach((id, index) => {
      const node = graph.nodes.find((item) => item.id === id)
      pos.set(id, {
        id,
        kind: node?.kind || 'code',
        x: 20 + column * (NODE_W + COL_GAP),
        y: 20 + index * (NODE_H + 26),
        w: NODE_W,
        h: NODE_H,
        entry: id === graph.entry,
      })
    })
    const bottom = 20 + Math.max(0, list.length - 1) * (NODE_H + 26) + NODE_H
    height = Math.max(height, bottom + 20)
  }
  const nodes = ids.map((id) => pos.get(id)).filter((node): node is LaidNode => Boolean(node))
  const fan = new Map<string, number>()
  for (const edge of graph.edges) fan.set(edge.from, (fan.get(edge.from) ?? 0) + 1)
  const edges: LaidEdge[] = []
  const used = new Map<string, number>()
  for (const edge of graph.edges) {
    const from = pos.get(edge.from)
    const to = pos.get(edge.to)
    if (!from || !to) continue
    const loop = (rank.get(edge.to) ?? 0) <= (rank.get(edge.from) ?? 0)
    const slot = used.get(edge.from) ?? 0
    used.set(edge.from, slot + 1)
    const slots = fan.get(edge.from) ?? 1
    edges.push({
      from: edge.from,
      to: edge.to,
      role: edge.role || 'normal',
      loop,
      label: edgeLabel(edge),
      // Same-row labels sit above the shaft. Downward labels sit in the gap above the target.
      labelX: loop ? (from.x + to.x) / 2 + NODE_W / 4 : to.x - 14,
      labelY: loop
        ? Math.max(from.y, to.y) + NODE_H + 22
        : Math.abs(to.y - from.y) < 24
          ? to.y + 16
          : to.y - 8,
      path: curve(from, to, loop, slot, slots),
    })
  }
  if (edges.some((edge) => edge.loop)) {
    const lowest = nodes.reduce((max, node) => Math.max(max, node.y + node.h), 0)
    height = Math.max(height, lowest + 64)
  }
  const width = Math.max(360, 40 + order.length * (NODE_W + COL_GAP))
  return { nodes, edges, width, height }
}

function yamlScalar(value: unknown): string {
  if (value === null || value === undefined) return 'null'
  if (typeof value === 'boolean') return value ? 'true' : 'false'
  if (typeof value === 'number') return Number.isFinite(value) ? String(value) : 'null'
  const text = String(value)
  if (
    text === '' ||
    text !== text.trim() ||
    /[:#\n\r&*!|>%@`'"[\]{},]/.test(text) ||
    /^(true|false|null|yes|no|~)$/i.test(text) ||
    /^-?\d/.test(text)
  ) {
    return JSON.stringify(text)
  }
  return text
}

function isScalar(value: unknown): boolean {
  return value === null || value === undefined || typeof value !== 'object'
}

function emitKeyed(key: string, value: unknown, indent: number, dash: boolean): string[] {
  const pad = '  '.repeat(indent)
  const head = `${pad}${dash ? '- ' : ''}${key}`
  if (isScalar(value)) return [`${head}: ${yamlScalar(value)}`]
  if (Array.isArray(value) && value.length === 0) return [`${head}: []`]
  if (!Array.isArray(value) && value && Object.keys(value as object).length === 0) return [`${head}: {}`]
  return [`${head}:`, ...emitYaml(value, indent + 1)]
}

function emitYaml(value: unknown, indent: number): string[] {
  const pad = '  '.repeat(indent)
  if (isScalar(value)) return [`${pad}${yamlScalar(value)}`]
  if (Array.isArray(value)) {
    if (value.length === 0) return [`${pad}[]`]
    const lines: string[] = []
    for (const item of value) {
      if (isScalar(item)) {
        lines.push(`${pad}- ${yamlScalar(item)}`)
      } else if (Array.isArray(item)) {
        lines.push(`${pad}-`)
        lines.push(...emitYaml(item, indent + 1))
      } else {
        const record = item as Record<string, unknown>
        const keys = Object.keys(record)
        if (keys.length === 0) {
          lines.push(`${pad}- {}`)
          continue
        }
        const [first, ...rest] = keys
        lines.push(...emitKeyed(first!, record[first!], indent, true))
        for (const key of rest) lines.push(...emitKeyed(key, record[key], indent + 1, false))
      }
    }
    return lines
  }
  const record = value as Record<string, unknown>
  const keys = Object.keys(record)
  if (keys.length === 0) return [`${pad}{}`]
  const lines: string[] = []
  for (const key of keys) lines.push(...emitKeyed(key, record[key], indent, false))
  return lines
}

/** A small YAML emitter for the studio editor. Import still goes through the hub, which parses YAML. */
export function toYaml(value: unknown): string {
  return `${emitYaml(value, 0).join('\n')}\n`
}

export function graphText(graph: WorkflowGraph, format: 'json' | 'yaml'): string {
  return format === 'yaml' ? toYaml(graph) : `${JSON.stringify(graph, null, 2)}\n`
}

export function newNode(kind: string, id: string): GraphNode {
  const output = id
  const node: GraphNode = { id, kind, output_key: output }
  if (kind === 'llm_call') node.prompt = 'Reply in one short paragraph.'
  if (kind === 'tool_call') {
    node.tool = 'echo'
    node.arguments = {}
  }
  if (kind === 'code') node.expression = '1'
  if (kind === 'human_approval') node.prompt = 'Approve this step?'
  if (kind === 'router') node.expression = 'state.route'
  if (kind === 'evaluator') {
    node.criteria = 'PASS when the draft is specific.'
    node.subject_key = 'draft'
    node.pass_key = 'pass'
    node.feedback_key = 'feedback'
  }
  if (kind === 'compactor') {
    node.input_key = 'draft'
    node.max_chars = 800
  }
  if (kind === 'parallel_fan_out') {
    node.items_key = 'items'
    node.item_key = 'item'
    node.body = []
  }
  if (kind === 'agent_handoff') {
    node.to_agent = 'researcher'
    node.task = ''
  }
  if (kind === 'sub_agent') {
    node.agent = 'worker'
    node.task = 'Do the assigned task.'
  }
  if (kind === 'subgraph') node.graph_id = ''
  return node
}
