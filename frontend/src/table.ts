// Typed access to the round table's operations (table.*, src/table/ops.rs; docs/agent-sentinel-and-roundtable.md).

export type TableState = 'created' | 'running' | 'voting' | 'concluded' | 'paused' | 'aborted' | 'failed' | 'interrupted'

export interface TableEntry {
  n: number
  /** turn, human (the owner), proposal (the judge's) or vote. */
  kind: 'turn' | 'human' | 'proposal' | 'vote'
  agent: string
  role: string
  round: number
  text: string
  reasoning?: string
  ts_ms: number
  tokens: number
  trace?: string
  run?: string
  vote?: 'approve' | 'reject' | 'abstain'
  /** injection, empty, unparsed */
  flags?: string[]
}

export interface Verdict {
  outcome: 'approved' | 'rejected'
  rule: string
  approve: number
  reject: number
  abstain: number
  approve_share: number
  decided_by: 'vote' | 'human'
  summary: string
  note?: string
}

export interface TableSummary {
  id: string
  title: string
  goal: string
  state: TableState
  strategy: string
  vote_rule: string
  round: number
  max_rounds: number
  agents: string[]
  entries: number
  tokens: number
  created_ms: number
  outcome: string | null
  awaiting: string | null
  error: string | null
}

export interface Table extends Omit<TableSummary, 'agents' | 'entries'> {
  agents: { name: string; role: string; model?: string; tools: boolean; weight: number }[]
  /** The entries from the number asked for on. */
  entries: TableEntry[]
  entries_total: number
  running: boolean
  tokens: number
  prompt_tokens: number
  token_budget: number
  ended_by?: string
  verdict?: Verdict
  model?: string
}

export interface Presets {
  agents: { role: string; does: string }[]
  playbooks: { id: string; title: string; summary: string; strategy: string; vote_rule: string }[]
  strategies: { id: string; does: string }[]
  vote_rules: string[]
}

/** States in which `table.run` can start the table. */
export const RUNNABLE: TableState[] = ['created', 'paused', 'interrupted', 'failed']
export const FINAL: TableState[] = ['concluded', 'aborted']
