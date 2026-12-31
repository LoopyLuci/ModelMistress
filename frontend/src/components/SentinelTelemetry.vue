<template>
  <div class="tel">
    <div class="row bar">
      <div class="row tabs" role="tablist" aria-label="telemetry">
        <button v-for="m in MODES" :key="m.id" class="btn" role="tab" :aria-selected="mode === m.id" :class="{ primary: mode === m.id }" @click="mode = m.id">{{ m.label }}</button>
      </div>
      <span class="grow"></span>
      <span v-if="demo" class="pill">sample</span>
      <span v-else class="pill" :class="live">{{ live === 'live' ? 'live' : live === 'paused' ? 'paused' : 'connecting' }}</span>
      <button v-if="!demo" class="btn" @click="togglePause">{{ paused ? `Show ${held.length} new` : 'Pause' }}</button>
    </div>

    <p v-if="error" class="error-box" role="alert">{{ error }}</p>

    <form class="card filters" @submit.prevent="apply">
      <div class="row">
        <input v-model="draft.kind" type="text" aria-label="kind" placeholder="kind" />
        <input v-model="draft.agent" type="text" aria-label="agent" placeholder="agent" />
        <input v-model="draft.status" type="text" aria-label="status" placeholder="status" />
        <input v-model="draft.q" type="text" aria-label="telemetry search" placeholder="search" class="grow" />
        <button class="btn primary" type="submit">Filter</button>
      </div>
      <p class="muted small">
        <span v-if="status">{{ status.events }} stored · {{ status.dropped }} dropped · {{ status.write_errors }} write errors</span>
        <span v-else>{{ shown.length }} events</span>
        <span v-for="f in flags" :key="f.kind + f.name" class="pill warn">{{ f.kind }} {{ f.name }}</span>
      </p>
    </form>

    <div v-if="mode === 'stream'">
      <VirtualList v-if="shown.length" :items="shown" :item-height="78">
        <template #default="{ item }">
          <article class="card rec">
            <div class="row">
              <span class="pill" :class="item.status">{{ item.kind }}</span>
              <strong class="clip">{{ item.name }}</strong>
              <span class="muted">{{ item.agent_id }}</span>
              <span class="grow"></span>
              <span class="muted small">{{ item.duration_ms != null ? item.duration_ms + ' ms' : '' }}</span>
              <span class="muted small">{{ when(item.ts_wall_ms) }}</span>
            </div>
            <p v-if="item.body" class="muted small clip2">{{ item.body }}</p>
          </article>
        </template>
      </VirtualList>
      <p v-else class="muted">Nothing matches this filter.</p>
    </div>

    <div v-else-if="mode === 'trace'" class="card">
      <div class="row">
        <label class="muted small">trace
          <select v-model="traceId" aria-label="trace">
            <option v-for="id in traceIds" :key="id" :value="id">{{ id.slice(0, 12) }}</option>
          </select>
        </label>
      </div>
      <div v-for="b in bars" :key="b.seq" class="wf">
        <div class="wf-label clip" :style="{ paddingLeft: b.depth * 12 + 'px' }">{{ b.label }}</div>
        <div class="wf-track">
          <div class="wf-bar" :class="b.status" :style="{ marginLeft: b.left + '%', width: Math.min(b.width, 100 - b.left) + '%' }" :title="b.label"></div>
        </div>
      </div>
      <p v-if="!bars.length" class="muted">No events in this trace.</p>
    </div>

    <div v-else-if="mode === 'timeline'">
      <div v-for="group in groups" :key="group.agent" class="card">
        <h3>{{ group.agent }}</h3>
        <ol class="rail">
          <li v-for="e in group.items" :key="e.seq">
            <span class="pill" :class="e.status">{{ e.kind }}</span>
            <span>{{ e.name }}</span>
            <span class="muted small">{{ when(e.ts_wall_ms) }}</span>
          </li>
        </ol>
      </div>
      <p v-if="!groups.length" class="muted">No events for this filter.</p>
    </div>

    <div v-else-if="mode === 'roundtable'" class="card replay">
      <article v-for="e in round" :key="e.seq" class="turn">
        <div class="row">
          <strong>{{ e.agent_id }}</strong>
          <span class="pill" :class="e.kind.endsWith('verdict') ? 'ok' : e.kind.endsWith('escalation') ? 'warn' : ''">{{ e.kind.replace('roundtable.', '') }}</span>
          <span class="muted small">{{ e.session_id }}</span>
        </div>
        <p>{{ e.body || e.name }}</p>
      </article>
      <p v-if="!round.length" class="muted">No round-table events in this filter.</p>
    </div>

    <div v-else class="card">
      <h3>Events by kind</h3>
      <div v-for="r in rolls" :key="r.kind" class="roll">
        <div class="row">
          <span class="grow clip">{{ r.kind }}</span>
          <span class="muted small">{{ r.n }}</span>
        </div>
        <div class="wf-track"><div class="wf-bar ok" :style="{ width: barWidth(r.n) }"></div></div>
        <p v-if="r.prompt || r.completion" class="muted small">{{ r.prompt }} prompt tokens · {{ r.completion }} completion · ${{ r.cost.toFixed(4) }}</p>
      </div>
      <p v-if="!rolls.length" class="muted">No events to add up.</p>
    </div>
  </div>
</template>

<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, reactive, ref, watch } from 'vue'
import { call, sse } from '@/transport'
import VirtualList from '@/components/VirtualList.vue'
import { DEMO_EVENTS, matches, rollup, waterfall, type TelEvent } from '@/sentinel/demo'

const props = defineProps<{ demo?: boolean; panel?: string }>()
const MODES = [
  { id: 'stream', label: 'Stream' },
  { id: 'trace', label: 'Trace' },
  { id: 'timeline', label: 'Timeline' },
  { id: 'roundtable', label: 'Round table' },
  { id: 'rollups', label: 'Rollups' },
] as const
type Mode = (typeof MODES)[number]['id']

const mode = ref<Mode>('stream')
const demo = computed(() => !!props.demo)
const items = ref<TelEvent[]>([])
const status = ref<{ events: number; dropped: number; write_errors: number } | null>(null)
const flags = ref<{ kind: string; name: string }[]>([])
const error = ref('')
const paused = ref(false)
const held = ref<TelEvent[]>([])
const live = ref<'connecting' | 'live' | 'paused'>('connecting')
const draft = reactive({ kind: '', agent: '', status: '', q: '' })
const filter = reactive({ kind: '', agent: '', status: '', q: '' })
const traceId = ref('')
let stop: AbortController | null = null

const shown = computed(() => items.value.filter((e) => !e.audit && matches(e, filter)))
const traceIds = computed(() => [...new Set(shown.value.map((e) => e.trace_id))])
const traceEvents = computed(() => shown.value.filter((e) => e.trace_id === (traceId.value || traceIds.value[0])))
const bars = computed(() => waterfall(traceEvents.value))
const groups = computed(() => {
  const map = new Map<string, TelEvent[]>()
  for (const e of shown.value) {
    const list = map.get(e.agent_id) || []
    list.push(e)
    map.set(e.agent_id, list)
  }
  return [...map.entries()].map(([agent, list]) => ({ agent, items: list }))
})
const round = computed(() => shown.value.filter((e) => e.kind.startsWith('roundtable.')))
const rolls = computed(() => rollup(shown.value))
const maxN = computed(() => Math.max(1, ...rolls.value.map((r) => r.n)))

function barWidth(n: number) {
  return `${Math.max(2, (n / maxN.value) * 100)}%`
}
function when(ms: number) {
  try {
    return new Date(ms).toLocaleTimeString()
  } catch {
    return ''
  }
}
function apply() {
  filter.kind = draft.kind
  filter.agent = draft.agent
  filter.status = draft.status
  filter.q = draft.q
}
function push(ev: TelEvent) {
  if (ev.audit) return
  if (items.value.some((e) => e.seq === ev.seq)) return
  if (paused.value) {
    held.value.push(ev)
    return
  }
  items.value.push(ev)
  if (items.value.length > 2000) items.value.splice(0, items.value.length - 2000)
}
function togglePause() {
  paused.value = !paused.value
  live.value = paused.value ? 'paused' : 'live'
  if (!paused.value && held.value.length) {
    for (const e of held.value) push(e)
    held.value = []
  }
}

async function load() {
  if (demo.value) {
    items.value = DEMO_EVENTS.map((e) => ({ ...e }))
    status.value = { events: items.value.length, dropped: 0, write_errors: 0 }
    flags.value = [{ kind: 'side_effect', name: 'shell_run' }]
    live.value = 'live'
    return
  }
  error.value = ''
  try {
    const [page, st, an] = await Promise.all([
      call('sentinel.events', { limit: 200 }),
      call('sentinel.telemetry.status', {}),
      call('sentinel.anomalies', {}),
    ])
    items.value = (page.items || []).slice().reverse()
    status.value = st
    flags.value = an.flags || []
  } catch (e) {
    error.value = e instanceof Error ? e.message : String(e)
  }
}

watch(traceIds, (ids) => {
  if (!traceId.value || !ids.includes(traceId.value)) traceId.value = ids[0] || ''
}, { immediate: true })

watch(() => props.panel, (p) => {
  if (p && MODES.some((m) => m.id === p)) mode.value = p as Mode
}, { immediate: true })

onMounted(async () => {
  await load()
  if (demo.value) return
  stop = new AbortController()
  live.value = 'live'
  sse('/v1/sentinel/stream', null, (data) => {
    if (data && data.seq) push(data as TelEvent)
  }, stop.signal).catch((e) => {
    if (!stop?.signal.aborted) error.value = e instanceof Error ? e.message : String(e)
  })
})
onBeforeUnmount(() => stop?.abort())
</script>

<style scoped>
.bar { margin-bottom: 8px; }
.small { font-size: 0.8rem; }
.filters { margin-bottom: 10px; }
.rec { margin: 0 0 8px; padding: 10px 12px; }
.clip { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; max-width: 420px; }
.clip2 { overflow: hidden; display: -webkit-box; -webkit-line-clamp: 2; -webkit-box-orient: vertical; margin: 4px 0 0; }
.wf { display: grid; grid-template-columns: 220px 1fr; gap: 8px; align-items: center; margin: 4px 0; }
.wf-label { font-size: 0.78rem; color: var(--muted); }
.wf-track { height: 10px; background: var(--panel-2); border-radius: 999px; overflow: hidden; }
.wf-bar { height: 100%; background: var(--accent); border-radius: 999px; min-width: 2px; }
.wf-bar.error { background: var(--bad); }
.wf-bar.denied, .wf-bar.waiting { background: var(--warn); }
.wf-bar.ok { background: var(--accent); }
.rail { list-style: none; margin: 0; padding: 0 0 0 12px; border-left: 2px solid var(--border); }
.rail li { margin: 6px 0; display: flex; gap: 8px; align-items: center; }
.turn { padding: 8px 0; border-bottom: 1px solid var(--border); }
.turn p { margin: 4px 0 0; }
.roll { margin-bottom: 10px; }
.pill.warn { color: var(--warn); margin-left: 6px; }
</style>
