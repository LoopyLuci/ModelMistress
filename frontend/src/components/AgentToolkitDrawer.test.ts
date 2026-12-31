import { describe, expect, it, vi } from 'vitest'
import { mount } from '@vue/test-utils'
import AgentToolkitDrawer from './AgentToolkitDrawer.vue'

vi.mock('@/transport', () => ({
  call: vi.fn(async (op: string) => {
    if (op === 'brainbuilder.browse_models') {
      return {
        ok: true,
        count: 1,
        scanned_roots: ['D:\\Models'],
        models: [{ name: 'omni-v7-2gb-Q4_K_M.gguf', path: 'D:\\Models\\omni-v7-2gb-Q4_K_M.gguf', format: 'gguf', family: 'omni-v7', size_mb: 1970, loadable_gguf: true }],
      }
    }
    if (op === 'brainbuilder.distill') {
      return { ok: true, plan: { teacher: 'omni-v7-8gb', student: 'omni-v7-2gb' } }
    }
    return { ok: true }
  }),
}))

describe('AgentToolkitDrawer', () => {
  it('emits persona changes and browses BrainBuilder models', async () => {
    const w = mount(AgentToolkitDrawer, { global: { stubs: ['router-link'] } })
    const buttons = w.findAll('button')
    const brainyBtn = buttons.find((b) => b.text().includes('Brainy'))
    await brainyBtn!.trigger('click')
    expect(w.emitted('persona')?.[0]).toEqual(['brainy'])

    const bbBtn = buttons.find((b) => b.text() === 'BrainBuilder')
    await bbBtn!.trigger('click')
    const browseBtn = w.find('.bb-pane button.primary')
    await browseBtn!.trigger('click')
    await new Promise((r) => setTimeout(r, 10))
    expect(w.text()).toContain('omni-v7-2gb-Q4_K_M.gguf')
  })
})
