// Typed access to the orchestrator's operations (agents.*, task.*, project.*, provider.policy.*; docs/agents.md) and the
// plain-language text the Agents screens use. The operations are the owner's: they answer on this machine only.
// (screens call the hub with call() from '@/transport')

export type TaskState =
  | 'queued' | 'blocked' | 'leased' | 'running' | 'verifying' | 'publishing'
  | 'succeeded' | 'failed' | 'cancelled' | 'needs_owner'

export const TASK_STATES: TaskState[] = [
  'queued', 'blocked', 'leased', 'running', 'verifying', 'publishing', 'succeeded', 'failed', 'cancelled', 'needs_owner',
]

export const STATE_TEXT: Record<TaskState, string> = {
  queued: 'waiting for a free slot',
  blocked: 'waiting for tasks it depends on',
  leased: 'taken by the queue',
  running: 'the agent is working',
  verifying: 'checking the result',
  publishing: 'publishing the result',
  succeeded: 'done',
  failed: 'failed',
  cancelled: 'cancelled',
  needs_owner: 'waiting for your approval',
}

export interface AgentsStatus {
  enabled: boolean; running: boolean; paused: boolean; publishing: boolean; sandbox: string
  lanes_enabled: number; tasks: Record<string, number>
}

export interface TaskRow {
  id: string; project: string; state: TaskState; attempts: number; max_attempts: number
  lane: string | null; provider: string | null; reason: string | null; brief: string
}

export interface Bundle {
  id: string; state: TaskState
  bundle: { present: boolean; bytes: number | null; path: string | null }
  changed: string[]; out_of_scope: string[]; flagged: string[]; approved: boolean
  published: unknown; not_published_because: string | null
}

export interface RunSettings {
  scope_check: boolean; verify: boolean; bundle: boolean; audit_readonly_files: boolean
  probe_cache: boolean; probe_cache_secs: number; memory_mib: number; max_processes: number; cpu_percent: number
  verify_timeout_secs: number; max_report_bytes: number; max_log_bytes: number; shell: string[]; exclude: string[]
}
export interface PublishSettings {
  enabled: boolean; scope_check: boolean; secret_scan: boolean; flag_check: boolean; open_pr: boolean; draft: boolean
  max_bundle_bytes: number; max_file_bytes: number; max_total_bytes: number; max_files: number; max_commits: number
  author_name: string; author_email: string
}
export interface Slots {
  global: number; per_lane: number; per_project: number; per_provider: number
  lanes: Record<string, number>; projects: Record<string, number>; providers: Record<string, number>
}
export type Mode = 'work' | 'audit' | 'safe'
export interface Lane {
  id: string; enabled: boolean; binary: string; args: string[]; base_url_env: string | null; token_env: string | null
  env: Record<string, string>; brief_on_stdin: boolean; provider: string | null; model: string | null
}
export interface AgentsSettings {
  enabled: boolean; paused: boolean; slots: Slots; watchdog_secs: number | null; lease_secs: number
  backoff_secs: number; backoff_max_secs: number; quota_wait_secs: number; poll_ms: number; default_mode: Mode
  token_max_requests: number; token_max_tokens: number
  sandbox: { backend: string; wsl_base: string | null; wsl_root: string | null }
  run: RunSettings; publish: PublishSettings; lanes: Lane[]
}

export type Profile = 'local_only' | 'trusted' | 'open'
export type Internet = 'none' | 'allowlist' | 'read_only_fetch' | 'open'
export type DataClass = 'public' | 'working' | 'confidential' | 'personal'
export interface AgentRecord {
  repo: string | null; remote: string | null; forge_repo: string | null; base_branch: string; base_commit: string | null; scope: string[]
}
export interface Project {
  id: string; data_class: DataClass; profile: Profile | null; internet: Internet | null; internet_domains: string[]
  allow_paid: boolean | null; allowed_providers: string[]; allowed_lanes: string[]; may_write: boolean; open_pr: boolean
  effective: { profile: Profile; internet: Internet; allow_paid: boolean }
  agent: AgentRecord
}

export interface Defaults { profile: Profile; internet: Internet; allow_paid: boolean; tokenless_during_runs: boolean }
export interface Spend {
  record_usage: boolean; limits_enabled: boolean; refuse_unpriced: boolean; per_day: number | null
  projects: Record<string, number>; providers: Record<string, number>
}
export interface Price { input_per_mtok: number; output_per_mtok: number; reasoning_per_mtok: number | null }
export interface Totals {
  calls: number; input_tokens: number; output_tokens: number; reasoning_tokens: number; cost_usd: number; unknown_cost_calls: number
}
export interface Usage { totals: Totals; groups?: Record<string, Totals>; records?: Record<string, any>[] }

export interface SandboxState {
  sandbox: { backend: string; wsl_base: string | null; wsl_root: string | null }
  backends: string[]; offered_here: string[]
}
export interface ProbeReport {
  backend: string; carries_model_route: boolean; passed: boolean; read_outside_blocked: boolean
  write_outside_blocked: boolean; connect_elsewhere_blocked: boolean; detail: string
}
export interface Probe { usable: boolean; backends: ProbeReport[]; note: string }

// ---- plain words ---------------------------------------------------------------------------------------------

export const PROFILES: { id: Profile; label: string; what: string }[] = [
  { id: 'local_only', label: 'Local only', what: 'Only models on your own machines see this project. Nothing leaves your devices.' },
  { id: 'trusted', label: 'Trusted', what: 'Also providers you marked as keeping nothing and not training on it.' },
  { id: 'open', label: 'Open', what: 'Any provider you switched on. Meant for public data only.' },
]
export const INTERNET: { id: Internet; label: string; what: string }[] = [
  { id: 'none', label: 'No internet', what: 'The agent cannot reach anything but its model.' },
  { id: 'allowlist', label: 'Listed sites only', what: 'Only the sites you list below.' },
  { id: 'read_only_fetch', label: 'Read-only fetch', what: 'The agent may read web pages, nothing else.' },
  { id: 'open', label: 'Open', what: 'Anything on the internet.' },
]
export const DATA_CLASSES: { id: DataClass; label: string }[] = [
  { id: 'public', label: 'Public' },
  { id: 'working', label: 'Working files' },
  { id: 'confidential', label: 'Confidential' },
  { id: 'personal', label: 'Personal' },
]
export const MODES: { id: Mode; label: string; what: string }[] = [
  { id: 'work', label: 'Work', what: 'The agent may change files in its copy; the change is kept as a bundle.' },
  { id: 'audit', label: 'Audit', what: 'Read only: the agent looks and reports. Any change is refused.' },
  { id: 'safe', label: 'Safe', what: 'The most careful mode: smaller steps, the checks run before anything is kept.' },
]
export const BACKENDS: { id: string; label: string; what: string }[] = [
  { id: 'auto', label: 'Automatic', what: 'The first confinement this machine can prove works.' },
  { id: 'wsl', label: 'Windows Subsystem for Linux', what: 'A throw-away Linux distro per attempt.' },
  { id: 'linux', label: 'Linux sandbox', what: 'Namespaces on a Linux machine (needs the mm-agent program next to the hub).' },
  { id: 'appcontainer', label: 'Windows app container', what: 'A locked-down Windows process with no network but the model route.' },
]

const ERRORS: Record<string, string> = {
  orchestrator_off: 'The orchestrator is off, so no task is accepted. Turn it on in Agents, Settings.',
  no_lane: 'No lane can take this task: none is switched on that the project allows, with a provider that may see this data. Check the project, the lane and the provider policy.',
  nothing_to_approve: 'There is nothing to approve: this task has no flagged paths waiting for you.',
  refused: 'The queue refused this change. Its state may have moved on; reload and try again.',
  not_found: 'That item no longer exists.',
  invalid: 'A value is not allowed. Nothing was changed.',
  forbidden: 'The hub refused this. These controls work from this machine with the owner token only.',
  owner_token_local_only: 'The hub accepts the owner token from the machine it runs on only.',
}

/** The words for an error from an operation: the code's plain explanation plus the hub's own message. */
export function explain(e: unknown): string {
  const err = e as { code?: string; message?: string }
  const message = err?.message ?? String(e)
  let code = err?.code && ERRORS[err.code] ? err.code : ''
  if (!code) code = Object.keys(ERRORS).find((k) => message.includes(k)) || ''
  if (!code) return message
  const plain = ERRORS[code]
  return message && !message.includes(plain) && message !== code ? `${plain} (${message})` : plain
}

export const stateText = (s: string): string => STATE_TEXT[s as TaskState] ?? s

/** Tasks can be approved only when they wait for the owner. */
export const canApprove = (t: { state: string }) => t.state === 'needs_owner'
/** A task that has not finished can be cancelled. */
export const canCancel = (t: { state: string }) => !['succeeded', 'failed', 'cancelled'].includes(t.state)
/** Waiting or stopped tasks can be queued again. */
export const canRetry = (t: { state: string }) => ['failed', 'cancelled', 'blocked', 'needs_owner'].includes(t.state)

export function bytes(n: number | null | undefined): string {
  if (n == null) return '-'
  if (n < 1024) return `${n} B`
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`
  return `${(n / 1024 / 1024).toFixed(1)} MB`
}
export const dollars = (n: number | null | undefined): string => (n == null ? '-' : `$${n.toFixed(n < 1 ? 4 : 2)}`)

/** Lines of a text box as a list: blank lines and surrounding spaces are dropped. */
export const lines = (text: string): string[] => text.split(/\r?\n/).map((l) => l.trim()).filter(Boolean)

/** Cost and tokens for a chart: each group's share of the largest, as a percentage (0 to 100). */
export function bars(groups: Record<string, Totals> | undefined): { name: string; totals: Totals; pct: number }[] {
  const rows = Object.entries(groups || {}).map(([name, totals]) => ({ name, totals }))
  const max = Math.max(0, ...rows.map((r) => r.totals.cost_usd))
  const maxTokens = Math.max(0, ...rows.map((r) => r.totals.input_tokens + r.totals.output_tokens))
  return rows
    .map((r) => ({
      ...r,
      pct: max > 0 ? (r.totals.cost_usd / max) * 100 : maxTokens > 0 ? ((r.totals.input_tokens + r.totals.output_tokens) / maxTokens) * 100 : 0,
    }))
    .sort((a, b) => b.pct - a.pct || a.name.localeCompare(b.name))
}

/** A number box value to send: whole number of at least `min`, else null. */
export function whole(v: unknown, min = 1): number | null {
  const n = Number(v)
  return Number.isInteger(n) && n >= min ? n : null
}

/** What the project form holds: a blank choice means "use the hub's default" and is sent as null. */
export interface ProjectForm {
  id: string; data_class: DataClass; profile: string; internet: string; domains: string; allow_paid: string
  providers: string; lanes: string; may_write: boolean; open_pr: boolean
  repo: string; remote: string; forge_repo: string; base_branch: string; base_commit: string; scope: string
}

export const blankProject = (): ProjectForm => ({
  id: '', data_class: 'working', profile: '', internet: '', domains: '', allow_paid: '', providers: '', lanes: '',
  may_write: false, open_pr: false, repo: '', remote: '', forge_repo: '', base_branch: 'main', base_commit: '', scope: '',
})

export function formOf(p: Project): ProjectForm {
  return {
    id: p.id, data_class: p.data_class, profile: p.profile ?? '', internet: p.internet ?? '',
    domains: p.internet_domains.join('\n'), allow_paid: p.allow_paid == null ? '' : p.allow_paid ? 'yes' : 'no',
    providers: p.allowed_providers.join('\n'), lanes: p.allowed_lanes.join('\n'), may_write: p.may_write, open_pr: p.open_pr,
    repo: p.agent.repo ?? '', remote: p.agent.remote ?? '', forge_repo: p.agent.forge_repo ?? '',
    base_branch: p.agent.base_branch, base_commit: p.agent.base_commit ?? '', scope: p.agent.scope.join('\n'),
  }
}

/** The arguments of project.set for a form. Every field is sent, so the hub's record ends up exactly as shown. */
export function projectArgs(f: ProjectForm): Record<string, unknown> {
  const orNull = (s: string) => (s.trim() ? s.trim() : null)
  return {
    id: f.id.trim(), data_class: f.data_class, profile: orNull(f.profile), internet: orNull(f.internet),
    internet_domains: lines(f.domains), allow_paid: f.allow_paid === '' ? null : f.allow_paid === 'yes',
    allowed_providers: lines(f.providers), allowed_lanes: lines(f.lanes), may_write: f.may_write, open_pr: f.open_pr,
    repo: orNull(f.repo), remote: orNull(f.remote), forge_repo: orNull(f.forge_repo),
    base_branch: f.base_branch.trim() || 'main', base_commit: orNull(f.base_commit), scope: lines(f.scope),
  }
}

export interface LaneForm {
  id: string; enabled: boolean; binary: string; args: string; base_url_env: string; token_env: string
  env: string; brief_on_stdin: boolean; provider: string; model: string
}
export const blankLane = (): LaneForm => ({
  id: '', enabled: false, binary: '', args: '', base_url_env: '', token_env: '', env: '', brief_on_stdin: true, provider: '', model: '',
})
export const laneForm = (l: Lane): LaneForm => ({
  id: l.id, enabled: l.enabled, binary: l.binary, args: l.args.join('\n'), base_url_env: l.base_url_env ?? '',
  token_env: l.token_env ?? '', env: Object.entries(l.env).map(([k, v]) => `${k}=${v}`).join('\n'),
  brief_on_stdin: l.brief_on_stdin, provider: l.provider ?? '', model: l.model ?? '',
})
/** `NAME=value` lines as an object; a line without `=` is an error the screen shows. */
export function parseEnv(text: string): { env: Record<string, string>; bad: string[] } {
  const env: Record<string, string> = {}
  const bad: string[] = []
  for (const l of lines(text)) {
    const i = l.indexOf('=')
    if (i < 1) bad.push(l)
    else env[l.slice(0, i).trim()] = l.slice(i + 1)
  }
  return { env, bad }
}
export function laneArgs(f: LaneForm): Record<string, unknown> {
  const orNull = (s: string) => (s.trim() ? s.trim() : null)
  return {
    id: f.id.trim(), enabled: f.enabled, binary: f.binary.trim(), args: f.args.split(/\r?\n/).filter((a) => a !== ''),
    base_url_env: orNull(f.base_url_env), token_env: orNull(f.token_env), env: parseEnv(f.env).env,
    brief_on_stdin: f.brief_on_stdin, provider: orNull(f.provider), model: orNull(f.model),
  }
}

// ---- settings: one table that drives the Settings screen ----------------------------------------------------

export type FieldKind = 'bool' | 'int' | 'text' | 'lines'
export interface Field { path: string[]; label: string; help: string; kind: FieldKind; min?: number }

export const GENERAL: Field[] = [
  { path: ['lease_secs'], label: 'How long a task is held for a running attempt (seconds)', help: 'If the hub stops, the task goes back in the queue after this long.', kind: 'int', min: 1 },
  { path: ['backoff_secs'], label: 'First wait before a retry (seconds)', help: 'Doubles after each failed attempt.', kind: 'int', min: 1 },
  { path: ['backoff_max_secs'], label: 'Longest wait before a retry (seconds)', help: 'The doubling stops here.', kind: 'int', min: 1 },
  { path: ['quota_wait_secs'], label: 'How long to wait when a provider is out of quota (seconds)', help: 'A task waits instead of failing.', kind: 'int', min: 1 },
  { path: ['poll_ms'], label: 'How often the queue looks for work (milliseconds)', help: 'At least 20.', kind: 'int', min: 20 },
  { path: ['token_max_requests'], label: 'Most calls one attempt may make', help: 'The run token stops working after this many calls.', kind: 'int', min: 1 },
  { path: ['token_max_tokens'], label: 'Most tokens one attempt may use', help: 'The run token stops working after this many tokens.', kind: 'int', min: 1 },
]
export const SLOTS: Field[] = [
  { path: ['slots', 'global'], label: 'Tasks at once, in all', help: 'The most tasks running together.', kind: 'int', min: 1 },
  { path: ['slots', 'per_lane'], label: 'Tasks at once per lane', help: 'Unless a lane has its own number below.', kind: 'int', min: 1 },
  { path: ['slots', 'per_project'], label: 'Tasks at once per project', help: 'Unless a project has its own number below.', kind: 'int', min: 1 },
  { path: ['slots', 'per_provider'], label: 'Tasks at once per provider', help: 'Unless a provider has its own number below.', kind: 'int', min: 1 },
]
export const RUN_BOOLS: Field[] = [
  { path: ['run', 'scope_check'], label: 'Refuse changes outside the task\'s scope', help: 'Also refuses any change in audit mode.', kind: 'bool' },
  { path: ['run', 'verify'], label: 'Run the task\'s checks after the agent ends', help: 'The checks run inside the sandbox.', kind: 'bool' },
  { path: ['run', 'bundle'], label: 'Keep the change as a bundle', help: 'Work mode only. Publishing needs a bundle.', kind: 'bool' },
  { path: ['run', 'audit_readonly_files'], label: 'Make files read-only during an audit', help: 'Extra protection on top of refusing changes.', kind: 'bool' },
  { path: ['run', 'probe_cache'], label: 'Remember that the sandbox passed its test', help: 'Off: the test runs before every attempt.', kind: 'bool' },
]
export const RUN_LIMITS: Field[] = [
  { path: ['run', 'probe_cache_secs'], label: 'How long a passed sandbox test is remembered (seconds)', help: '', kind: 'int', min: 1 },
  { path: ['run', 'memory_mib'], label: 'Memory an attempt may use (MiB)', help: '', kind: 'int', min: 1 },
  { path: ['run', 'max_processes'], label: 'Most processes an attempt may start', help: '', kind: 'int', min: 1 },
  { path: ['run', 'cpu_percent'], label: 'CPU an attempt may use (percent)', help: '100 is one full core.', kind: 'int', min: 1 },
  { path: ['run', 'verify_timeout_secs'], label: 'Longest a check may run (seconds)', help: '', kind: 'int', min: 1 },
  { path: ['run', 'max_report_bytes'], label: 'Largest report kept (bytes)', help: '', kind: 'int', min: 1 },
  { path: ['run', 'max_log_bytes'], label: 'Largest log kept (bytes)', help: '', kind: 'int', min: 1 },
  { path: ['run', 'shell'], label: 'Program that runs a check line, inside the sandbox (one word per line)', help: '', kind: 'lines' },
  { path: ['run', 'exclude'], label: 'Names left out of the workspace copy (one per line)', help: 'For example node_modules.', kind: 'lines' },
]
export const PUBLISH_BOOLS: Field[] = [
  { path: ['publish', 'scope_check'], label: 'Every changed path must be inside the scope', help: '', kind: 'bool' },
  { path: ['publish', 'secret_scan'], label: 'Scan added lines for credentials', help: 'A hit stops the push.', kind: 'bool' },
  { path: ['publish', 'flag_check'], label: 'Ask me before pushing CI, hook, agent-rule or script changes', help: 'The task waits for your approval.', kind: 'bool' },
  { path: ['publish', 'open_pr'], label: 'Open a pull request after the push', help: 'Off: the branch is pushed and nothing else happens.', kind: 'bool' },
  { path: ['publish', 'draft'], label: 'Make the pull request a draft', help: '', kind: 'bool' },
]
export const PUBLISH_LIMITS: Field[] = [
  { path: ['publish', 'max_bundle_bytes'], label: 'Largest bundle (bytes)', help: '', kind: 'int', min: 1 },
  { path: ['publish', 'max_file_bytes'], label: 'Largest file (bytes)', help: '', kind: 'int', min: 1 },
  { path: ['publish', 'max_total_bytes'], label: 'Largest total change (bytes)', help: '', kind: 'int', min: 1 },
  { path: ['publish', 'max_files'], label: 'Most files', help: '', kind: 'int', min: 1 },
  { path: ['publish', 'max_commits'], label: 'Most commits', help: '', kind: 'int', min: 1 },
  { path: ['publish', 'author_name'], label: 'Name on the commit', help: '', kind: 'text' },
  { path: ['publish', 'author_email'], label: 'Address on the commit', help: '', kind: 'text' },
]

export function getPath(obj: any, path: string[]): any {
  return path.reduce((o, k) => (o == null ? undefined : o[k]), obj)
}

/** The partial body of agents.settings.set that changes one setting: nested sections are partial objects. */
export function patchFor(path: string[], value: unknown): Record<string, unknown> {
  return path.reduceRight<unknown>((v, k) => ({ [k]: v }), value) as Record<string, unknown>
}

/** What a typed value becomes for a field; null when it is not allowed (the screen keeps the old value). */
export function readField(f: Field, raw: unknown): unknown | null {
  if (f.kind === 'bool') return raw === true
  if (f.kind === 'int') return whole(raw, f.min ?? 1)
  if (f.kind === 'lines') return typeof raw === 'string' ? raw.split(/\r?\n/).map((l) => l.trim()).filter(Boolean) : null
  return typeof raw === 'string' && raw.trim() ? raw.trim() : null
}
