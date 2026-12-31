import { describe, expect, it } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import SentinelTelemetry from './SentinelTelemetry.vue'
import { DEMO_EVENTS, matches, rollup, visibleRange, waterfall } from '@/sentinel/demo'

describe('telemetry helpers', () => {
  it('windows a long list and keeps the ends inside it', () => {
    const first = visibleRange(0, 480, 72, 500)
    expect(first.start).toBe(0)
    expect(first.end).toBeLessThan(40)
    const mid = visibleRange(72 * 100, 480, 72, 500)
    expect(mid.start).toBeGreaterThan(80)
    expect(mid.end).toBeLessThan(130)
    expect(visibleRange(0, 100, 20, 3).end).toBe(3)
  })

  it('filters, lays out a waterfall, and adds tokens only on model calls', () => {
    expect(matches(DEMO_EVENTS[0], { kind: 'hub', agent: '', status: '', q: '' })).toBe(true)
    expect(matches(DEMO_EVENTS[0], { kind: '', agent: 'misty', status: '', q: '' })).toBe(false)
    expect(matches(DEMO_EVENTS[4], { kind: '', agent: '', status: '', q: 'folder listing' })).toBe(true)
    const bars = waterfall(DEMO_EVENTS.filter((e) => e.trace_id === DEMO_EVENTS[0].trace_id))
    expect(bars.length).toBeGreaterThan(5)
    expect(bars.every((b) => b.width > 0 && b.left >= 0 && b.left <= 100)).toBe(true)
    const rows = rollup(DEMO_EVENTS)
    const chat = rows.find((r) => r.kind === 'gen_ai.chat')
    const tool = rows.find((r) => r.kind === 'gen_ai.tool')
    expect(chat?.prompt).toBe(180)
    expect(tool?.prompt).toBe(0)
  })
})

describe('the telemetry view', () => {
  it('shows the sample stream without calling the hub', async () => {
    const w = mount(SentinelTelemetry, { props: { demo: true } })
    await flushPromises()
    expect(w.text()).toContain('gen_ai.chat')
    expect(w.text()).toContain('misty-main')
    expect(w.text()).toContain('sample')
    await w.find('input[aria-label="telemetry search"]').setValue('thin')
    await w.find('form').trigger('submit')
    await flushPromises()
    expect(w.text()).toContain('fast->main')
    expect(w.text()).not.toContain('misty-main')
  })

  it('opens the trace waterfall and the round table from the sample', async () => {
    const w = mount(SentinelTelemetry, { props: { demo: true, panel: 'trace' } })
    await flushPromises()
    expect(w.findAll('.wf').length).toBeGreaterThan(3)
    const tabs = w.findAll('[role="tab"]')
    await tabs.find((b) => b.text() === 'Round table')!.trigger('click')
    expect(w.text()).toContain('Ship the telemetry store first.')
    expect(w.text()).toContain('approved')
    await tabs.find((b) => b.text() === 'Rollups')!.trigger('click')
    expect(w.text()).toContain('prompt tokens')
  })
})
