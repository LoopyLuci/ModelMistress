import { afterEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount, type VueWrapper } from '@vue/test-utils'
import Dashboard from './Dashboard.vue'

const { routerExplain, routerSetRole } = vi.hoisted(() => ({
  routerExplain: vi.fn(async () => ({
    recommended_agent: 'brainy',
    chosen_role: 'deep',
    chosen_model: 'brainy-qwen35-4b',
    input_tokens: 18,
    signals: ['brainbuilder'],
    reason: 'training terms',
    fallback: { role: 'main', model: 'omni-v7', reason: 'deep is busy' },
  })),
  routerSetRole: vi.fn(async () => ({ ok: true })),
}))

vi.mock('@/transport', () => ({
  call: vi.fn(async (op: string) => {
    if (op === 'service.status') {
      return {
        version: '0.5.2',
        uptime_s: 90,
        pid: 4242,
        llama_version: 'b1',
        models_known: 4,
        loaded: [{ model: 'omni-v7', rss_mb: 2048, uptime_s: 30, idle_s: 2, buffers: [{ what: 'Vulkan0', mib: 1600 }] }],
        system: { total_mb: 32768, available_mb: 16000 },
      }
    }
    throw new Error(`unexpected ${op}`)
  }),
}))

vi.mock('@/brainbuilder', () => ({
  routerAgents: vi.fn(async () => ({
    agents: [
      { id: 'misty', name: 'Misty', tagline: 'Primary agent', default_model: 'omni-v7', role: 'main', ready: true, loaded: true, capabilities: ['chat', 'refengine'] },
      { id: 'brainy', name: 'Brainy', tagline: 'Training specialist', default_model: 'brainy-qwen35-4b', role: 'deep', ready: true, loaded: false, capabilities: ['distillation'] },
    ],
    roles: [
      { role: 'fast', model: 'omni-v7-50mb', status: 'ready', loaded: false },
      { role: 'main', model: 'omni-v7', status: 'ready', loaded: true },
    ],
    overrides: {},
  })),
  routerExplain,
  routerSetRole,
}))

let wrapper: VueWrapper | undefined
afterEach(() => {
  wrapper?.unmount()
  wrapper = undefined
})

describe('Dashboard routing', () => {
  it('explains a prompt and pins a role override', async () => {
    wrapper = mount(Dashboard, { global: { stubs: { RouterLink: { template: '<a><slot /></a>' } } } })
    await flushPromises()
    expect(wrapper.text()).toContain('v0.5.2')
    expect(wrapper.text()).toContain('Misty')
    expect(wrapper.text()).toContain('Brainy')
    expect(wrapper.text()).toContain('omni-v7')

    await wrapper.find('input[aria-label="Prompt to simulate"]').setValue('distill omni-v7')
    await wrapper.find('form.sim-form').trigger('submit')
    await flushPromises()
    expect(routerExplain).toHaveBeenCalledWith('distill omni-v7', false)
    expect(wrapper.text()).toContain('brainy')
    expect(wrapper.text()).toContain('brainbuilder')
    expect(wrapper.text()).toContain('omni-v7')

    const box = wrapper.find('input[aria-label="Override for fast"]')
    await box.setValue('omni-v7-2gb')
    const set = wrapper.findAll('button').find((b) => b.text() === 'Set')
    await set!.trigger('click')
    await flushPromises()
    expect(routerSetRole).toHaveBeenCalledWith('fast', 'omni-v7-2gb')
  })
})
