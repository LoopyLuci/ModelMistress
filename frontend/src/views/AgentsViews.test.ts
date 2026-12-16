import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount, RouterLinkStub, type VueWrapper } from '@vue/test-utils'

vi.mock('@/transport', async (orig) => ({ ...(await orig<typeof import('@/transport')>()), call: vi.fn() }))
vi.mock('vue-router', async (orig) => ({ ...(await orig<typeof import('vue-router')>()), useRoute: () => ({ path: '/agents' }) }))

import { call } from '@/transport'
import AgentsTasksView from './AgentsTasksView.vue'
import AgentsProjectsView from './AgentsProjectsView.vue'
import AgentsLanesView from './AgentsLanesView.vue'
import AgentsPolicyView from './AgentsPolicyView.vue'
import AgentsSettingsView from './AgentsSettingsView.vue'

const mounting = { global: { stubs: { RouterLink: RouterLinkStub } } }
const sent = (op: string) => vi.mocked(call).mock.calls.filter((c) => c[0] === op).map((c) => c[1] as any)
const err = (code: string, message: string) => Object.assign(new Error(message), { code })

let hub: Record<string, any>
let fail: Record<string, Error>

const settings = () => ({
  enabled: false, paused: false, slots: { global: 4, per_lane: 2, per_project: 2, per_provider: 2, lanes: { x: 1 }, projects: {}, providers: {} },
  watchdog_secs: 300, lease_secs: 60, backoff_secs: 30, backoff_max_secs: 1800, quota_wait_secs: 3600, poll_ms: 2000, default_mode: 'work',
  token_max_requests: 500, token_max_tokens: 2000000, sandbox: { backend: 'auto', wsl_base: null, wsl_root: null },
  run: { scope_check: true, verify: true, bundle: true, audit_readonly_files: true, probe_cache: true, probe_cache_secs: 600, memory_mib: 4096, max_processes: 256, cpu_percent: 100, verify_timeout_secs: 900, max_report_bytes: 262144, max_log_bytes: 65536, shell: ['/bin/sh', '-c'], exclude: [] },
  publish: { enabled: false, scope_check: true, secret_scan: true, flag_check: true, open_pr: true, draft: true, max_bundle_bytes: 1, max_file_bytes: 1, max_total_bytes: 1, max_files: 1, max_commits: 1, author_name: 'mm-agent', author_email: 'a@b' },
  lanes: [],
})
const maps = ['lanes', 'projects', 'providers']
const merge = (a: any, b: any): any => {
  const o = { ...a }
  for (const k of Object.keys(b)) o[k] = b[k] && typeof b[k] === 'object' && !Array.isArray(b[k]) && !maps.includes(k) ? merge(a[k] || {}, b[k]) : b[k]
  return o
}
const usage = (cost: number, unknown: number) => ({ calls: 2, input_tokens: 20, output_tokens: 4, reasoning_tokens: 0, cost_usd: cost, unknown_cost_calls: unknown })

beforeEach(() => {
  fail = {}
  hub = {
    settings: settings(),
    status: { enabled: true, running: true, paused: false, publishing: false, sandbox: 'auto', lanes_enabled: 1, tasks: { needs_owner: 1, queued: 1 } },
    tasks: [
      { id: 't1', project: 'repo', state: 'needs_owner', attempts: 1, max_attempts: 3, lane: 'l', provider: 'p', reason: null, brief: 'touch ci' },
      { id: 't2', project: 'repo', state: 'running', attempts: 0, max_attempts: 3, lane: 'l', provider: 'p', reason: null, brief: 'work' },
    ],
    lanes: [{ id: 'l', enabled: true, binary: 'tool', args: [], base_url_env: null, token_env: null, env: {}, brief_on_stdin: true, provider: 'p', model: 'm' }],
    project: { id: 'repo', data_class: 'working', profile: null, internet: null, internet_domains: [], allow_paid: null, allowed_providers: [], allowed_lanes: [], may_write: false, open_pr: false, effective: { profile: 'local_only', internet: 'none', allow_paid: false }, agent: { repo: null, remote: null, forge_repo: null, base_branch: 'main', base_commit: null, scope: [] } },
    defaults: { profile: 'local_only', internet: 'none', allow_paid: false, tokenless_during_runs: false },
    spend: { record_usage: true, limits_enabled: true, refuse_unpriced: false, per_day: null, projects: {}, providers: {} },
    prices: { prices: { 'p/m': { input_per_mtok: 1, output_per_mtok: 2, reasoning_per_mtok: null } } },
  }
  vi.mocked(call).mockReset()
  vi.mocked(call).mockImplementation(async (op: string, args: any = {}) => {
    if (fail[op]) throw fail[op]
    switch (op) {
      case 'agents.status': return hub.status
      case 'agents.settings.get': return hub.settings
      case 'agents.settings.set': hub.settings = merge(hub.settings, args); return hub.settings
      case 'agents.sandbox.get': return { sandbox: hub.settings.sandbox, backends: ['wsl', 'linux', 'appcontainer'], offered_here: ['appcontainer'] }
      case 'agents.sandbox.set': hub.settings.sandbox = { ...hub.settings.sandbox, ...args }; return hub.settings.sandbox
      case 'agents.sandbox.probe': return { usable: true, backends: [{ backend: 'appcontainer', carries_model_route: true, passed: true, read_outside_blocked: true, write_outside_blocked: true, connect_elsewhere_blocked: true, detail: '' }], note: '' }
      case 'agents.lane.list': return { lanes: hub.lanes }
      case 'agents.lane.set': {
        const i = hub.lanes.findIndex((l: any) => l.id === args.id)
        const l = { ...(hub.lanes[i] || {}), ...args }
        if (i < 0) hub.lanes.push(l)
        else hub.lanes[i] = l
        return l
      }
      case 'agents.lane.remove': hub.lanes = hub.lanes.filter((l: any) => l.id !== args.id); return { removed: args.id }
      case 'task.list': return { tasks: args.state ? hub.tasks.filter((t: any) => t.state === args.state) : hub.tasks }
      case 'task.get': {
        const t = hub.tasks.find((x: any) => x.id === args.id)
        return { task: { task: { project: t.project, brief: t.brief, max_attempts: 3 }, state: t.state, attempts: t.attempts, lane: t.lane, provider: t.provider, reason: t.reason, report: 'all good' }, result: { changed: ['a'] } }
      }
      case 'task.bundle': return { id: args.id, state: 'needs_owner', bundle: { present: true, bytes: 2048, path: 'x' }, changed: ['src/a.rs', '.github/ci.yml'], out_of_scope: [], flagged: ['.github/ci.yml'], approved: false, published: null, not_published_because: 'flagged paths wait for the owner' }
      case 'task.approve': hub.tasks[0].state = 'succeeded'; return { id: args.id, approved: ['.github/ci.yml'] }
      case 'task.cancel': return { id: args.id, state: 'cancelled' }
      case 'task.retry': return { id: args.id, state: 'queued' }
      case 'task.pause': hub.status.paused = true; return { paused: true }
      case 'task.resume': hub.status.paused = false; return { paused: false }
      case 'task.submit': return { id: 'new1', state: 'queued' }
      case 'project.list': return { projects: [hub.project] }
      case 'project.set': hub.project = { ...hub.project, id: args.id, profile: args.profile, allow_paid: args.allow_paid, internet: args.internet, internet_domains: args.internet_domains, agent: { ...hub.project.agent, scope: args.scope } }; return hub.project
      case 'provider.policy.defaults.get': return hub.defaults
      case 'provider.policy.defaults.set': hub.defaults = { ...hub.defaults, ...args }; return hub.defaults
      case 'provider.policy.limits.get': return hub.spend
      case 'provider.policy.limits.set': hub.spend = { ...hub.spend, ...args }; return hub.spend
      case 'provider.policy.prices.get': return hub.prices
      case 'provider.policy.prices.set': {
        const p = { ...hub.prices.prices }
        if (args.price === null) delete p[args.key]
        else p[args.key] = { reasoning_per_mtok: null, ...args.price }
        hub.prices = { prices: p }
        return hub.prices
      }
      case 'provider.policy.set': return { enabled: args.enabled ?? false, free: false, locality: 'third_party', policy: {} }
      case 'provider.policy.usage': return args.group_by ? { totals: usage(0.5, 1), groups: { alpha: usage(0.5, 0), beta: usage(0, 1) } } : { totals: usage(0, 0), records: [] }
      case 'provider.list': return { providers: [{ id: 'p', name: 'Provider P' }] }
      default: throw new Error(`no operation ${op}`)
    }
  })
})

let wrapper: VueWrapper | undefined
afterEach(() => {
  wrapper?.unmount()
  wrapper = undefined
})
async function open(c: any) {
  wrapper = mount(c, mounting)
  await flushPromises()
  return wrapper
}
const button = (w: VueWrapper, text: string) => w.findAll('button').find((b) => b.text() === text)!
const box = (w: VueWrapper, label: string) => w.find(`[aria-label="${label}"]`)
const form = (w: VueWrapper, inner: string) => w.findAll('form').find((f) => f.find(`[aria-label="${inner}"]`).exists() || f.text().includes(inner))!

describe('Tasks', () => {
  it('lists tasks and filters by state', async () => {
    const w = await open(AgentsTasksView)
    expect(w.findAll('tbody tr')).toHaveLength(2)
    await w.find('select[aria-label="State"]').setValue('running')
    expect(sent('task.list')[sent('task.list').length - 1]).toEqual({ state: 'running' })
    expect(w.findAll('tbody tr')).toHaveLength(1)
  })
  it('opens a task, shows its bundle and approves it', async () => {
    const w = await open(AgentsTasksView)
    await w.findAll('tbody button')[0].trigger('click')
    await flushPromises()
    expect(w.text()).toContain('bundle kept, 2.0 KB')
    expect(w.text()).toContain('.github/ci.yml')
    expect(w.text()).toContain('all good')
    await button(w, 'Approve flagged paths').trigger('click')
    await flushPromises()
    expect(sent('task.approve')).toEqual([{ id: 't1' }])
    expect(w.text()).toContain('Approved')
  })
  it('does not offer approve for a task that is not waiting for the owner', async () => {
    const w = await open(AgentsTasksView)
    await w.findAll('tbody button')[1].trigger('click')
    await flushPromises()
    expect((button(w, 'Approve flagged paths').element as HTMLButtonElement).disabled).toBe(true)
    expect((button(w, 'Cancel task').element as HTMLButtonElement).disabled).toBe(false)
  })
  it('cancels, pauses and resumes', async () => {
    const w = await open(AgentsTasksView)
    await w.findAll('tbody button')[1].trigger('click')
    await flushPromises()
    await button(w, 'Cancel task').trigger('click')
    await flushPromises()
    expect(sent('task.cancel')).toEqual([{ id: 't2' }])
    await button(w, 'Pause queue').trigger('click')
    await flushPromises()
    expect(sent('task.pause')).toHaveLength(1)
    await button(w, 'Resume queue').trigger('click')
    await flushPromises()
    expect(sent('task.resume')).toHaveLength(1)
  })
  it('retries a stopped task', async () => {
    hub.tasks[1].state = 'failed'
    const w = await open(AgentsTasksView)
    await w.findAll('tbody button')[1].trigger('click')
    await flushPromises()
    await button(w, 'Retry').trigger('click')
    await flushPromises()
    expect(sent('task.retry')).toEqual([{ id: 't2' }])
  })
  it('shows the plain explanation when the orchestrator is off', async () => {
    fail['task.submit'] = err('orchestrator_off', 'the orchestrator is off')
    const w = await open(AgentsTasksView)
    await w.find('input[aria-label="New task project"]').setValue('repo')
    await w.find('textarea[aria-label="New task brief"]').setValue('do it')
    await w.find('form[aria-label="New task"]').trigger('submit')
    await flushPromises()
    expect(w.find('[role="alert"]').text()).toContain('The orchestrator is off, so no task is accepted')
  })
  it('queues a task with its checks', async () => {
    const w = await open(AgentsTasksView)
    await w.find('input[aria-label="New task project"]').setValue('repo')
    await w.find('textarea[aria-label="New task brief"]').setValue('do it')
    await w.find('textarea[aria-label="New task checks"]').setValue('cargo test\n\nnpm test')
    await w.find('form[aria-label="New task"]').trigger('submit')
    await flushPromises()
    expect(sent('task.submit')).toEqual([{ project: 'repo', brief: 'do it', verify: ['cargo test', 'npm test'] }])
    expect(w.text()).toContain('new1')
  })
  it('says in the bar that the orchestrator is off', async () => {
    hub.status.enabled = false
    const w = await open(AgentsTasksView)
    expect(w.text()).toContain('The orchestrator is off')
  })
})

describe('Projects', () => {
  it('saves the privacy profile, internet level, paid switch and scope', async () => {
    const w = await open(AgentsProjectsView)
    await w.findAll('button').find((b) => b.text() === 'repo')!.trigger('click')
    await w.find('input[aria-label="Profile: Trusted"]').setValue(true)
    await w.find('select[aria-label="Internet level"]').setValue('allowlist')
    await w.find('textarea[aria-label="Allowed sites"]').setValue('docs.rs')
    await w.find('select[aria-label="Allow paid models"]').setValue('yes')
    await w.find('textarea[aria-label="Scope"]').setValue('src/\ndocs/')
    await w.find('form[aria-label="Project repo"]').trigger('submit')
    await flushPromises()
    expect(sent('project.set')[0]).toMatchObject({ id: 'repo', profile: 'trusted', internet: 'allowlist', internet_domains: ['docs.rs'], allow_paid: true, scope: ['src/', 'docs/'] })
  })
  it('sends the hub default as null', async () => {
    const w = await open(AgentsProjectsView)
    await w.find('input[aria-label="Project id"]').setValue('new')
    await w.find('form[aria-label="New project"]').trigger('submit')
    await flushPromises()
    expect(sent('project.set')[0]).toMatchObject({ id: 'new', profile: null, internet: null, allow_paid: null })
  })
  it('shows a refusal', async () => {
    fail['project.set'] = err('invalid', 'profile: bad')
    const w = await open(AgentsProjectsView)
    await w.find('input[aria-label="Project id"]').setValue('new')
    await w.find('form[aria-label="New project"]').trigger('submit')
    await flushPromises()
    expect(w.find('[role="alert"]').text()).toContain('Nothing was changed')
  })
})

describe('Lanes', () => {
  it('switches a lane off and adds a new one that starts off', async () => {
    const w = await open(AgentsLanesView)
    await w.find('input[aria-label="Lane l on"]').setValue(false)
    await flushPromises()
    expect(sent('agents.lane.set')[0]).toEqual({ id: 'l', enabled: false })
    await w.find('input[aria-label="Lane id"]').setValue('n')
    await w.find('input[aria-label="Program"]').setValue('prog')
    await w.find('textarea[aria-label="Environment"]').setValue('A=1')
    await w.find('form[aria-label="New lane"]').trigger('submit')
    await flushPromises()
    expect(sent('agents.lane.set')[1]).toMatchObject({ id: 'n', enabled: false, binary: 'prog', env: { A: '1' } })
  })
  it('blocks a bad environment line', async () => {
    const w = await open(AgentsLanesView)
    await w.find('textarea[aria-label="Environment"]').setValue('oops')
    expect(w.text()).toContain('need NAME=value')
  })
})

describe('Provider policy and spend', () => {
  it('changes a default at once', async () => {
    const w = await open(AgentsPolicyView)
    await w.find('select[aria-label="Default profile"]').setValue('trusted')
    await flushPromises()
    expect(sent('provider.policy.defaults.set')).toEqual([{ profile: 'trusted' }])
    await w.find('input[aria-label="Default allow paid"]').setValue(true)
    await flushPromises()
    expect(sent('provider.policy.defaults.set')[1]).toEqual({ allow_paid: true })
  })
  it('sets spend caps and prices and removes a price', async () => {
    const w = await open(AgentsPolicyView)
    await w.find('input[aria-label="Daily cap"]').setValue('5')
    await form(w, 'Save daily cap').trigger('submit')
    await flushPromises()
    expect(sent('provider.policy.limits.set')[0]).toEqual({ per_day: 5 })
    await w.find('input[aria-label="Limits on"]').setValue(false)
    await flushPromises()
    expect(sent('provider.policy.limits.set')[1]).toEqual({ limits_enabled: false })
    await w.find('input[aria-label="Price model"]').setValue('p/n')
    await w.find('input[aria-label="Price input"]').setValue('3')
    await w.find('input[aria-label="Price output"]').setValue('4')
    await form(w, 'Save price').trigger('submit')
    await flushPromises()
    expect(sent('provider.policy.prices.set')[0]).toEqual({ key: 'p/n', price: { input_per_mtok: 3, output_per_mtok: 4 } })
    await w.find('button[aria-label="Remove price of p/m"]').trigger('click')
    await flushPromises()
    expect(sent('provider.policy.prices.set')[1]).toEqual({ key: 'p/m', price: null })
  })
  it('sends only the provider fields that were changed', async () => {
    const w = await open(AgentsPolicyView)
    await w.find('select[aria-label="Provider"]').setValue('p')
    await w.find('select[aria-label="Provider enabled"]').setValue('yes')
    await w.find('select[aria-label="Provider data class"]').setValue('none')
    await form(w, 'Save provider policy').trigger('submit')
    await flushPromises()
    expect(sent('provider.policy.set')).toEqual([{ id: 'p', enabled: true, max_data_class: null }])
  })
  it('shows usage as a chart and a table with unknown costs apart', async () => {
    const w = await open(AgentsPolicyView)
    expect(sent('provider.policy.usage')[0]).toMatchObject({ group_by: 'provider' })
    expect(w.findAll('.bar-row')).toHaveLength(2)
    expect(w.find('table[aria-label="Usage table"]').text()).toContain('alpha')
    expect(w.text()).toContain('1 calls with unknown cost')
  })
})

describe('Settings', () => {
  it('has the master switch and the publishing switch off by default', async () => {
    const w = await open(AgentsSettingsView)
    expect((box(w, 'Orchestrator on').element as HTMLInputElement).checked).toBe(false)
    expect((box(w, 'Publishing on').element as HTMLInputElement).checked).toBe(false)
  })
  it('turns the orchestrator on and sends only that', async () => {
    const w = await open(AgentsSettingsView)
    await box(w, 'Orchestrator on').setValue(true)
    await flushPromises()
    expect(sent('agents.settings.set')).toEqual([{ enabled: true }])
  })
  it('changes nested settings as partial objects', async () => {
    const w = await open(AgentsSettingsView)
    await box(w, "Run the task's checks after the agent ends").setValue(false)
    await flushPromises()
    await box(w, 'Publishing on').setValue(true)
    await flushPromises()
    expect(sent('agents.settings.set')).toEqual([{ run: { verify: false } }, { publish: { enabled: true } }])
  })
  it('turns the watchdog off with null and keeps a bad number out', async () => {
    const w = await open(AgentsSettingsView)
    await box(w, 'Watchdog on').setValue(false)
    await flushPromises()
    expect(sent('agents.settings.set')[0]).toEqual({ watchdog_secs: null })
    const n = box(w, 'Tasks at once, in all')
    await n.setValue('0')
    await flushPromises()
    expect(sent('agents.settings.set')).toHaveLength(1)
    expect(w.find('[role="alert"]').text()).toContain('whole number')
    await n.setValue('6')
    await flushPromises()
    expect(sent('agents.settings.set')[1]).toEqual({ slots: { global: 6 } })
  })
  it('adds and removes a named slot override', async () => {
    const w = await open(AgentsSettingsView)
    await w.find('input[aria-label="New projects slot name"]').setValue('repo')
    await w.find('input[aria-label="New projects slot number"]').setValue('2')
    await form(w, 'New projects slot name').trigger('submit')
    await flushPromises()
    expect(sent('agents.settings.set')[0]).toEqual({ slots: { projects: { repo: 2 } } })
    await button(w, 'Remove').trigger('click')
    await flushPromises()
    expect(sent('agents.settings.set')[1]).toEqual({ slots: { lanes: {} } })
  })
  it('chooses the sandbox backend and tests it', async () => {
    const w = await open(AgentsSettingsView)
    await box(w, 'Sandbox backend').setValue('wsl')
    await flushPromises()
    expect(sent('agents.sandbox.set')).toEqual([{ backend: 'wsl' }])
    await button(w, 'Test the sandbox').trigger('click')
    await flushPromises()
    expect(w.find('[aria-label="Sandbox test"]').text()).toContain('a backend passed')
  })
  it('shows a refusal and reloads what the hub holds', async () => {
    fail['agents.settings.set'] = err('invalid', 'poll_ms must be at least 20')
    const w = await open(AgentsSettingsView)
    await box(w, 'Orchestrator on').setValue(true)
    await flushPromises()
    expect(w.find('[role="alert"]').text()).toContain('Nothing was changed')
    expect((box(w, 'Orchestrator on').element as HTMLInputElement).checked).toBe(false)
  })
})
