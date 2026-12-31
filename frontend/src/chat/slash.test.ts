import { describe, expect, it, vi } from 'vitest'
import { executeSlash, parseSlash, slashHint, type SlashApi } from './slash'

const api = (): SlashApi => ({
  status: vi.fn(async () => ({ ok: true, installed: true, brainbuilder_root: 'D:\\BrainBuilder', saved_specs: [{}], experiments: [] })),
  models: vi.fn(async () => ({
    ok: true,
    count: 1,
    models: [{ name: 'omni-v7-2gb.gguf', format: 'gguf', size_mb: 1970 }],
  })),
  distill: vi.fn(async () => ({
    ok: true,
    launched: false,
    plan: { teacher: 'omni-v7-8gb', student: 'omni-v7-2gb', epochs: 3, courtesy: { max_gpu_compute_pct: 65, max_vram_pct: 72, process_priority: 'BelowNormal' } },
  })),
  benchmark: vi.fn(async () => ({ ok: true, suite: 'held_out_v2', report_count: 2, hint: 'Promote after the probes pass.' })),
  promote: vi.fn(async () => ({ ok: true, request: { model: 'student.gguf', target_tier: 'candidate', status: 'pending_promotion_gate' } })),
  search: vi.fn(async () => ({
    ok: true,
    reachable: true,
    hits: [{ index: 1, title: 'Distill notes', source_type: 'local', snippet: 'GPU courtesy caps.' }],
    compression: { compressed_tokens: 40, tokens_saved: 90, savings_pct: 69 },
  })),
})

describe('slash commands', () => {
  it('parses BrainBuilder and ReferenceEngine commands and leaves chat text alone', () => {
    expect(parseSlash('hello /bb status')).toBeNull()
    expect(parseSlash('/bb status')).toEqual({ kind: 'bb-status' })
    expect(parseSlash('/bb models omni v7')).toEqual({ kind: 'bb-models', filter: 'omni v7' })
    expect(parseSlash('/bb distill teacher student 4')).toMatchObject({ kind: 'bb-distill', teacher: 'teacher', student: 'student', epochs: 4 })
    expect(parseSlash('/bb distill')).toMatchObject({ teacher: 'omni-v7-8gb', student: 'omni-v7-2gb', epochs: 3 })
    expect(parseSlash('/bb benchmark held out')).toEqual({ kind: 'bb-benchmark', model: 'held out' })
    expect(parseSlash('/bb promote student.gguf nightly')).toEqual({ kind: 'bb-promote', model: 'student.gguf', tier: 'nightly' })
    expect(parseSlash('/bb promote')).toMatchObject({ kind: 'invalid' })
    expect(parseSlash('/ref token budget')).toEqual({ kind: 'ref', query: 'token budget' })
    expect(parseSlash('/ref')).toMatchObject({ kind: 'invalid' })
    expect(slashHint('/bb ')).toContain('/bb status')
    expect(slashHint('hello')).toBe('')
  })

  it('runs status, distill, promote, and cited search without launching training', async () => {
    const client = api()
    const status = await executeSlash({ kind: 'bb-status' }, client, 12)
    expect(status.agent).toBe('Brainy')
    expect(status.tools).toEqual([{ name: 'bb_status', ok: true }])
    expect(status.markdown).toContain('D:\\BrainBuilder')

    const plan = await executeSlash({ kind: 'bb-distill', teacher: 'omni-v7-8gb', student: 'omni-v7-2gb', epochs: 3 }, client, 20)
    expect(plan.markdown).toContain('not started')
    expect(plan.markdown).toContain('BelowNormal')
    expect(client.distill).toHaveBeenCalledWith('omni-v7-8gb', 'omni-v7-2gb', 3)

    const promo = await executeSlash({ kind: 'bb-promote', model: 'student.gguf', tier: 'candidate' }, client, 16)
    expect(promo.markdown).toContain('pending_promotion_gate')

    const found = await executeSlash({ kind: 'ref', query: 'distill' }, client, 10)
    expect(found.agent).toBe('Misty')
    expect(found.citations?.[0]).toMatchObject({ index: 1, title: 'Distill notes' })
    expect(found.savings?.savings_pct).toBe(69)
    expect(found.markdown).toContain('[1]')
  })

  it('records a failed tool when the hub rejects the call', async () => {
    const client = api()
    client.status = vi.fn(async () => {
      throw new Error('hub down')
    })
    const out = await executeSlash({ kind: 'bb-status' }, client, 8)
    expect(out.tools).toEqual([{ name: 'bb_status', ok: false }])
    expect(out.markdown).toContain('hub down')
  })
})
