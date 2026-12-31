<template>
  <div class="page">
    <div class="row bar">
      <h2 class="grow">Sentinel</h2>
      <div class="row tabs" role="tablist">
        <button v-for="x in TABS" :key="x.id" class="btn" :class="{ primary: tab === x.id }" role="tab" :aria-selected="tab === x.id" @click="tab = x.id">{{ x.label }}</button>
      </div>
    </div>
    <p v-if="error" class="error-box" role="alert">{{ error }}</p>
    <p v-if="note" class="muted">{{ note }}</p>

    <!-- what happened -->
    <section v-if="tab === 'activity'">
      <form class="card" @submit.prevent="loadActivity(0)">
        <div class="row">
          <input v-model="f.kind" type="text" aria-label="kind" placeholder="kind (tool, approval, guard, table, quarantine, bridge)" style="width: 280px" />
          <input v-model="f.status" type="text" aria-label="status" placeholder="status" style="width: 110px" />
          <input v-model="f.q" type="text" aria-label="search" placeholder="text in the subject or details" class="grow" />
          <button class="btn primary">Filter</button>
        </div>
        <p v-if="summary" class="muted small">
          <span v-for="(n, k) in summary.by_kind" :key="k" class="chip" @click="f.kind = String(k); loadActivity(0)">{{ k }} {{ n }}</span>
        </p>
      </form>
      <div v-for="r in items" :key="r.id" class="card rec">
        <div class="row">
          <strong>{{ r.kind }}</strong>
          <span class="pill" :class="r.status">{{ r.status }}</span>
          <span class="muted">{{ r.actor }}</span>
          <span class="grow"></span>
          <span class="muted small">{{ when(r.ts_ms) }}</span>
        </div>
        <div class="subject">{{ r.subject }}</div>
        <div v-if="r.detail && Object.keys(r.detail).length" class="muted small mono">{{ JSON.stringify(r.detail) }}</div>
      </div>
      <p v-if="!items.length" class="muted">Nothing recorded for this filter.</p>
      <div class="row pager">
        <button class="btn" :disabled="offset === 0" @click="loadActivity(offset - size)">Newer</button>
        <span class="muted">{{ total ? `${offset + 1}-${Math.min(offset + size, total)} of ${total}` : '' }}</span>
        <button class="btn" :disabled="offset + size >= total" @click="loadActivity(offset + size)">Older</button>
      </div>
      <div class="row">
        <label class="row">delete records older than <input v-model.number="pruneDays" type="number" min="1" style="width: 70px" aria-label="days" /> days</label>
        <button class="btn danger" :disabled="!pruneDays" @click="prune">Delete them</button>
      </div>
    </section>

    <!-- would this command be allowed -->
    <section v-if="tab === 'guard'">
      <form class="card" @submit.prevent="check">
        <h3>Judge a command without running it</h3>
        <p class="muted small">
          The same rules Misty's command tool is held to: deleting a home folder or a drive root, credential folders, deleting outside the working folder, git and disk destruction, the registry, services, WSL, Docker volumes.
        </p>
        <textarea v-model="command" rows="2" class="wide mono" aria-label="command" placeholder="Remove-Item -Recurse -Force $HOME"></textarea>
        <div class="row">
          <select v-model="shell" aria-label="shell">
            <option value="auto">all rules</option>
            <option value="powershell">PowerShell</option>
            <option value="cmd">cmd</option>
            <option value="sh">sh</option>
          </select>
          <button class="btn primary" :disabled="!command.trim()">Check</button>
        </div>
      </form>
      <div v-if="verdict" class="card" :class="`v-${verdict.level}`">
        <h3>{{ verdict.level === 'ok' ? 'Nothing found' : verdict.level === 'warn' ? 'Warning: Misty would ask first' : 'Blocked: Misty would refuse it, whatever the policy' }}</h3>
        <ul v-if="verdict.risks.length" class="risks">
          <li v-for="k in verdict.risks" :key="k.rule + k.detail"><span class="pill" :class="k.level">{{ k.level }}</span> <span class="mono">{{ k.rule }}</span> {{ k.detail }}</li>
        </ul>
        <p v-if="verdict.workspace" class="muted small">Working folder: {{ verdict.workspace }}</p>
      </div>
    </section>

    <!-- files kept before an overwrite -->
    <section v-if="tab === 'quarantine'">
      <p class="muted">Before Misty replaces a file, the old content is kept here. Restore puts it back when nothing is there now; "Restore over what is there" keeps the file that is there now first, then puts the old one back.</p>
      <div v-for="k in kept" :key="k.id" class="card rec">
        <div class="row">
          <strong class="grow clip" :title="k.original_path">{{ k.original_path }}</strong>
          <span class="muted small">{{ k.bytes }} bytes &middot; {{ when(k.ts_ms) }}</span>
        </div>
        <div class="muted small">{{ k.reason }} &middot; <span class="mono">{{ k.sha256.slice(0, 12) }}</span></div>
        <div class="row">
          <button class="btn primary" @click="restore(k.id, false)">Restore</button>
          <button class="btn" @click="restore(k.id, true)">Restore over what is there</button>
          <button class="btn danger" @click="purge(k.id)">Delete this copy</button>
        </div>
      </div>
      <p v-if="!kept.length" class="muted">Nothing is kept.</p>
    </section>

    <section v-if="tab === 'telemetry'">
      <SentinelTelemetry />
    </section>

    <!-- the AgentSentinel daemon -->
    <section v-if="tab === 'bridge'">
      <div class="card">
        <h3>AgentSentinel daemon</h3>
        <p class="muted small">
          Traces of every model call, and the verdicts of finished round tables, are pushed to your AgentSentinel daemon's insight ingest (<span class="mono">/api/v1/telemetry</span>). The daemon stays AgentSentinel's; this only sends.
        </p>
        <form @submit.prevent="saveConfig">
          <div class="row">
            <input v-model="cfg.url" type="text" aria-label="daemon address" placeholder="http://127.0.0.1:8080" class="grow" />
            <input v-model="cfg.token" type="password" aria-label="daemon token" :placeholder="status?.config.token_set ? `token set (${status.config.token_source}); type to replace` : 'bearer token'" autocomplete="off" style="width: 260px" />
          </div>
          <div class="row">
            <label class="row"><input v-model="cfg.auto" type="checkbox" /> send by itself, every few seconds</label>
            <label class="row"><input v-model="cfg.send_text" type="checkbox" /> include prompts, answers and reasoning</label>
            <span class="grow"></span>
            <button class="btn primary" :disabled="!cfg.url.trim()">Save</button>
          </div>
        </form>
        <div class="row">
          <button class="btn" :disabled="!status?.config.url" @click="testBridge">Test connection</button>
          <button class="btn" :disabled="!status?.config.url" @click="pushNow">Send what is new now</button>
        </div>
      </div>
      <div v-if="status" class="card">
        <h3>What was sent</h3>
        <p>{{ status.total_sent }} records sent, {{ status.total_refused }} refused by the daemon. Last success: {{ status.last_ok_ms ? when(status.last_ok_ms) : 'never' }}.</p>
        <p v-if="status.last_error" class="error-box" role="alert">{{ status.last_error }}</p>
      </div>
    </section>
  </div>
</template>

<script setup lang="ts">
import { onMounted, reactive, ref, watch } from 'vue'
import { call } from '@/transport'
import SentinelTelemetry from '@/components/SentinelTelemetry.vue'

const TABS = [
  { id: 'activity', label: 'Activity' },
  { id: 'guard', label: 'Command check' },
  { id: 'quarantine', label: 'Kept files' },
  { id: 'bridge', label: 'AgentSentinel' },
  { id: 'telemetry', label: 'Telemetry' },
] as const
type TabId = (typeof TABS)[number]['id']

const tab = ref<TabId>('activity')
const error = ref('')
const note = ref('')
const fail = (e: any) => (error.value = e?.message || String(e))
const when = (ms: number) => new Date(ms).toLocaleString()

// activity
const f = reactive({ kind: '', status: '', q: '' })
const items = ref<any[]>([])
const total = ref(0)
const offset = ref(0)
const size = 25
const summary = ref<{ by_kind: Record<string, number> } | null>(null)
const pruneDays = ref(30)

async function loadActivity(from = 0) {
  error.value = ''
  offset.value = Math.max(0, from)
  try {
    const args: Record<string, unknown> = { limit: size, offset: offset.value }
    for (const [k, v] of Object.entries(f)) if (v.trim()) args[k] = v.trim()
    const r = await call('sentinel.activity', args)
    items.value = r.items
    total.value = r.total
    summary.value = r.summary
  } catch (e) {
    fail(e)
  }
}

async function prune() {
  try {
    const r = await call('sentinel.activity.prune', { days: pruneDays.value })
    note.value = `${r.deleted} record(s) deleted.`
    await loadActivity(0)
  } catch (e) {
    fail(e)
  }
}

// command check
const command = ref('')
const shell = ref('auto')
const verdict = ref<{ level: 'ok' | 'warn' | 'block'; risks: { level: string; rule: string; detail: string }[]; workspace: string | null } | null>(null)
async function check() {
  error.value = ''
  try {
    verdict.value = await call('sentinel.check', { command: command.value, shell: shell.value })
  } catch (e) {
    fail(e)
  }
}

// kept files
const kept = ref<any[]>([])
async function loadKept() {
  try {
    kept.value = (await call('sentinel.quarantine.list', {})).items
  } catch (e) {
    fail(e)
  }
}
async function restore(id: string, overwrite: boolean) {
  error.value = ''
  try {
    const r = await call('sentinel.quarantine.restore', { id, overwrite })
    note.value = `Restored to ${r.restored_to}.`
    await loadKept()
  } catch (e) {
    fail(e)
  }
}
async function purge(id: string) {
  try {
    await call('sentinel.quarantine.purge', { id })
    note.value = 'Deleted.'
    await loadKept()
  } catch (e) {
    fail(e)
  }
}

// bridge
const status = ref<any>(null)
const cfg = reactive({ url: '', token: '', auto: false, send_text: false })
async function loadBridge() {
  try {
    status.value = await call('sentinel.bridge.status', {})
    const c = status.value.config
    Object.assign(cfg, { url: c.url, token: '', auto: c.auto, send_text: c.send_text })
  } catch (e) {
    fail(e)
  }
}
async function saveConfig() {
  error.value = ''
  try {
    const a: Record<string, unknown> = { url: cfg.url.trim(), auto: cfg.auto, send_text: cfg.send_text }
    if (cfg.token) a.token = cfg.token // never sent empty: that would erase the stored one
    await call('sentinel.config.set', a)
    note.value = 'Saved.'
    await loadBridge()
  } catch (e) {
    fail(e)
  }
}
async function testBridge() {
  error.value = ''
  try {
    const r = await call('sentinel.bridge.test', {})
    note.value = `The daemon answered: ${JSON.stringify(r)}`
  } catch (e) {
    fail(e)
  }
}
async function pushNow() {
  error.value = ''
  try {
    const r = await call('sentinel.bridge.push', {})
    note.value = `Sent ${r.sent} (${r.traces} traces, ${r.tables} tables), ${r.skipped_already_sent} already sent.`
    await loadBridge()
  } catch (e) {
    fail(e)
  }
}

watch(tab, (t) => {
  error.value = ''
  note.value = ''
  if (t === 'activity') loadActivity(0)
  if (t === 'quarantine') loadKept()
  if (t === 'bridge') loadBridge()
})
onMounted(() => loadActivity(0))
</script>

<style scoped>
.bar { margin-bottom: 10px; }
.small { font-size: 0.8rem; }
.wide { width: 100%; margin-bottom: 8px; }
.rec { margin-bottom: 8px; }
.subject { overflow-wrap: anywhere; }
.clip { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.pager { justify-content: center; margin: 12px 0; }
.chip { display: inline-block; margin: 2px 6px 2px 0; padding: 1px 8px; border: 1px solid var(--border); border-radius: 999px; cursor: pointer; }
.risks { margin: 0; padding-left: 18px; }
.v-block { border-color: var(--bad); }
.v-warn { border-color: var(--warn); }
.v-ok { border-color: var(--good); }
.pill.block { color: var(--bad); }
.pill.warn { color: var(--warn); }
</style>
