// The hub's speech for the chat: dictation (speech to text) and read-aloud (text to speech). Both use the hub's
// OpenAI-style audio routes (src/audio.rs, src/tts.rs), the same ones the Speech page uses.
import { failure, hubFetch } from '@/chat/hub'
import { toWav } from '@/wav'

/** How often the recorder hands over the audio it has so far, in milliseconds (what live transcripts are made from). */
const PIECE_MS = 250
/** How often a live transcript of a recording is updated, in milliseconds. */
export const LIVE_TRANSCRIPT_MS = 1000

/** A recording in progress: what was said so far, and the end of it. */
export interface Recording {
  /** The audio recorded so far, as one clip. The recording goes on. */
  snapshot: () => Blob
  /** Ends the recording and gives it as one clip. */
  stop: () => Promise<Blob>
}

/** Starts recording from the microphone. The audio comes in pieces as it is recorded, so `snapshot()` can give it at any time. */
export async function startRecording(): Promise<Recording> {
  const stream = await navigator.mediaDevices.getUserMedia({ audio: true })
  const rec = new MediaRecorder(stream)
  const chunks: Blob[] = []
  rec.ondataavailable = (e) => {
    if (e.data.size > 0) chunks.push(e.data)
  }
  const type = () => rec.mimeType || 'audio/webm'
  const ended = new Promise<Blob>((ok) => {
    rec.onstop = () => {
      stream.getTracks().forEach((t) => t.stop())
      ok(new Blob(chunks, { type: type() }))
    }
  })
  rec.start(PIECE_MS)
  return {
    snapshot: () => new Blob(chunks, { type: type() }),
    stop: () => {
      if (rec.state !== 'inactive') rec.stop()
      return ended
    },
  }
}

/**
 * Keeps `show` given what has been said so far while `rec` runs: the audio so far is transcribed every `everyMs`. One
 * request runs at a time (a tick that finds one still running is skipped), and a transcript that fails is not shown: the
 * final one reports any error. Returns the function that stops it; nothing is shown after that.
 */
export function followTranscript(rec: Recording, show: (text: string) => void, everyMs = LIVE_TRANSCRIPT_MS): () => void {
  let busy = false
  let following = true
  const timer = window.setInterval(async () => {
    const clip = rec.snapshot()
    if (busy || clip.size === 0) return
    busy = true
    try {
      const text = await transcribeClip(clip)
      if (following) show(text)
    } catch (_) {
      // not shown; see above
    } finally {
      busy = false
    }
  }, everyMs)
  return () => {
    following = false
    window.clearInterval(timer)
  }
}

/** The words in a recording, by the hub's speech to text. The clip is written out as WAV first (the hub reads no WebM). */
export async function transcribeClip(clip: Blob): Promise<string> {
  const fd = new FormData()
  fd.append('file', await toWav(clip), 'speech.wav')
  const r = await hubFetch('/v1/audio/transcriptions', { method: 'POST', body: fd })
  if (!r.ok) throw await failure(r)
  return ((await r.json()).text || '').trim()
}

/** `text` spoken by the hub's text to speech, as a WAV clip. */
export async function speakClip(text: string): Promise<Blob> {
  const r = await hubFetch('/v1/audio/speech', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ model: 'tts-1', input: text, response_format: 'wav' }),
  })
  if (!r.ok) throw await failure(r)
  return r.blob()
}

/** True when the error says this build does not have the feature (the hub answers 501, or 404 for a route it lacks). */
export const notInBuild = (e: any): boolean => e?.status === 501 || e?.status === 404
