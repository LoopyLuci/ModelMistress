import { afterEach, describe, expect, it, vi } from 'vitest'
import { LiveMic } from './audio'

// A stand-in microphone and audio context: the test sees the constraints asked for, and what the browser reports applied.
function stubMicrophone(settings: MediaTrackSettings) {
  const requests: MediaStreamConstraints[] = []
  const stream = {
    getAudioTracks: () => [{ getSettings: () => settings }],
    getTracks: () => [],
  }
  Object.defineProperty(navigator, 'mediaDevices', {
    configurable: true,
    value: {
      getUserMedia: vi.fn(async (constraints: MediaStreamConstraints) => {
        requests.push(constraints)
        return stream
      }),
    },
  })
  class FakeContext {
    createAnalyser() {
      return { fftSize: 0, getFloatTimeDomainData: () => {} }
    }
    createMediaStreamSource() {
      return { connect: () => {} }
    }
    close() {
      return Promise.resolve()
    }
  }
  vi.stubGlobal('AudioContext', FakeContext)
  return requests
}

afterEach(() => {
  vi.unstubAllGlobals()
})

describe('LiveMic.open', () => {
  it('asks for echo cancellation, noise suppression and automatic gain, and reads back what the browser applied', async () => {
    const requests = stubMicrophone({ echoCancellation: false })
    const mic = new LiveMic({ onUtterance: () => {} })
    await mic.open()
    expect(requests[0].audio).toEqual({ echoCancellation: true, noiseSuppression: true, autoGainControl: true })
    expect(mic.echoCancelling).toBe(false)
    mic.close()
  })

  it('reports echo cancellation as on when the browser applies it', async () => {
    stubMicrophone({ echoCancellation: true })
    const mic = new LiveMic({ onUtterance: () => {} })
    await mic.open()
    expect(mic.echoCancelling).toBe(true)
    mic.close()
  })

  it('reports null when the browser does not say whether echo cancellation is applied', async () => {
    stubMicrophone({})
    const mic = new LiveMic({ onUtterance: () => {} })
    expect(mic.echoCancelling).toBeNull()
    await mic.open()
    expect(mic.echoCancelling).toBeNull()
    mic.close()
  })
})

// A recorder as a browser behaves: while recording it hands over pieces of the audio, and stop() fires dataavailable with
// the audio still unsent, then the stop event.
let lastRecorder: BrowserLikeRecorder | undefined
class BrowserLikeRecorder {
  state: 'inactive' | 'recording' = 'inactive'
  mimeType = 'audio/webm'
  ondataavailable: ((e: { data: Blob }) => void) | null = null
  onstop: (() => void) | null = null
  constructor(_stream: unknown) {
    lastRecorder = this
  }
  start() {
    this.state = 'recording'
  }
  /** A piece of the audio, as the browser hands it over while recording. */
  piece(bytes: string) {
    this.ondataavailable?.({ data: new Blob([bytes], { type: 'audio/webm' }) })
  }
  stop() {
    this.state = 'inactive'
    this.ondataavailable?.({ data: new Blob(['audio'], { type: 'audio/webm' }) })
    this.onstop?.()
  }
}

describe('LiveMic recordings', () => {
  it('hands over each sentence with its audio, which the recorder sends only when it stops', async () => {
    stubMicrophone({ echoCancellation: true })
    vi.stubGlobal('MediaRecorder', BrowserLikeRecorder)
    const heard: { size: number; durationMs: number }[] = []
    const mic = new LiveMic({ onUtterance: (clip, durationMs) => heard.push({ size: clip.size, durationMs }) })
    await mic.open()
    // The mic's own steps: the sentence starts, then ends and is kept.
    const steps = mic as unknown as { begin(): void; finish(keep: boolean, durationMs?: number): void }
    steps.begin()
    steps.finish(true, 1500)
    expect(heard).toEqual([{ size: 5, durationMs: 1500 }])
    mic.close()
  })

  it('drops a sentence that is not kept, and hands over the next one whole', async () => {
    stubMicrophone({ echoCancellation: true })
    vi.stubGlobal('MediaRecorder', BrowserLikeRecorder)
    const heard: { size: number; durationMs: number }[] = []
    const mic = new LiveMic({ onUtterance: (clip, durationMs) => heard.push({ size: clip.size, durationMs }) })
    await mic.open()
    const steps = mic as unknown as { begin(): void; finish(keep: boolean, durationMs?: number): void }
    steps.begin()
    steps.finish(false, 200)
    steps.begin()
    steps.finish(true, 900)
    expect(heard).toEqual([{ size: 5, durationMs: 900 }])
    mic.close()
  })

  it('gives the sentence so far while it is being said, and nothing between sentences', async () => {
    stubMicrophone({ echoCancellation: true })
    vi.stubGlobal('MediaRecorder', BrowserLikeRecorder)
    const heard: number[] = []
    const mic = new LiveMic({ onUtterance: (clip) => heard.push(clip.size) })
    await mic.open()
    const steps = mic as unknown as { begin(): void; finish(keep: boolean, durationMs?: number): void }
    expect(mic.hearing).toBe(false)
    expect(mic.partial()).toBeNull()
    steps.begin()
    expect(mic.hearing).toBe(true)
    lastRecorder!.piece('abc')
    expect(mic.partial()?.size).toBe(3)
    lastRecorder!.piece('de')
    expect(mic.partial()?.size).toBe(5)
    // the sentence ends: the recorder's last piece ('audio', 5 bytes) comes with the stop, and all of it is kept
    steps.finish(true, 1200)
    expect(heard).toEqual([10])
    expect(mic.hearing).toBe(false)
    expect(mic.partial()).toBeNull()
    mic.close()
  })
})
