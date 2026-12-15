<template>
  <div class="page">
    <AgentsBar />
    <p v-if="error" class="error-box" role="alert">{{ error }}</p>
    <p v-if="message" class="muted small" role="status">{{ message }}</p>

    <section class="card" aria-label="Queue">
      <div class="row">
        <h3 class="grow">Queue</h3>
        <span v-if="status" class="pill" :class="status.paused ? 'warn' : 'good'">{{ status.paused ? 'paused' : 'not paused' }}</span>
        <button v-if="status && !status.paused" class="btn" type="button" :disabled="busy" @click="queue('task.pause', 'The queue is paused. Running tasks finish; nothing new starts.')">Pause queue</button>
        <button v-else class="btn" type="button" :disabled="busy" @click="queue('task.resume', 'The queue is running again.')">Resume queue</button>
      </div>
      <p class="muted small">Pausing stops new tasks from starting. It applies to the whole queue, not to one task.</p>
      <p v-if="status" class="small">
        <span v-for="(n, s) in status.tasks" :key="s" class="chip pill" :class="s">{{ s }} {{ n }}</span>
        <span v-if="!Object.keys(status.tasks).length" class="muted">No tasks yet.</span>
      </p>
    </section>

    <section class="card" aria-label="Tasks">
      <div class="row">
        <label class="field">State
          <select v-model="filter.state" aria-label="State" @change="load">
            <option value="">all</option>
            <option v-for="s in TASK_STATES" :key="s" :value="s">{{ s }}: {{ stateText(s) }}</option>
          </select>
        </label>
        <label class="field">Project
          <input v-model="filter.project" type="text" aria-label="Project" placeholder="all projects" @change="load" />
        </label>
        <button class="btn" type="button" :disabled="busy" @click="load">Reload</button>
      </div>
      <div class="tablewrap">
        <table class="terms">
          <thead><tr><th>Task</th><th>Project</th><th>State</th><th>Tries</th><th>Lane</th><th>What</th></tr></thead>
          <tbody>
            <tr v-for="t in tasks" :key="t.id" :class="{ picked: open === t.id }">
              <td><button class="btn" type="button" :aria-expanded="open === t.id" @click="show(t.id)">{{ t.id }}</button></td>
              <td>{{ t.project }}</td>
              <td><span class="pill" :class="t.state">{{ t.state }}</span></td>
              <td>{{ t.attempts }} / {{ t.max_attempts }}</td>
              <td>{{ t.lane || '-' }}</td>
              <td class="small">{{ t.brief }}<span v-if="t.reason" class="muted"> ({{ t.reason }})</span></td>
            </tr>
          </tbody>
        </table>
      </div>
      <p v-if="!tasks.length" class="muted">No tasks for this filter.</p>
    </section>

    <section v-if="detail" class="card" aria-label="Task detail">
      <div class="row">
        <h3 class="grow">{{ detail.row.id }}: {{ stateText(detail.row.state) }}</h3>
        <button class="btn primary" type="button" :disabled="busy || !canApprove(detail.row)" :title="canApprove(detail.row) ? '' : 'Only a task waiting for your approval can be approved'" @click="act('task.approve', 'Approved. The stored result is published; the agent does not run again.')">Approve flagged paths</button>
        <button class="btn" type="button" :disabled="busy || !canRetry(detail.row)" @click="act('task.retry', 'Queued again.')">Retry</button>
        <button class="btn danger" type="button" :disabled="busy || !canCancel(detail.row)" @click="act('task.cancel', 'Cancelled.')">Cancel task</button>
      </div>
      <p class="muted small">{{ detail.row.brief }}</p>
      <dl class="kv">
        <dt>Project</dt><dd>{{ detail.row.project }}</dd>
        <dt>Lane and provider</dt><dd>{{ detail.row.lane || '-' }} / {{ detail.row.provider || '-' }}</dd>
        <dt>Attempts</dt><dd>{{ detail.row.attempts }} of {{ detail.row.max_attempts }}</dd>
        <dt v-if="detail.row.reason">Why it is waiting</dt><dd v-if="detail.row.reason">{{ detail.row.reason }}</dd>
      </dl>
      <h4>Result bundle</h4>
      <p v-if="!bundle" class="muted">Loading...</p>
      <template v-else>
        <p>
          <span class="pill" :class="bundle.bundle.present ? 'good' : ''">{{ bundle.bundle.present ? `bundle kept, ${bytes(bundle.bundle.bytes)}` : 'no bundle' }}</span>
          <span class="pill" :class="bundle.published ? 'good' : ''">{{ bundle.published ? 'published' : 'not published' }}</span>
          <span v-if="bundle.flagged.length" class="pill" :class="bundle.approved ? 'good' : 'warn'">{{ bundle.approved ? 'flagged paths approved' : 'flagged paths wait for you' }}</span>
        </p>
        <p v-if="bundle.not_published_because" class="muted small">Not published because: {{ bundle.not_published_because }}</p>
        <div class="split">
          <div><h5>Changed</h5><ul class="paths"><li v-for="p in bundle.changed" :key="p" class="mono small">{{ p }}</li></ul><p v-if="!bundle.changed.length" class="muted small">Nothing.</p></div>
          <div><h5>Flagged (CI, hooks, agent rules, scripts)</h5><ul class="paths"><li v-for="p in bundle.flagged" :key="p" class="mono small">{{ p }}</li></ul><p v-if="!bundle.flagged.length" class="muted small">Nothing.</p></div>
        </div>
        <div v-if="bundle.out_of_scope.length"><h5>Outside the task's scope</h5><ul class="paths"><li v-for="p in bundle.out_of_scope" :key="p" class="mono small">{{ p }}</li></ul></div>
      </template>
      <template v-if="detail.report"><h4>Report</h4><pre class="mono small report">{{ detail.report }}</pre></template>
      <details v-if="detail.result"><summary>What the last attempt reported</summary><pre class="mono small">{{ JSON.stringify(detail.result, null, 2) }}</pre></details>
    </section>

    <form class="card" aria-label="New task" @submit.prevent="submit">
      <h3>Queue a new task</h3>
      <p class="muted small">The project decides which lanes and providers may be used. If the orchestrator is off, the hub refuses the task.</p>
      <div class="row">
        <label class="field">Project<input v-model="form.project" type="text" aria-label="New task project" required /></label>
        <label class="field">Lane (optional)<input v-model="form.lane" type="text" aria-label="New task lane" /></label>
      </div>
      <label class="field">What the agent should do
        <textarea v-model="form.brief" rows="3" aria-label="New task brief" required></textarea>
      </label>
      <label class="field">Checks to run afterwards (one command per line, optional)
        <textarea v-model="form.verify" rows="2" aria-label="New task checks"></textarea>
      </label>
      <button class="btn primary" type="submit" :disabled="busy || !form.project.trim() || !form.brief.trim()">Queue task</button>
    </form>
  </div>
</template>

<script setup lang="ts">
import { onMounted, reactive, ref } from 'vue'
import AgentsBar from '@/components/AgentsBar.vue'
import { call } from '@/transport'
import {
  TASK_STATES, bytes, canApprove, canCancel, canRetry, explain, lines, stateText,
  type AgentsStatus, type Bundle, type TaskRow,
} from '@/agents'

const tasks = ref<TaskRow[]>([])
const status = ref<AgentsStatus | null>(null)
const filter = reactive({ state: '', project: '' })
const open = ref('')
const detail = ref<{ row: TaskRow; report: string | null; result: unknown } | null>(null)
const bundle = ref<Bundle | null>(null)
const error = ref('')
const message = ref('')
const busy = ref(false)
const form = reactive({ project: '', lane: '', brief: '', verify: '' })

async function guard<T>(fn: () => Promise<T>, done = ''): Promise<T | undefined> {
  busy.value = true
  error.value = ''
  message.value = ''
  try {
    const r = await fn()
    message.value = done
    return r
  } catch (e) {
    error.value = explain(e)
    return undefined
  } finally {
    busy.value = false
  }
}

async function load() {
  await guard(async () => {
    const args: Record<string, unknown> = {}
    if (filter.state) args.state = filter.state
    if (filter.project.trim()) args.project = filter.project.trim()
    tasks.value = (await call('task.list', args)).tasks as TaskRow[]
    status.value = (await call('agents.status')) as AgentsStatus
  })
}

async function show(id: string) {
  open.value = id
  bundle.value = null
  await guard(async () => {
    const got = await call('task.get', { id })
    const e = got.task
    const row: TaskRow = {
      id, project: e.task?.project ?? '', state: e.state, attempts: e.attempts ?? 0, max_attempts: e.task?.max_attempts ?? 0,
      lane: e.lane ?? null, provider: e.provider ?? null, reason: e.reason ?? null, brief: e.task?.brief ?? '',
    }
    detail.value = { row, report: e.report ?? null, result: got.result ?? null }
    bundle.value = (await call('task.bundle', { id })) as Bundle
  })
}

async function act(op: string, done: string) {
  if (!open.value) return
  const ok = await guard(() => call(op, { id: open.value }), done)
  if (ok === undefined) return
  await load()
  await show(open.value)
  message.value = done
}

async function queue(op: string, done: string) {
  if ((await guard(() => call(op, {}), done)) === undefined) return
  await load()
  message.value = done
}

async function submit() {
  const args: Record<string, unknown> = { project: form.project.trim(), brief: form.brief.trim() }
  if (form.lane.trim()) args.lane = form.lane.trim()
  if (lines(form.verify).length) args.verify = lines(form.verify)
  const r = await guard(() => call('task.submit', args), 'The task is queued.')
  if (r === undefined) return
  form.brief = ''
  form.verify = ''
  await load()
  message.value = `The task ${r.id} is queued (${r.state}).`
}

onMounted(load)
</script>

<style scoped>
.picked { background: var(--panel-2); }
.report { white-space: pre-wrap; }
.paths { margin: 0; padding-left: 1.1rem; }
</style>
