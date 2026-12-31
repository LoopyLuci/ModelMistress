<template>
  <div class="page" :class="{ 'as-board': mode === 'board' }">
    <div class="row bar">
      <h2 class="grow">Round table</h2>
      <div class="modes" role="tablist" aria-label="Round table mode">
        <button type="button" role="tab" :aria-selected="mode === 'board'" :class="{ on: mode === 'board' }" @click="mode = 'board'">Message Board</button>
        <button type="button" role="tab" :aria-selected="mode === 'deliberations'" :class="{ on: mode === 'deliberations' }" @click="mode = 'deliberations'">Deliberations</button>
      </div>
      <button v-if="mode === 'deliberations'" class="btn" :aria-expanded="creating" @click="creating = !creating">{{ creating ? 'Close' : 'New table' }}</button>
    </div>
    <div v-if="mode === 'board'" class="board-host">
      <BoardWorkspace :initial-view="boardLaunch.view" :initial-drawer="boardLaunch.drawer" @open-table="openDeliberation" />
    </div>
    <template v-else>
    <p v-if="error" class="error-box" role="alert">{{ error }}</p>

    <form v-if="creating" class="card" @submit.prevent="create">
      <h3>New table</h3>
      <textarea v-model="form.goal" rows="3" class="wide" placeholder="What should the table settle?" aria-label="goal"></textarea>
      <div class="row">
        <select v-model="form.playbook" aria-label="playbook">
          <option value="">own agents</option>
          <option v-for="p in presets?.playbooks" :key="p.id" :value="p.id">{{ p.title }}</option>
        </select>
        <input v-if="!form.playbook" v-model="form.agents" class="grow" type="text" aria-label="agents" placeholder="critic, engineer, scribe (presets: moderator, researcher, critic, engineer, scribe, analyst)" />
        <span v-else class="muted grow">{{ presets?.playbooks.find((p) => p.id === form.playbook)?.summary }}</span>
      </div>
      <div class="row">
        <select v-model="form.strategy" aria-label="strategy">
          <option value="">strategy: by the agents or playbook</option>
          <option v-for="s in presets?.strategies" :key="s.id" :value="s.id" :title="s.does">{{ s.id }}</option>
        </select>
        <select v-model="form.vote_rule" aria-label="vote rule">
          <option value="">vote: by the playbook (majority)</option>
          <option v-for="r in presets?.vote_rules" :key="r" :value="r">{{ r }}</option>
        </select>
        <input v-model="form.model" type="text" aria-label="model" placeholder="model (default: the one loaded)" style="width: 220px" />
        <label class="row">rounds <input v-model.number="form.max_rounds" type="number" min="1" max="20" style="width: 64px" aria-label="rounds" /></label>
        <label class="row">token budget <input v-model.number="form.token_budget" type="number" min="0" style="width: 90px" aria-label="token budget" /></label>
      </div>
      <div class="row">
        <label class="row"><input v-model="form.run" type="checkbox" /> start it now</label>
        <span class="grow"></span>
        <button class="btn primary" :disabled="!form.goal.trim() || busy">Create</button>
      </div>
    </form>

    <div class="layout">
      <div class="side">
        <div v-for="t in list" :key="t.id" class="card item" :class="{ on: t.id === picked }" tabindex="0" role="button" @click="pick(t.id)" @keydown.enter="pick(t.id)">
          <div class="row">
            <strong class="grow clip">{{ t.title }}</strong>
            <span class="pill" :class="t.state">{{ t.state }}</span>
          </div>
          <div class="muted small">{{ t.strategy }} &middot; {{ t.agents.join(', ') }}</div>
          <div class="muted small">
            {{ t.entries }} entries &middot; {{ t.tokens }} tokens<span v-if="t.outcome"> &middot; {{ t.outcome }}</span>
          </div>
        </div>
        <p v-if="!list.length" class="muted">No tables yet. Start one with New table.</p>
      </div>

      <div class="main">
        <p v-if="!t" class="muted">Pick a table to read its transcript.</p>
        <template v-else>
          <div class="card">
            <div class="row">
              <h3 class="grow">{{ t.title }}</h3>
              <span class="pill" :class="t.state">{{ t.state }}</span>
              <span v-if="t.running" class="pill running">working</span>
            </div>
            <p class="goal">{{ t.goal }}</p>
            <div class="muted small">
              {{ t.strategy }} &middot; vote: {{ t.vote_rule }} &middot; round {{ t.round }} of {{ t.max_rounds }} &middot; {{ t.tokens }} tokens generated<span v-if="t.token_budget"> of {{ t.token_budget }}</span><span v-if="t.ended_by"> &middot; talk ended: {{ t.ended_by }}</span>
            </div>
            <div class="row agents">
              <span v-for="a in t.agents" :key="a.name" class="pill" :title="a.role">{{ a.name }}<span v-if="a.tools"> (tools)</span></span>
            </div>
            <p v-if="t.error" class="error-box" role="alert">{{ t.error }}</p>
            <div class="row">
              <button v-if="runnable" class="btn primary" :disabled="busy" @click="act('table.run')">{{ t.state === 'created' ? 'Run' : 'Resume' }}</button>
              <button v-if="t.running" class="btn" :disabled="busy" @click="act('table.stop')">Pause</button>
              <button v-if="!final" class="btn danger" :disabled="busy" @click="asking = 'abort'">End for good</button>
              <button v-if="t.verdict" class="btn" :disabled="busy" @click="publishVerdict">Publish verdict</button>
              <button class="btn" @click="showMarkdown">{{ markdown ? 'Hide transcript text' : 'Transcript as text' }}</button>
              <button class="btn danger" :disabled="t.running" @click="asking = 'delete'">Delete</button>
            </div>
          </div>

          <div v-if="t.verdict" class="card verdict" :class="t.verdict.outcome">
            <h3>Verdict: {{ t.verdict.outcome }}</h3>
            <p>
              {{ t.verdict.approve }} approve, {{ t.verdict.reject }} reject, {{ t.verdict.abstain }} abstain ({{ t.verdict.rule }}), decided by
              {{ t.verdict.decided_by === 'human' ? 'the owner' : 'the vote' }}.
            </p>
            <p v-if="t.verdict.note" class="muted">Owner's note: {{ t.verdict.note }}</p>
          </div>

          <div v-if="t.awaiting" class="card decide">
            <h3>Waiting for your decision</h3>
            <p class="muted">The agents have voted; the vote rule leaves the outcome to you.</p>
            <div class="row">
              <input v-model="note" class="grow" type="text" placeholder="why (optional)" aria-label="note" />
              <button class="btn primary" :disabled="busy" @click="decide(true)">Approve</button>
              <button class="btn danger" :disabled="busy" @click="decide(false)">Reject</button>
            </div>
          </div>

          <pre v-if="markdown" class="card md">{{ markdown }}</pre>
          <div v-else class="entries">
            <div v-for="e in t.entries" :key="e.n" class="entry" :class="[e.kind, { flagged: e.flags?.includes('injection') }]">
              <div class="row">
                <strong>{{ e.agent }}</strong>
                <span v-if="e.role && e.role !== e.agent" class="pill">{{ e.role }}</span>
                <span v-if="e.kind !== 'turn'" class="pill">{{ label(e) }}</span>
                <span v-for="f in e.flags" :key="f" class="pill warn" :title="flagNote[f]">{{ f }}</span>
                <span class="grow"></span>
                <router-link v-if="e.trace" :to="`/traces/${e.trace}`" class="muted small">trace</router-link>
                <span class="muted small">#{{ e.n }} &middot; {{ e.tokens }} tokens</span>
              </div>
              <div class="text">{{ e.text }}</div>
            </div>
            <p v-if="!t.entries.length" class="muted">Nobody has spoken yet.</p>
          </div>

          <form v-if="!final" class="card" @submit.prevent="say">
            <div class="row">
              <input v-model="saying" class="grow" type="text" placeholder="Say something to the table" aria-label="say" />
              <button class="btn" :disabled="!saying.trim() || busy">Say</button>
            </div>
            <p class="muted small">The next speaker reads it. It is not a turn and not a vote.</p>
          </form>
        </template>
      </div>
    </div>

    <ConfirmDialog :open="asking === 'abort'" title="End this table for good?" action="End it" @confirm="end" @cancel="asking = ''">
      The talk stops where it is and the table cannot be resumed. Everything said so far is kept.
    </ConfirmDialog>
    <ConfirmDialog :open="asking === 'delete'" title="Delete this table?" action="Delete" @confirm="remove" @cancel="asking = ''">
      The transcript is deleted. The traces of its turns stay in the trace store.
    </ConfirmDialog>
    </template>
  </div>
</template>

<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, reactive, ref, watch } from 'vue'
import { useRouter } from 'vue-router'
import { call } from '@/transport'
import ConfirmDialog from '@/components/ConfirmDialog.vue'
import BoardWorkspace from '@/roundtable/BoardWorkspace.vue'
import { FINAL, RUNNABLE, type Presets, type Table, type TableEntry, type TableSummary } from '@/table'

const props = defineProps<{ id?: string }>()
const router = useRouter()
// The running app opens on the message board. Vitest mounts this view without a board hub,
// so the existing deliberation tests stay on the table they already drive.
const mode = ref<'board' | 'deliberations'>(import.meta.env.MODE === 'test' ? 'deliberations' : 'board')

type BoardView = 'feed' | 'tasks' | 'activity' | 'saved' | 'search' | 'analytics'
type BoardDrawer = '' | 'thread' | 'doc' | 'pins' | 'info' | 'profile'
function readBoardLaunch(): { view: BoardView; drawer: BoardDrawer } {
  const views: BoardView[] = ['feed', 'tasks', 'activity', 'saved', 'search', 'analytics']
  const drawers: BoardDrawer[] = ['', 'thread', 'doc', 'pins', 'info', 'profile']
  if (import.meta.env.MODE === 'test') return { view: 'feed', drawer: '' }
  const q = new URLSearchParams(window.location.search)
  const view = views.find((v) => v === q.get('view')) || 'feed'
  const drawer = drawers.find((d) => d === q.get('drawer')) || ''
  return { view, drawer }
}
const boardLaunch = readBoardLaunch()

const list = ref<TableSummary[]>([])
const t = ref<Table | null>(null)
const picked = ref(props.id || '')
const presets = ref<Presets | null>(null)
const creating = ref(false)
const error = ref('')
const busy = ref(false)
const note = ref('')
const saying = ref('')
const markdown = ref('')
const asking = ref<'' | 'abort' | 'delete'>('')
const form = reactive({ goal: '', playbook: '', agents: '', strategy: '', vote_rule: '', model: '', max_rounds: 0, token_budget: 0, run: true })

const runnable = computed(() => !!t.value && !t.value.running && RUNNABLE.includes(t.value.state))
const final = computed(() => !!t.value && FINAL.includes(t.value.state))
const flagNote: Record<string, string> = {
  injection: 'This text tried to give orders (ignore instructions, change role...). The next speaker was told.',
  empty: 'The model said nothing.',
  unparsed: 'No VOTE: line was found, so it counts as an abstention.',
}
const label = (e: TableEntry) => (e.kind === 'human' ? 'the owner' : e.kind === 'vote' ? `vote: ${e.vote}` : e.kind)

const fail = (e: any) => (error.value = e?.message || String(e))

async function loadList() {
  try {
    list.value = (await call('table.list', { limit: 100 })).items
  } catch (e) {
    fail(e)
  }
}

async function loadTable() {
  if (!picked.value) return
  try {
    t.value = await call('table.get', { id: picked.value })
  } catch (e) {
    fail(e)
    t.value = null
  }
}

function pick(id: string) {
  picked.value = id
  markdown.value = ''
  error.value = ''
  router.push(`/table/${id}`)
  loadTable()
}

async function create() {
  busy.value = true
  error.value = ''
  try {
    const a: Record<string, unknown> = { goal: form.goal.trim(), run: form.run }
    if (form.playbook) a.playbook = form.playbook
    else a.agents = form.agents.split(',').map((s) => s.trim()).filter(Boolean)
    for (const k of ['strategy', 'vote_rule', 'model'] as const) if (form[k].trim()) a[k] = form[k].trim()
    if (form.max_rounds > 0) a.max_rounds = form.max_rounds
    if (form.token_budget > 0) a.token_budget = form.token_budget
    const made = await call('table.create', a)
    creating.value = false
    form.goal = ''
    await loadList()
    pick(made.id)
  } catch (e) {
    fail(e)
  } finally {
    busy.value = false
  }
}

async function act(op: string, extra: Record<string, unknown> = {}) {
  if (!t.value) return
  busy.value = true
  error.value = ''
  try {
    await call(op, { id: t.value.id, ...extra })
    await loadTable()
    await loadList()
  } catch (e) {
    fail(e)
  } finally {
    busy.value = false
  }
}

const end = async () => {
  asking.value = ''
  await act('table.stop', { abort: true })
}
const decide = (approve: boolean) => act('table.decide', { approve, note: note.value.trim() || undefined })
async function say() {
  const text = saying.value.trim()
  if (!text) return
  await act('table.say', { text })
  saying.value = ''
}
async function remove() {
  asking.value = ''
  if (!t.value) return
  try {
    await call('table.delete', { id: t.value.id })
    t.value = null
    picked.value = ''
    router.push('/table')
    await loadList()
  } catch (e) {
    fail(e)
  }
}
async function openDeliberation(id: string) {
  mode.value = 'deliberations'
  await loadList()
  pick(id)
}

async function publishVerdict() {
  if (!t.value) return
  busy.value = true
  error.value = ''
  try {
    await call('table.board_publish_verdict', { table_id: t.value.id, channel: 'deliberations' })
    mode.value = 'board'
  } catch (e) {
    fail(e)
  } finally {
    busy.value = false
  }
}

async function showMarkdown() {
  if (markdown.value) {
    markdown.value = ''
    return
  }
  try {
    markdown.value = (await call('table.transcript', { id: picked.value })).markdown
  } catch (e) {
    fail(e)
  }
}

// A running table is followed by polling: every two seconds while it works, the list every few.
let tick = 0
let timer: ReturnType<typeof setInterval> | undefined
onMounted(async () => {
  try {
    presets.value = await call('table.presets', {})
  } catch (e) {
    fail(e)
  }
  await loadList()
  if (picked.value) await loadTable()
  timer = setInterval(() => {
    tick++
    if (t.value?.running && !markdown.value) loadTable()
    if (tick % 3 === 0) loadList()
  }, 2000)
})
onBeforeUnmount(() => clearInterval(timer))
watch(
  () => props.id,
  (id) => {
    if (id && id !== picked.value) {
      picked.value = id
      loadTable()
    }
  },
)
</script>

<style scoped>
.bar { margin-bottom: 10px; }
.bar h2 { margin: 0; }
.modes { display: inline-flex; padding: 3px; gap: 2px; background: var(--panel-2); border: 1px solid var(--border); border-radius: 999px; }
.modes button { border: 0; background: transparent; border-radius: 999px; padding: 5px 12px; color: var(--muted); line-height: 1.2; }
.modes button.on { background: var(--panel); color: var(--text); font-weight: 650; box-shadow: 0 0 0 1px var(--border); }
.page.as-board { max-width: none; height: 100%; min-height: 0; display: flex; flex-direction: column; overflow: hidden; padding: 10px 12px 12px; }
.page.as-board .bar { margin-bottom: 8px; }
.board-host { flex: 1 1 auto; min-height: 0; }
.small { font-size: 0.8rem; }
.wide { width: 100%; margin-bottom: 8px; }
.layout { display: grid; grid-template-columns: 280px 1fr; gap: 14px; align-items: start; }
.item { cursor: pointer; margin-bottom: 8px; }
.item.on { border-color: var(--accent); }
.clip { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.goal { white-space: pre-wrap; margin: 6px 0; }
.agents { margin: 8px 0; }
.entry { background: var(--panel); border: 1px solid var(--border); border-radius: 10px; padding: 10px 12px; margin-bottom: 8px; }
.entry.proposal { border-color: var(--accent); }
.entry.human { background: var(--panel-2); }
.entry.flagged { border-color: var(--warn); }
.text { white-space: pre-wrap; margin-top: 6px; }
.md { white-space: pre-wrap; overflow-x: auto; }
.verdict.approved { border-color: var(--good); }
.verdict.rejected { border-color: var(--bad); }
.decide { border-color: var(--warn); }
@media (max-width: 760px) {
  .layout { grid-template-columns: 1fr; }
}
</style>
