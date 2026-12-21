import { describe, expect, it } from 'vitest'
import { qrRows, qrSvg, validPhoneName } from './pairing'

describe('pairing', () => {
  it('accepts the names the hub accepts, and nothing else', () => {
    for (const ok of ['phone', 'Luci-s_phone2', 'a']) expect(validPhoneName(ok)).toBe(true)
    for (const bad of ['', 'a b', 'x\nquit', '../x', 'ü', 'x'.repeat(33)]) expect(validPhoneName(bad)).toBe(false)
  })

  it('draws a square QR code with the three finder squares', () => {
    const rows = qrRows('transferd-pair:1?c=4217-absurd-aftermath-acme&m=wss%3A%2F%2Fx')
    expect(rows.length).toBeGreaterThanOrEqual(21)
    expect(rows.every((r) => r.length === rows.length)).toBe(true)
    const n = rows.length
    // each finder square has a dark top-left corner
    expect(rows[0][0] && rows[0][n - 1] && rows[n - 1][0]).toBe(true)
  })

  it('makes an SVG that holds no text from the phrase', () => {
    const svg = qrSvg('hello <script>')
    expect(svg.startsWith('<svg')).toBe(true)
    expect(svg).not.toContain('script')
  })
})
