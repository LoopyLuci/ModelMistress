import { describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import CommandPalette from './CommandPalette.vue'

const { push } = vi.hoisted(() => ({ push: vi.fn() }))
vi.mock('vue-router', () => ({ useRouter: () => ({ push }) }))

function field(): HTMLInputElement {
  const el = document.body.querySelector('input[aria-label="Search commands"]')
  if (!(el instanceof HTMLInputElement)) throw new Error('palette input missing')
  return el
}

async function typeQuery(value: string) {
  const el = field()
  el.value = value
  el.dispatchEvent(new Event('input', { bubbles: true }))
  await flushPromises()
}

function press(key: string) {
  field().dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true }))
}

describe('CommandPalette', () => {
  it('filters commands, runs the highlighted one, and toggles the theme', async () => {
    const w = mount(CommandPalette, { props: { open: true }, attachTo: document.body })
    await flushPromises()
    expect(document.body.querySelectorAll('[role="option"]').length).toBeGreaterThan(5)

    await typeQuery('ReferenceEngine')
    const options = [...document.body.querySelectorAll('[role="option"]')]
    expect(options).toHaveLength(1)
    expect(options[0].textContent).toContain('ReferenceEngine Research')

    press('Enter')
    await flushPromises()
    expect(push).toHaveBeenCalledWith('/research')
    expect(w.emitted('close')).toBeTruthy()

    await w.setProps({ open: false })
    await w.setProps({ open: true })
    await flushPromises()
    await typeQuery('no-such-command-xyz')
    expect(document.body.textContent).toContain('No matching commands.')

    await typeQuery('Toggle Dark')
    press('Enter')
    await flushPromises()
    expect(w.emitted('toggle-theme')).toBeTruthy()
    w.unmount()
  })

  it('moves the highlight with the arrow keys', async () => {
    const w = mount(CommandPalette, { props: { open: true }, attachTo: document.body })
    await flushPromises()
    press('ArrowDown')
    await flushPromises()
    const selected = document.body.querySelector('[role="option"][aria-selected="true"]')
    expect(selected?.textContent || '').not.toContain('Chat Workspace')
    w.unmount()
  })
})
