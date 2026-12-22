import { describe, expect, it } from 'vitest'
import {
  GENERAL, RUN_BOOLS, SLOTS, bars, blankProject, canApprove, canCancel, canRetry, explain, formOf, getPath, laneArgs,
  laneForm, lines, parseEnv, patchFor, projectArgs, readField, stateText, whole, type Project,
} from './agents'

describe('errors in plain words', () => {
  it('explains the codes of the operations', () => {
    const e: any = new Error('the orchestrator is off')
    e.code = 'orchestrator_off'
    expect(explain(e)).toContain('The orchestrator is off, so no task is accepted')
    expect(explain(e)).toContain('Settings')
  })
  it('finds the code in a message that came without one (the desktop app)', () => {
    expect(explain(new Error('no_lane: nothing allowed'))).toContain('No lane can take this task')
  })
  it('keeps an unknown message as it is', () => {
    expect(explain(new Error('the hub is not reachable'))).toBe('the hub is not reachable')
  })
})

describe('what a task allows', () => {
  it('approves only a task waiting for the owner', () => {
    expect(canApprove({ state: 'needs_owner' })).toBe(true)
    expect(canApprove({ state: 'running' })).toBe(false)
  })
  it('cancels what has not finished and retries what stopped', () => {
    expect(canCancel({ state: 'running' })).toBe(true)
    expect(canCancel({ state: 'succeeded' })).toBe(false)
    expect(canRetry({ state: 'failed' })).toBe(true)
    expect(canRetry({ state: 'running' })).toBe(false)
  })
  it('has words for every state', () => {
    expect(stateText('needs_owner')).toMatch(/approval/)
    expect(stateText('odd')).toBe('odd')
  })
})

describe('settings patches', () => {
  it('nests a path into a partial object', () => {
    expect(patchFor(['run', 'verify'], false)).toEqual({ run: { verify: false } })
    expect(patchFor(['enabled'], true)).toEqual({ enabled: true })
  })
  it('reads typed values and refuses bad ones', () => {
    const slot = SLOTS[0]
    expect(readField(slot, '3')).toBe(3)
    expect(readField(slot, '0')).toBeNull()
    expect(readField(slot, '1.5')).toBeNull()
    expect(readField(slot, '')).toBeNull()
    expect(readField(GENERAL.find((f) => f.path[0] === 'poll_ms')!, '10')).toBeNull()
    expect(readField(RUN_BOOLS[0], true)).toBe(true)
    expect(readField({ path: ['run', 'exclude'], label: '', help: '', kind: 'lines' }, 'a\n\n b ')).toEqual(['a', 'b'])
  })
  it('reads a path', () => {
    expect(getPath({ slots: { global: 4 } }, ['slots', 'global'])).toBe(4)
    expect(getPath({}, ['slots', 'global'])).toBeUndefined()
  })
})

describe('projects', () => {
  const project: Project = {
    id: 'p', data_class: 'confidential', profile: 'trusted', internet: null, internet_domains: ['docs.rs'], allow_paid: false,
    allowed_providers: ['a'], allowed_lanes: ['l'], may_write: true, open_pr: false,
    effective: { profile: 'trusted', internet: 'none', allow_paid: false },
    agent: { repo: '/r', remote: null, forge_repo: null, base_branch: 'dev', base_commit: null, scope: ['src/'] },
  }
  it('sends a blank choice as null (the hub default) and every field', () => {
    const a = projectArgs(formOf(project))
    expect(a).toMatchObject({ id: 'p', profile: 'trusted', internet: null, allow_paid: false, internet_domains: ['docs.rs'], scope: ['src/'], remote: null, base_branch: 'dev' })
  })
  it('a new project starts with the hub defaults and no providers or lanes', () => {
    const a = projectArgs({ ...blankProject(), id: ' x ' })
    expect(a).toMatchObject({ id: 'x', profile: null, internet: null, allow_paid: null, allowed_providers: [], allowed_lanes: [], may_write: false, base_branch: 'main' })
  })
})

describe('lanes', () => {
  it('round trips a lane and splits the environment lines', () => {
    const lane = { id: 'l', enabled: false, binary: 'tool', args: ['--m', '{model}'], base_url_env: null, token_env: 'KEY', env: { A: '1=2' }, brief_on_stdin: true, provider: null, model: 'm' }
    expect(laneArgs(laneForm(lane))).toEqual(lane)
    expect(parseEnv('A=1\nbad\n=x')).toEqual({ env: { A: '1' }, bad: ['bad', '=x'] })
  })
})

describe('usage chart', () => {
  const t = (cost: number, i = 0) => ({ calls: 1, input_tokens: i, output_tokens: 0, reasoning_tokens: 0, cost_usd: cost, unknown_cost_calls: 0 })
  it('scales to the biggest spender and sorts', () => {
    const b = bars({ a: t(1), b: t(4), c: t(2) })
    expect(b.map((x) => [x.name, x.pct])).toEqual([['b', 100], ['c', 50], ['a', 25]])
  })
  it('falls back to tokens when nothing costs money', () => {
    expect(bars({ a: t(0, 10), b: t(0, 5) }).map((x) => x.pct)).toEqual([100, 50])
    expect(bars(undefined)).toEqual([])
  })
  it('lines and whole', () => {
    expect(lines(' a \n\nb')).toEqual(['a', 'b'])
    expect(whole('4')).toBe(4)
    expect(whole('x')).toBeNull()
  })
})
