<template>
  <div class="page">
    <div class="row bar">
      <div class="grow">
        <h2>Misty</h2>
        <p class="muted small">Tool-calling sessions for Misty (omni-v7) and Brainy. BrainBuilder and ReferenceEngine sit in the toolkit above the thread.</p>
      </div>
      <span v-if="status" class="pill" :class="status.ready ? 'ok' : 'warn'" role="status">{{ status.ready ? 'ready' : 'needs setup' }}</span>
      <router-link class="btn" to="/misty/system">Setup and status</router-link>
    </div>
    <p v-if="status && !status.ready" class="error-box" role="alert">
      No language model is ready for Misty yet. Open <router-link to="/misty/system">Setup and status</router-link> to install one
      (<span class="mono">model-mistress misty setup</span> does the same).
    </p>
    <p v-if="error" class="error-box" role="alert">{{ error }}</p>

    <div class="layout">
      <aside class="card sessions" aria-label="sessions">
        <div class="row">
          <h3 class="grow">Sessions</h3>
          <button class="btn" type="button" :disabled="busy" @click="fresh">New</button>
        </div>
        <ul>
          <li v-for="s in sessions" :key="s.id" :class="{ on: s.id === session }">
            <button type="button" class="link" :disabled="busy" @click="open(s.id)">
              {{ s.title || 'chat' }}
              <span class="muted small">{{ s.messages }} messages</span>
            </button>
            <button type="button" class="mini" :disabled="busy" :aria-label="`Delete ${s.title}`" title="Delete" @click="drop(s.id)">x</button>
          </li>
        </ul>
        <p v-if="!sessions.length" class="muted small">No sessions yet. Ask something.</p>
      </aside>

      <section class="chat">
        <div v-if="scopeOk" class="card scope" aria-label="where Misty works">
          <div class="row">
            <label class="field inline">environment
              <select v-model="envId" :disabled="busy" aria-label="Environment" @change="scopeChanged">
                <option value="">none: Misty's own settings</option>
                <option v-for="e in envs" :key="e.id" :value="e.id">{{ e.name }}</option>
                <option v-if="envId && !picked" :value="envId" disabled>(deleted)</option>
              </select>
            </label>
            <router-link class="btn" to="/misty/environments">Manage...</router-link>
          </div>
          <div class="row">
            <span class="muted small">working folder</span>
            <span class="mono small grow folder" :title="folder.path">{{ folder.path || "Misty's own folder" }}</span>
            <span v-if="folder.from" class="pill">{{ folder.from }}</span>
            <button class="btn" type="button" :disabled="busy" @click="picking = true">Change...</button>
            <button v-if="cwd" class="btn" type="button" :disabled="busy" @click="clearFolder">Use {{ picked?.cwd ? "the environment folder" : "Misty's folder" }}</button>
          </div>
          <p class="muted small can" aria-label="what she may do here">
            <template v-for="c in TOOL_CLASSES" :key="c.id"><span>{{ c.label.toLowerCase() }}: <strong>{{ allowed[c.id] || '...' }}</strong></span></template>
          </p>
        </div>

        <AgentToolkitDrawer @inject="injectFromToolkit" />
        <div ref="scroller" class="thread card" aria-live="polite" aria-label="conversation">
          <article v-for="(m, i) in history" :key="i" class="msg" :class="m.role">
            <strong>{{ m.role === 'user' ? 'You' : 'Misty' }}</strong>
            <div class="text">{{ m.content }}</div>
            <div v-if="m.role === 'assistant' && m.run" class="rate" aria-label="rate this reply">
              <span v-if="m.rated" class="pill ok">rated: {{ LABEL_TEXT[m.rated] }}</span>
              <span v-else class="muted small">Rate this reply:</span>
              <button v-for="b in LABELS" :key="b.id" class="btn" type="button" @click="rate(m, b.id)">{{ b.text }}</button>
              <button class="btn" type="button" @click="startFix(m)">Correct it...</button>
              <form v-if="fixing === m.run" class="fix" @submit.prevent="rate(m, 'corrected', fix.trim())">
                <textarea v-model="fix" rows="2" aria-label="the right answer" placeholder="What is the right answer? Misty uses it for similar questions."></textarea>
                <div class="row">
                  <button class="btn primary" type="submit" :disabled="!fix.trim()">Save correction</button>
                  <button class="btn" type="button" @click="fixing = ''">Cancel</button>
                </div>
              </form>
            </div>
          </article>

          <article v-if="live" class="msg assistant">
            <strong v-if="busy || live.text">Misty</strong>
            <span v-if="live.role" class="pill">{{ live.role }}<template v-if="live.model"> &middot; {{ live.model }}</template></span>
            <details v-if="live.reasoning" class="think">
              <summary>Reasoning <span class="muted small">({{ live.reasoning.length }} characters)</span></summary>
              <div class="text muted">{{ live.reasoning }}</div>
            </details>
            <ul v-if="live.notes.length" class="notes">
              <li v-for="(n, i) in live.notes" :key="i" class="muted small">{{ n }}</li>
            </ul>
            <ul v-if="live.tools.length" class="notes">
              <li v-for="(t, i) in live.tools" :key="i" class="small">
                <span class="mono">{{ t.name }}</span>
                <span class="pill" :class="t.status === 'ok' ? 'ok' : t.status === 'error' || t.status === 'denied' ? 'bad' : ''">{{ t.status }}</span>
                <span v-if="t.note" class="muted"> {{ t.note }}</span>
              </li>
            </ul>
            <div v-if="live.text" class="text">{{ live.text }}</div>
            <p v-else-if="busy && !pending.length" class="muted">Working...</p>
            <p v-if="live.error" class="error-box" role="alert">{{ live.error }}</p>
            <ol v-if="live.citations.length" class="cites small">
              <li v-for="c in live.citations" :key="c.n"><span class="mono">{{ c.source }}<template v-if="c.start_line">:{{ c.start_line }}</template></span></li>
            </ol>
            <footer v-if="!busy && live.ms" class="muted small">
              {{ (live.ms / 1000).toFixed(1) }} s<template v-if="live.usage && live.usage.completion_tokens"> &middot; {{ live.usage.completion_tokens }} tokens</template>
              <template v-if="live.why.length"> &middot; routed: {{ live.why.join('; ') }}</template>
            </footer>
          </article>

          <div v-for="a in pending" :key="a.approval" class="approval" role="alert">
            <strong>Misty wants to use <span class="mono">{{ a.tool }}</span></strong>
            <span class="pill pending">{{ a.class }}</span>
            <pre class="mono args">{{ JSON.stringify(a.args, null, 2) }}</pre>
            <p v-if="a.warning" class="approval-warning" role="status"><strong>Look twice.</strong> {{ a.warning }}</p>
            <div class="row">
              <button class="btn primary" type="button" @click="answer(a, true)">Allow</button>
              <button class="btn danger" type="button" @click="answer(a, false)">Refuse</button>
            </div>
          </div>

          <p v-if="!history.length && !live" class="muted">
            Ask a question, tell her to read a file, or ask about your indexed documents. Everything runs on this machine.
          </p>
        </div>

        <form class="card compose" @submit.prevent="send">
          <ul v-if="queuedHere.length" class="queued" aria-label="Queued messages">
            <li v-for="(q, i) in queuedHere" :key="i">
              <span class="muted small">Next:</span>
              <span class="qtext">{{ q.text }}</span>
              <button class="mini" type="button" :aria-label="`Remove queued message ${i + 1}`" @click="queue.splice(queue.indexOf(q), 1)">Remove</button>
            </li>
          </ul>
          <div v-if="pendingFiles.length" class="filechips" aria-label="Attached files">
            <span v-for="(f, i) in pendingFiles" :key="i" class="fchip">{{ f.name }}<span v-if="f.cut" class="muted small"> (cut to 2000 characters)</span><button class="mini" type="button" :aria-label="`Remove file ${f.name}`" @click="pendingFiles.splice(i, 1)">Remove</button></span>
          </div>
          <p v-if="steer && steer.session === session" class="small muted" role="status">
            Steer: "{{ steer.text }}" goes in after the next sentence. The text so far is kept.
            <button class="mini" type="button" @click="cancelSteer">Cancel steer</button>
          </p>
          <textarea ref="box" v-model="input" rows="3" placeholder="Ask Misty (Ctrl+Enter sends, or queues while she answers; Up brings back an earlier message)" aria-label="message" @keydown="onKey"></textarea>
          <div class="row">
            <label class="field inline">model
              <select v-model="role" :disabled="busy">
                <option value="">chosen by the router</option>
                <option value="fast">fast</option>
                <option value="main">main</option>
                <option value="deep">deep</option>
              </select>
            </label>
            <label class="field inline">documents
              <select v-model="rag" :disabled="busy">
                <option value="auto">router decides</option>
                <option value="on">always search</option>
                <option value="off">never search</option>
              </select>
            </label>
            <label class="row small"><input v-model="noTools" type="checkbox" :disabled="busy" /> no tools</label>
            <input ref="docs" type="file" accept=".txt,.md,.markdown,.json,.csv,.tsv,.log,.py,.rs,.ts,.tsx,.js,.jsx,.vue,.html,.css,.xml,.yaml,.yml,.toml,.ini,.sh,.ps1,.sql,.go,.java,.kt,.c,.h,.cpp,.hpp,.cs,.rb,.php,.swift,.pdf,text/*,application/json,application/pdf" multiple hidden @change="onDocs" />
            <button class="btn" type="button" title="Attach a text, source or PDF file. Its text goes in with the message as data, cut to 2000 characters." @click="docs?.click()">Attach file</button>
            <span class="grow"></span>
            <button v-if="busy" class="btn danger" type="button" @click="stop">Stop</button>
            <button v-if="busy" class="btn" type="button" :disabled="!canSteer" title="Write a note now. It goes in after the next sentence of this reply; the text so far is kept." @click="steerNow">Steer</button>
            <button class="btn primary" type="submit" :disabled="!input.trim() && !pendingFiles.length">{{ busy ? 'Queue' : 'Send' }}</button>
          </div>
        </form>
      </section>
    </div>

    <FolderPicker :open="picking" :start="folder.path || null" title="Working folder for this chat" @pick="pickFolder" @cancel="picking = false" />
  </div>
</template>

<script setup lang="ts">
import AgentToolkitDrawer from '@/components/AgentToolkitDrawer.vue'
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import FolderPicker from '@/components/FolderPicker.vue'
import { createRecall, entriesFor, loadSent, recallKey, remember } from '@/chat/recall'
import { steerCut } from '@/chat/extras'
import { readAttachment, type Attachment } from '@/chat/documents'
import {
  LABELS, LABEL_TEXT, TOOL_CLASSES, fold, follow, misty, pairRuns,
  type Approval, type Ask, type Environment, type Folded, type Label, type MistyStatus, type Session, type Turn,
} from '@/misty'

const status = ref<MistyStatus | null>(null)
const sessions = ref<Session[]>([])
const session = ref('')
const history = ref<Turn[]>([])
const input = ref('')
const injectFromToolkit = (t: string) => { input.value = input.value ? input.value + '\n\n' + t : t }
const role = ref('')
const rag = ref<'auto' | 'on' | 'off'>('auto')
const noTools = ref(false)
const busy = ref(false)
const runId = ref('')
const live = ref<Folded | null>(null)
const pending = ref<Approval[]>([])
const error = ref('')
const scroller = ref<HTMLElement | null>(null)
const box = ref<HTMLTextAreaElement | null>(null)
let stopped = false
let gone = false
/** The reply text kept when a steering note cut it (null while no cut was made). */
let steeredText: string | null = null
/** Messages written during a reply wait here; each goes next in the session it was written in. */
const queue = ref<{ session: string; text: string }[]>([])
const queuedHere = computed(() => queue.value.filter((q) => q.session === session.value))
/** A steering note waits for the next sentence end of the reply it was written in. */
const steer = ref<{ text: string; from: number; session: string } | null>(null)
/** Files attached to the message being written (their text goes in with it). */
const pendingFiles = ref<Attachment[]>([])
const docs = ref<HTMLInputElement | null>(null)
const canSteer = computed(() => busy.value && !!input.value.trim() && !steer.value)

const fail = (e: any) => {
  error.value = e?.message || String(e)
}

// ---- where she works: the chat's environment and working folder (see src/misty/env.rs) ----------------------------
const ENV_KEY = 'mm_misty_env'
const CWD_KEY = 'mm_misty_cwd'
const envs = ref<Environment[]>([])
/** False on a hub that has no environments (an older one): the bar is not shown. */
const scopeOk = ref(false)
const envId = ref('')
const cwd = ref('')
const picking = ref(false)
const picked = computed(() => envs.value.find((e) => e.id === envId.value))
/** The folder she works in: the chat's own, else the environment's, else (empty) Misty's own. */
const folder = computed(() =>
  cwd.value
    ? { path: cwd.value, from: 'this chat' }
    : picked.value?.cwd
      ? { path: picked.value.cwd, from: 'environment' }
      : { path: '', from: '' },
)
/** What each class of tool does here: the environment's choice, else Misty's own policy. */
const allowed = computed(() => {
  const out: Record<string, string> = {}
  for (const c of TOOL_CLASSES) out[c.id] = picked.value?.policy?.[c.id] || status.value?.policy?.[c.id] || ''
  return out
})
const mem = {
  get: (k: string): string => {
    try {
      return localStorage.getItem(k) || ''
    } catch (_) {
      return ''
    }
  },
  set: (k: string, v: string) => {
    try {
      if (v) localStorage.setItem(k, v)
      else localStorage.removeItem(k)
    } catch (_) {
      /* a convenience only */
    }
  },
}
/** A new chat starts where the last one worked. */
function lastScope() {
  const id = mem.get(ENV_KEY)
  envId.value = envs.value.some((e) => e.id === id) ? id : ''
  cwd.value = mem.get(CWD_KEY)
}
/** An opened chat shows the environment and folder it has. */
function scopeOf(id: string) {
  const s = sessions.value.find((x) => x.id === id)
  envId.value = s?.env || ''
  cwd.value = s?.cwd || ''
}
async function scopeChanged() {
  mem.set(ENV_KEY, envId.value)
  mem.set(CWD_KEY, cwd.value)
  if (!session.value) return // a new chat takes them along with its first message
  const id = session.value
  try {
    await misty.setScope(id, { env: envId.value || null, cwd: cwd.value || null })
  } catch (e) {
    fail(e)
  }
  await refresh()
  scopeOf(id) // what the hub has, whether or not the change was accepted
}
function pickFolder(path: string) {
  picking.value = false
  cwd.value = path
  scopeChanged()
}
function clearFolder() {
  cwd.value = ''
  scopeChanged()
}

// ---- Up and Down in the message box: earlier messages (see chat/recall.ts) ------------------------------------------
const recall = createRecall(() =>
  entriesFor(
    history.value.filter((m) => m.role === 'user').map((m) => m.content),
    loadSent(),
  ),
)
watch(input, (t) => recall.edited(t))
function onKey(e: KeyboardEvent) {
  if (e.key === 'Enter' && (e.ctrlKey || e.metaKey)) {
    e.preventDefault()
    send()
    return
  }
  if (box.value) recallKey(e, box.value, recall, (t) => (input.value = t))
}
const toBottom = () => nextTick(() => scroller.value && (scroller.value.scrollTop = scroller.value.scrollHeight))

async function refresh() {
  try {
    sessions.value = await misty.sessions()
  } catch (e) {
    fail(e)
  }
}

async function open(id: string) {
  try {
    // the replies are paired with their runs, so that each can be rated; a hub that cannot list runs shows them unrated
    const turns = await misty.session(id)
    history.value = pairRuns(turns, await misty.runs().catch(() => []), id)
    session.value = id
    scopeOf(id)
    recall.reset()
    live.value = null
    pending.value = []
    error.value = ''
    toBottom()
  } catch (e) {
    fail(e)
  }
}

function fresh() {
  session.value = ''
  lastScope()
  recall.reset()
  history.value = []
  live.value = null
  pending.value = []
  error.value = ''
}

async function drop(id: string) {
  try {
    await misty.remove(id)
    if (id === session.value) fresh()
    await refresh()
  } catch (e) {
    fail(e)
  }
}

async function send() {
  const typed = input.value.trim()
  if (!typed && !pendingFiles.value.length) return
  // the attached files' text goes in with the message, as data (chat/extras.ts)
  const files = [...pendingFiles.value]
  const text = [typed, ...files.map((f) => f.text)].filter(Boolean).join('\n\n')
  if (busy.value) {
    // a message written during a reply waits for it, and goes next in this session
    queue.value.push({ session: session.value, text })
    remember(typed)
    recall.reset()
    input.value = ''
    pendingFiles.value = []
    return
  }
  remember(typed)
  recall.reset()
  input.value = ''
  pendingFiles.value = []
  await startTurn(text)
}

/** Attached files: text-like files are read here, PDFs by the hub (chat/documents.ts). */
async function onDocs(e: Event) {
  const el = e.target as HTMLInputElement
  for (const f of [...(el.files || [])]) {
    try {
      pendingFiles.value.push(await readAttachment(f))
    } catch (err: any) {
      error.value = err?.message || String(err)
    }
  }
  el.value = ''
}

/** Messages written during a reply: each waits, and goes next in the session it was written in. */
function drainQueue() {
  if (busy.value || gone) return // a page that was closed starts nothing new
  const i = queue.value.findIndex((q) => q.session === session.value)
  if (i < 0) return
  const [next] = queue.value.splice(i, 1)
  startTurn(next.text)
}

/** A steering note: the reply is cut after its next sentence (chat/extras.ts), and the note goes in next. */
function steerNow() {
  const text = input.value.trim()
  if (!busy.value || !text || steer.value) return
  steer.value = { text, from: live.value?.text.length ?? 0, session: session.value }
  remember(text)
  recall.reset()
  input.value = ''
}
function cancelSteer() {
  if (!steer.value) return
  if (!input.value.trim()) input.value = steer.value.text // the note goes back into the box
  steer.value = null
}

/** One turn: the text goes to Misty as a new message in the open session, or in a new one. */
async function startTurn(text: string) {
  busy.value = true
  stopped = false
  steeredText = null
  error.value = ''
  history.value.push({ role: 'user', content: text })
  live.value = fold([])
  toBottom()
  try {
    const a: Ask = { input: text, approvals: 'ask', ...(session.value ? { session: session.value } : { new_session: true }) }
    if (!session.value) {
      // a new chat is made with the environment and folder chosen above
      if (envId.value) a.env = envId.value
      if (cwd.value) a.cwd = cwd.value
    }
    if (role.value) a.role = role.value as Ask['role']
    if (rag.value !== 'auto') a.rag = rag.value === 'on'
    if (noTools.value) a.no_tools = true
    const r = await misty.start(a)
    runId.value = r.run
    if (r.session) {
      session.value = r.session
      // a message queued before this chat had a session goes into it
      for (const q of queue.value) if (!q.session) q.session = r.session
    }
    await follow(
      r.run,
      (p, all) => {
        live.value = fold(all)
        pending.value = p.pending
        const s = steer.value
        if (s && s.session === session.value && steeredText == null && live.value) {
          const cut = steerCut(live.value.text, s.from)
          if (cut != null) {
            // the sentence is done: the reply keeps what it said, and the run is stopped
            steeredText = live.value.text.slice(0, cut).trimEnd()
            stopped = true
            misty.cancel(r.run).catch(fail)
          }
        }
        toBottom()
      },
      () => stopped || gone,
    )
    pending.value = []
    if (steeredText != null) {
      // a cut reply has no rating: its run keeps the full text the model wrote
      history.value.push({ role: 'assistant', content: steeredText })
      live.value = null
    } else if (!gone && live.value && live.value.text && live.value.status !== 'error') {
      // the stored history is the record: show it, with this run's footer kept under the last answer
      const last = live.value
      history.value.push({ role: 'assistant', content: last.text, run: r.run })
      live.value = { ...last, text: '', reasoning: '', notes: [], tools: [] }
    }
  } catch (e) {
    fail(e)
  } finally {
    busy.value = false
    runId.value = ''
    refresh()
    toBottom()
    // a steering note that did not cut the reply goes next, before anything queued
    const note = steer.value
    steer.value = null
    if (note) queue.value.unshift({ session: note.session, text: note.text })
    nextTick(drainQueue)
  }
}

async function answer(a: Approval, allow: boolean) {
  try {
    await misty.approve(a.approval, allow)
    pending.value = pending.value.filter((x) => x.approval !== a.approval)
  } catch (e) {
    fail(e)
  }
}

// ---- rating a reply: the owner's verdict on it (src/misty/feedback.rs) -------------------------------------------------
/** The run whose reply is being corrected (the correction box is open under it). */
const fixing = ref('')
const fix = ref('')

async function rate(t: Turn, label: Label, correction?: string) {
  if (!t.run) return
  try {
    await misty.rate(t.run, label, correction || undefined)
    t.rated = label
    if (fixing.value === t.run) {
      fixing.value = ''
      fix.value = ''
    }
  } catch (e) {
    fail(e)
  }
}

function startFix(t: Turn) {
  if (!t.run) return
  fixing.value = t.run
  fix.value = ''
}

async function stop() {
  stopped = true
  if (runId.value) {
    try {
      await misty.cancel(runId.value)
    } catch (e) {
      fail(e)
    }
  }
}

onMounted(async () => {
  try {
    status.value = await misty.status()
  } catch (e) {
    fail(e)
  }
  try {
    envs.value = await misty.envs()
    scopeOk.value = true
  } catch (_) {
    scopeOk.value = false // a hub from before environments
  }
  lastScope()
  refresh()
})
onBeforeUnmount(() => {
  gone = true
  if (runId.value) misty.cancel(runId.value).catch(() => {})
})
</script>

<style scoped>
.layout { display: grid; grid-template-columns: 240px minmax(0, 1fr); gap: 14px; align-items: start; }
.filechips { display: flex; gap: 6px; flex-wrap: wrap; margin-bottom: 6px; }
.fchip { display: inline-flex; align-items: center; gap: 6px; padding: 2px 6px 2px 8px; border: 1px solid var(--border); border-radius: 8px; background: var(--panel-2); font-size: 0.85rem; }
.queued { list-style: none; margin: 0 0 6px; padding: 0; }
.queued li { display: flex; gap: 8px; align-items: center; }
.qtext { flex: 1 1 auto; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.sessions ul { list-style: none; padding: 0; margin: 8px 0 0; }
.sessions li { display: flex; align-items: center; gap: 4px; border-radius: 6px; }
.sessions li.on { background: var(--panel-2); }
.link { flex: 1 1 auto; text-align: left; background: none; border: 0; padding: 6px 8px; color: var(--text); display: flex; flex-direction: column; min-width: 0; }
.mini { background: none; border: 0; color: var(--muted); padding: 2px 6px; }
.chat { min-width: 0; }
.thread { min-height: 320px; max-height: calc(100vh - 460px); overflow-y: auto; }
.msg { margin-bottom: 14px; }
.msg > strong { display: inline-block; margin-bottom: 4px; font-size: 0.75rem; letter-spacing: 0.04em; text-transform: uppercase; color: var(--muted); }
.msg .text { white-space: pre-wrap; word-break: break-word; margin-top: 4px; border-radius: 10px; padding: 8px 12px; }
.msg.user .text { background: var(--panel-2); }
.msg.assistant .text { background: var(--bg-elevated); border: 1px solid var(--border); }
.notes { list-style: none; padding: 0; margin: 4px 0; }
.cites { margin: 6px 0 0 18px; }
.approval { border: 1px solid var(--warn); border-radius: 8px; padding: 10px 12px; margin-bottom: 14px; }
.approval-warning { margin: 8px 0; color: var(--warn); }
.args { white-space: pre-wrap; max-height: 200px; overflow: auto; margin: 6px 0; }
.compose textarea { margin-bottom: 8px; }
.rate { display: flex; flex-wrap: wrap; align-items: center; gap: 6px; margin-top: 6px; }
.fix { flex-basis: 100%; }
.fix textarea { width: 100%; margin: 6px 0; }
.scope { margin-bottom: 10px; }
.scope > * + * { margin-top: 8px; }
.scope .row { align-items: center; flex-wrap: wrap; gap: 8px; }
.folder { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; min-width: 0; }
.can { display: flex; flex-wrap: wrap; gap: 4px 14px; margin: 0; }
.field.inline { flex-direction: row; align-items: center; gap: 6px; }
@media (max-width: 760px) {
  .layout { grid-template-columns: 1fr; }
  .thread { max-height: none; }
}
</style>
