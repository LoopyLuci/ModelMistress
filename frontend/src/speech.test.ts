import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

// The hub's speech routes and the WAV writer are replaced: the test sees the requests and answers them itself.
vi.mock('@/chat/hub', () => ({
  hubFetch: vi.fn(async () => ({ ok: true, json: async () => ({ text: '' }) })),
  failure: vi.fn(async () => new Error('failed')),
}))
vi.mock('@/wav', () => ({ toWav: vi.fn(async (clip: Blob) => clip) }))

import { hubFetch } from '@/chat/hub'
import { followTranscript, type Recording } from './speech'

/** Answers the next transcription request with `text`, once `release` is called (the request is open until then). */
function answerLater(text: string) {
  let release!: () => void
  const gate = new Promise<void>((ok) => (release = ok))
  vi.mocked(hubFetch).mockImplementationOnce(async () => {
    await gate
    return { ok: true, json: async () => ({ text }) } as Response
  })
  return release
}

/** A recording whose audio grows: each snapshot is one byte longer than the last. */
function growingRecording(): Recording & { size: () => number } {
  let size = 0
  return {
    snapshot: () => new Blob(['x'.repeat(++size)]),
    stop: async () => new Blob(),
    size: () => size,
  }
}

beforeEach(() => {
  vi.useFakeTimers()
  vi.mocked(hubFetch).mockReset()
  vi.mocked(hubFetch).mockImplementation(async () => ({ ok: true, json: async () => ({ text: 'default' }) }) as Response)
})
afterEach(() => {
  vi.useRealTimers()
})

describe('followTranscript', () => {
  it('shows what has been said so far on each tick, and nothing once it is stopped', async () => {
    const texts = ['hello', 'hello there']
    vi.mocked(hubFetch).mockImplementation(
      async () => ({ ok: true, json: async () => ({ text: texts.shift() ?? '' }) }) as Response,
    )
    const shown: string[] = []
    const stop = followTranscript(growingRecording(), (t) => shown.push(t), 1000)
    await vi.advanceTimersByTimeAsync(1000)
    await vi.advanceTimersByTimeAsync(1000)
    stop()
    await vi.advanceTimersByTimeAsync(5000)
    expect(shown).toEqual(['hello', 'hello there'])
    expect(hubFetch).toHaveBeenCalledTimes(2)
  })

  it('does not send another request while the last one is still running', async () => {
    const release = answerLater('slow')
    const shown: string[] = []
    const stop = followTranscript(growingRecording(), (t) => shown.push(t), 1000)
    await vi.advanceTimersByTimeAsync(3000) // three ticks, the first request still open
    expect(hubFetch).toHaveBeenCalledTimes(1)
    release()
    await vi.advanceTimersByTimeAsync(0)
    await vi.advanceTimersByTimeAsync(1000) // the next tick sends again
    stop()
    expect(shown[0]).toBe('slow')
    expect(hubFetch).toHaveBeenCalledTimes(2)
  })

  it('sends nothing before there is any audio, and a failed request shows nothing', async () => {
    const empty: Recording = { snapshot: () => new Blob(), stop: async () => new Blob() }
    const shown: string[] = []
    const stop = followTranscript(empty, (t) => shown.push(t), 1000)
    await vi.advanceTimersByTimeAsync(2000)
    expect(hubFetch).not.toHaveBeenCalled()
    stop()

    vi.mocked(hubFetch).mockImplementationOnce(async () => ({ ok: false, status: 501 }) as Response)
    const stop2 = followTranscript(growingRecording(), (t) => shown.push(t), 1000)
    await vi.advanceTimersByTimeAsync(1000)
    stop2()
    expect(shown).toEqual([])
  })
})
