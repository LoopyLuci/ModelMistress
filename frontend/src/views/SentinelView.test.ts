import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount, type VueWrapper } from '@vue/test-utils'

vi.mock('@/transport', async (orig) => ({ ...(await orig<typeof import('@/transport')>()), call: vi.fn() }))

import { call } from '@/transport'
import SentinelView from './SentinelView.vue'

const rec = (o: any = {}) => ({ id: 1, ts_ms: 1000, actor: 'misty', kind: 'tool', subject: 'calc', status: 'ok', run: 'r1', detail: { ms: 3 }, ...o })

let failWith = ''
let status: any
const sent = (op: string) => vi.mocked(call).mock.calls.filter((c) => c[0] === op).map((c) => c[1] as any)

beforeEach(() => {
  failWith = ''
  status = { config: { url: '', token_set: false, token_source: 'none', auto: false, send_text: false }, total_sent: 0, total_refused: 0, last_ok_ms: 0, last_error: null }
  vi.mocked(call).mockReset()
  vi.mocked(call).mockImplementation(async (op: string, args: any) => {
    if (failWith) throw new Error(failWith)
    switch (op) {
      case 'sentinel.activity':
        return { total: 30, items: [rec(), rec({ id: 2, kind: 'guard.block', actor: 'guard', status: 'refused', subject: 'rm -rf ~', detail: { risks: ['x'] } })], summary: { by_kind: { tool: 20, 'guard.block': 10 }, by_status: {} } }
      case 'sentinel.activity.prune': return { deleted: 4 }
      case 'sentinel.check':
        return args.command.includes('rm')
          ? { level: 'block', risks: [{ level: 'block', rule: 'home-delete', detail: 'deletes the home folder' }], explain: '', workspace: '/work' }
          : { level: 'ok', risks: [], explain: '', workspace: '/work' }
      case 'sentinel.quarantine.list':
        return { items: [{ id: 'q1', original_path: '/work/a.txt', bytes: 12, sha256: 'abcdef0123456789'.repeat(4), ts_ms: 5, reason: 'fs_write overwrite' }] }
      case 'sentinel.quarantine.restore': return { id: args.id, restored_to: '/work/a.txt' }
      case 'sentinel.quarantine.purge': return { purged: 1 }
      case 'sentinel.bridge.status': return status
      case 'sentinel.config.set': status = { ...status, config: { ...status.config, url: args.url, auto: args.auto, send_text: args.send_text, token_set: !!args.token || status.config.token_set, token_source: 'stored' } }; return status.config
      case 'sentinel.bridge.test': return { accepted: 0 }
      case 'sentinel.bridge.push': return { sent: 3, traces: 2, tables: 1, skipped_already_sent: 5 }
      default: throw new Error(`no operation ${op}`)
    }
  })
})

let wrapper: VueWrapper | undefined
afterEach(() => {
  wrapper?.unmount()
  wrapper = undefined
})

async function open() {
  wrapper = mount(SentinelView)
  await flushPromises()
  return wrapper
}
const tab = (w: VueWrapper, label: string) => w.findAll('[role="tab"]').find((b) => b.text() === label)!
const button = (w: VueWrapper, text: string) => w.findAll('button').find((b) => b.text() === text)!

describe('activity', () => {
  it('shows the newest records and filters by what was typed or clicked', async () => {
    const w = await open()
    expect(sent('sentinel.activity')[0]).toEqual({ limit: 25, offset: 0 })
    expect(w.findAll('.rec')).toHaveLength(2)
    expect(w.text()).toContain('guard.block')
    expect(w.text()).toContain('1-25 of 30')
    await w.find('input[aria-label="kind"]').setValue(' guard ')
    await w.find('input[aria-label="search"]').setValue('rm')
    await w.find('form').trigger('submit')
    await flushPromises()
    expect(sent('sentinel.activity')[1]).toEqual({ limit: 25, offset: 0, kind: 'guard', q: 'rm' })
    await w.find('.chip').trigger('click')
    await flushPromises()
    expect(sent('sentinel.activity')[2].kind).toBe('tool')
  })

  it('pages through the records', async () => {
    const w = await open()
    expect(button(w, 'Newer').attributes('disabled')).toBeDefined()
    await button(w, 'Older').trigger('click')
    await flushPromises()
    expect(sent('sentinel.activity')[1].offset).toBe(25)
  })

  it('deletes old records and says how many', async () => {
    const w = await open()
    await w.find('input[aria-label="days"]').setValue('7')
    await button(w, 'Delete them').trigger('click')
    await flushPromises()
    expect(sent('sentinel.activity.prune')).toEqual([{ days: 7 }])
    expect(w.text()).toContain('4 record(s) deleted.')
  })

  it('says what went wrong', async () => {
    failWith = 'the activity log cannot be opened'
    const w = await open()
    expect(w.find('.error-box').text()).toContain('cannot be opened')
  })
})

describe('the command check', () => {
  it('judges a command and shows the rules that matched', async () => {
    const w = await open()
    await tab(w, 'Command check').trigger('click')
    expect(button(w, 'Check').attributes('disabled')).toBeDefined()
    await w.find('textarea[aria-label="command"]').setValue('rm -rf ~')
    await w.find('select[aria-label="shell"]').setValue('sh')
    await w.find('form').trigger('submit')
    await flushPromises()
    expect(sent('sentinel.check')).toEqual([{ command: 'rm -rf ~', shell: 'sh' }])
    const card = w.find('.v-block')
    expect(card.text()).toContain('Blocked')
    expect(card.text()).toContain('home-delete')
    await w.find('textarea[aria-label="command"]').setValue('ls')
    await w.find('form').trigger('submit')
    await flushPromises()
    expect(w.find('.v-ok').text()).toContain('Nothing found')
  })
})

describe('kept files', () => {
  it('lists them and restores, restores over, or deletes one', async () => {
    const w = await open()
    await tab(w, 'Kept files').trigger('click')
    await flushPromises()
    expect(w.find('.rec').text()).toContain('/work/a.txt')
    await button(w, 'Restore').trigger('click')
    await flushPromises()
    expect(sent('sentinel.quarantine.restore')).toEqual([{ id: 'q1', overwrite: false }])
    expect(w.text()).toContain('Restored to /work/a.txt.')
    await button(w, 'Restore over what is there').trigger('click')
    await flushPromises()
    expect(sent('sentinel.quarantine.restore')[1]).toEqual({ id: 'q1', overwrite: true })
    await button(w, 'Delete this copy').trigger('click')
    await flushPromises()
    expect(sent('sentinel.quarantine.purge')).toEqual([{ id: 'q1' }])
  })
})

describe('the AgentSentinel bridge', () => {
  it('saves the address and a token, and never sends an empty token', async () => {
    const w = await open()
    await tab(w, 'AgentSentinel').trigger('click')
    await flushPromises()
    expect(button(w, 'Test connection').attributes('disabled')).toBeDefined()
    await w.find('input[aria-label="daemon address"]').setValue(' http://127.0.0.1:8080 ')
    await w.find('form').trigger('submit')
    await flushPromises()
    expect(sent('sentinel.config.set')[0]).toEqual({ url: 'http://127.0.0.1:8080', auto: false, send_text: false })
    await w.find('input[aria-label="daemon token"]').setValue('s3cret')
    await w.find('form').trigger('submit')
    await flushPromises()
    expect(sent('sentinel.config.set')[1].token).toBe('s3cret')
    expect((w.find('input[aria-label="daemon token"]').element as HTMLInputElement).value).toBe('')
    expect(w.find('input[aria-label="daemon token"]').attributes('placeholder')).toContain('token set')
    expect(w.html()).not.toContain('s3cret')
  })

  it('tests the connection and sends what is new', async () => {
    status.config.url = 'http://127.0.0.1:8080'
    const w = await open()
    await tab(w, 'AgentSentinel').trigger('click')
    await flushPromises()
    await button(w, 'Test connection').trigger('click')
    await flushPromises()
    expect(sent('sentinel.bridge.test')).toHaveLength(1)
    await button(w, 'Send what is new now').trigger('click')
    await flushPromises()
    expect(w.text()).toContain('Sent 3 (2 traces, 1 tables), 5 already sent.')
  })

  it('shows what the daemon last said', async () => {
    status.last_error = 'the daemon refused 1 record(s): tr1: bad'
    status.total_sent = 8
    const w = await open()
    await tab(w, 'AgentSentinel').trigger('click')
    await flushPromises()
    expect(w.text()).toContain('8 records sent')
    expect(w.findAll('.error-box').some((e) => e.text().includes('tr1: bad'))).toBe(true)
  })
})
