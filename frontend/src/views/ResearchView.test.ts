import { describe, expect, it, vi } from 'vitest'
import { mount } from '@vue/test-utils'
import ResearchView from './ResearchView.vue'

vi.mock('@/transport', () => ({
  call: vi.fn(async (op: string, args: any) => {
    if (op === 'refengine.health') {
      return { ok: true, reachable: true, base_url: 'http://127.0.0.1:3000' }
    }
    if (op === 'refengine.sources') {
      return { ok: true, reachable: true, base_url: 'http://127.0.0.1:3000', sources: [{ id: 's1', name: 'Local Docs', type: 'local', path: 'X:\\Projects' }] }
    }
    if (op === 'refengine.search') {
      return {
        ok: true,
        reachable: true,
        cached: false,
        base_url: 'http://127.0.0.1:3000',
        query: args.query,
        hits: [
          {
            index: 1,
            title: 'Distillation Guide',
            source: 'local',
            source_type: 'local',
            url_or_path: 'docs/distill.md',
            score: 0.94,
            snippet: 'Token-efficient distillation with GPU courtesy.',
            citation: '[1] Distillation Guide (local · 0.94) — docs/distill.md',
          },
        ],
        compression: {
          raw_tokens: 1000,
          compressed_tokens: 240,
          tokens_saved: 760,
          savings_pct: 76,
          budget_tokens: 1200,
          deduped_count: 1,
        },
        context_block: '[1] Distillation Guide',
      }
    }
    return {}
  }),
}))

describe('ResearchView', () => {
  it('renders health status, sources, and compressed citations after searching', async () => {
    const w = mount(ResearchView, { global: { stubs: ['router-link'] } })
    await new Promise((r) => setTimeout(r, 10))
    expect(w.text()).toContain('ReferenceEngine Online')
    expect(w.text()).toContain('Local Docs')

    await w.find('input[type="search"]').setValue('distillation')
    await w.find('form').trigger('submit')
    await new Promise((r) => setTimeout(r, 10))

    expect(w.text()).toContain('Distillation Guide')
    expect(w.text()).toContain('76%')
    expect(w.text()).toContain('240')
  })
})
