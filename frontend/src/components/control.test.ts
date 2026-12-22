import { beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'

vi.mock('@/transport', async (orig) => ({ ...(await orig<typeof import('@/transport')>()), call: vi.fn() }))

import { call } from '@/transport'
import PeerKeysPanel from './PeerKeysPanel.vue'
import UsageCard from './UsageCard.vue'

let keys: any[]
const sent = (op: string) => vi.mocked(call).mock.calls.filter((c) => c[0] === op).map((c) => c[1])

beforeEach(() => {
  keys = [
    { id: 'aaaa1111', peer: 'phone', manage: false, revoked: null },
    { id: 'bbbb2222', peer: 'old', manage: false, revoked: '2026-01-01T00:00:00Z' },
  ]
  vi.mocked(call).mockReset()
  vi.mocked(call).mockImplementation(async (op: string, args: any) => {
    switch (op) {
      case 'key.list': return structuredClone(keys)
      case 'key.manage': keys[0].manage = args.manage; return { changed: 1 }
      case 'key.revoke': keys[0].revoked = 'now'; return { revoked: 1 }
      case 'metrics.get': return { 'cloud/openai/gpt': { requests: 2, errors: 0, prompt_tokens: 1200, completion_tokens: 5 } }
      case 'usage.get': return [{ id: 'aaaa1111', peer: 'phone', requests: 3, errors: 1, tokens_today: 7, prompt_tokens: 3, completion_tokens: 4 }]
      default: throw new Error(`no operation ${op}`)
    }
  })
})

describe('keys and phone control', () => {
  it('lists working keys with the switch off, and switches it on and off', async () => {
    const w = mount(PeerKeysPanel)
    await flushPromises()
    expect(w.text()).toContain('phone')
    expect(w.text()).not.toContain('bbbb2222')
    const box = w.find('input[type="checkbox"]')
    expect((box.element as HTMLInputElement).checked).toBe(false)
    await box.setValue(true)
    await flushPromises()
    expect(sent('key.manage')).toEqual([{ key: 'aaaa1111', manage: true }])
    expect((w.find('input[type="checkbox"]').element as HTMLInputElement).checked).toBe(true)
    await w.find('input[type="checkbox"]').setValue(false)
    await flushPromises()
    expect(sent('key.manage')[1]).toEqual({ key: 'aaaa1111', manage: false })
  })

  it('revokes only after the confirmation', async () => {
    const stub = {
      props: ['open'], emits: ['confirm', 'cancel'],
      template: '<div v-if="open"><button class="yes" @click="$emit(\'confirm\')">yes</button></div>',
    }
    const w = mount(PeerKeysPanel, { global: { stubs: { ConfirmDialog: stub } } })
    await flushPromises()
    await w.find('button[aria-label^="Revoke"]').trigger('click')
    expect(sent('key.revoke')).toEqual([])
    await w.find('button.yes').trigger('click')
    await flushPromises()
    expect(sent('key.revoke')).toEqual([{ key: 'aaaa1111' }])
  })
})

describe('usage', () => {
  it('shows cloud models and peer keys', async () => {
    const w = mount(UsageCard)
    await flushPromises()
    expect(w.text()).toContain('cloud/openai/gpt')
    expect(w.text()).toContain((1200).toLocaleString())
    expect(w.text()).toContain('phone')
    w.unmount()
  })
})
