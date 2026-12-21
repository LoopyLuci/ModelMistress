import qrcode from 'qrcode-generator'
import { call } from '@/transport'

/** What `pairing.status` and `pairing.start` answer. */
export interface PairingState {
  state: 'idle' | 'starting' | 'waiting' | 'paired' | 'declined' | 'failed' | 'stopped'
  name: string
  phrase: string
  qr_text: string
  message: string
}

/** The same rule as the hub's: 1 to 32 letters, digits, - or _. The hub checks again. */
export function validPhoneName(name: string): boolean {
  return /^[A-Za-z0-9_-]{1,32}$/.test(name)
}

/** The QR code as rows of dark (true) and light (false) modules. */
export function qrRows(text: string): boolean[][] {
  const qr = qrcode(0, 'M')
  qr.addData(text)
  qr.make()
  const n = qr.getModuleCount()
  return Array.from({ length: n }, (_, r) => Array.from({ length: n }, (_, c) => qr.isDark(r, c)))
}

/** An SVG of the QR code with a four-module quiet zone, as one path (no markup from the text goes into it). */
export function qrSvg(text: string): string {
  const rows = qrRows(text)
  const n = rows.length
  const quiet = 4
  let d = ''
  rows.forEach((row, r) => {
    row.forEach((dark, c) => {
      if (dark) d += `M${c + quiet} ${r + quiet}h1v1h-1z`
    })
  })
  const size = n + quiet * 2
  return (
    `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 ${size} ${size}" shape-rendering="crispEdges" role="img" aria-label="QR code for pairing">` +
    `<rect width="${size}" height="${size}" fill="#fff"/><path d="${d}" fill="#000"/></svg>`
  )
}

export const startPairing = (name: string): Promise<PairingState> => call('pairing.start', { name })
export const pairingStatus = (): Promise<PairingState> => call('pairing.status')
export const cancelPairing = (): Promise<PairingState> => call('pairing.cancel')
