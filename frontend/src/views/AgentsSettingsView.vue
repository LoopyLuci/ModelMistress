<template>
  <div class="page">
    <AgentsBar :key="barKey" />
    <p v-if="error" class="error-box" role="alert">{{ error }}</p>
    <p v-if="message" class="muted small" role="status">{{ message }}</p>

    <div v-if="s" :key="shown">
      <section class="card" aria-label="Switches">
        <h3>Switches</h3>
        <label class="row"><input type="checkbox" :checked="s.enabled" :disabled="busy" aria-label="Orchestrator on" @change="set(['enabled'], chk($event))" />
          <strong>Orchestrator on</strong> <span class="muted small">Off by default. Off: no task is accepted and nothing runs. A task that was running is queued again when you switch it on.</span></label>
        <label class="row"><input type="checkbox" :checked="s.paused" :disabled="busy" aria-label="Queue paused" @change="set(['paused'], chk($event))" />
          <strong>Queue paused</strong> <span class="muted small">No new task starts; running ones finish.</span></label>
        <label class="row"><input type="checkbox" :checked="s.publish.enabled" :disabled="busy" aria-label="Publishing on" @change="set(['publish', 'enabled'], chk($event))" />
          <strong>Publishing on</strong> <span class="muted small">Off by default. On: a finished task's branch <span class="mono">agent/&lt;task-id&gt;</span> is pushed and a draft pull request opened. Off: the result stays on this machine as a bundle.</span></label>
        <label class="field">What a task does when it names no mode
          <select :value="s.default_mode" aria-label="Default mode" :disabled="busy" @change="set(['default_mode'], val($event))">
            <option v-for="m in MODES" :key="m.id" :value="m.id">{{ m.label }}: {{ m.what }}</option>
          </select>
        </label>
        <div class="row">
          <label class="row"><input type="checkbox" :checked="s.watchdog_secs != null" :disabled="busy" aria-label="Watchdog on" @change="set(['watchdog_secs'], chk($event) ? 300 : null)" />
            <strong>Watchdog</strong></label>
          <label v-if="s.watchdog_secs != null" class="field">Check every (seconds)
            <input type="number" min="1" :value="s.watchdog_secs" aria-label="Watchdog seconds" @change="setField({ path: ['watchdog_secs'], label: '', help: '', kind: 'int', min: 1 }, $event)" />
          </label>
        </div>
        <p class="muted small">The watchdog stops an attempt that has gone quiet. For now it is satisfied by the hub itself and the attempt is bounded by its time limit.</p>
      </section>

      <section class="card" aria-label="Sandbox">
        <h3>Sandbox</h3>
        <p class="muted small">Every attempt runs confined: no files but its own copy, and no network but the model route. An attempt starts only in a backend that passed its test; there is no unconfined choice.</p>
        <label class="field">Backend
          <select :value="s.sandbox.backend" aria-label="Sandbox backend" :disabled="busy" @change="setSandbox({ backend: val($event) })">
            <option v-for="b in BACKENDS" :key="b.id" :value="b.id">{{ b.label }}: {{ b.what }}</option>
          </select>
        </label>
        <p v-if="offered" class="muted small">This machine can offer: {{ offered.length ? offered.join(', ') : 'nothing' }}.</p>
        <div class="formgrid">
          <label class="field">WSL base image<input type="text" :value="s.sandbox.wsl_base ?? ''" aria-label="WSL base image" @change="setSandbox({ wsl_base: val($event).trim() || null })" /></label>
          <label class="field">Folder for the WSL throw-away distros<input type="text" :value="s.sandbox.wsl_root ?? ''" aria-label="WSL folder" @change="setSandbox({ wsl_root: val($event).trim() || null })" /></label>
        </div>
        <button class="btn" type="button" :disabled="busy" @click="probe">Test the sandbox</button>
        <p class="muted small">The test runs each backend's proofs. It starts no agent.</p>
        <div v-if="probeResult" aria-label="Sandbox test">
          <p><span class="pill" :class="probeResult.usable ? 'good' : 'bad'">{{ probeResult.usable ? 'a backend passed' : 'no backend passed' }}</span> <span v-if="probeResult.note" class="muted small">{{ probeResult.note }}</span></p>
          <div v-for="r in probeResult.backends" :key="r.backend" class="row line">
            <strong>{{ r.backend }}</strong><span class="pill" :class="r.passed ? 'good' : 'bad'">{{ r.passed ? 'passed' : 'failed' }}</span>
            <span class="small muted">cannot read outside: {{ yn(r.read_outside_blocked) }}, cannot write outside: {{ yn(r.write_outside_blocked) }}, cannot connect elsewhere: {{ yn(r.connect_elsewhere_blocked) }}</span>
            <span v-if="r.detail" class="small muted">{{ r.detail }}</span>
          </div>
        </div>
      </section>

      <section class="card" aria-label="Slots">
        <h3>How many tasks at once</h3>
        <div class="formgrid">
          <label v-for="f in SLOTS" :key="f.path.join('.')" class="field">{{ f.label }}
            <input type="number" :min="f.min" :value="getPath(s, f.path)" :aria-label="f.label" @change="setField(f, $event)" />
          </label>
        </div>
        <div v-for="kind in (['lanes', 'projects', 'providers'] as const)" :key="kind">
          <h4>Own number for a {{ kind.slice(0, -1) }}</h4>
          <div v-for="(n, name) in s.slots[kind]" :key="name" class="row line">
            <span class="grow">{{ name }}</span><span>{{ n }} at once</span>
            <button class="btn" type="button" :disabled="busy" @click="removeSlot(kind, String(name))">Remove</button>
          </div>
          <form class="row" @submit.prevent="addSlot(kind)">
            <label class="field grow">Name<input v-model="slot[kind].name" type="text" :aria-label="`New ${kind} slot name`" /></label>
            <label class="field">At once<input v-model="slot[kind].n" type="number" min="1" :aria-label="`New ${kind} slot number`" /></label>
            <button class="btn" type="submit" :disabled="busy || !slot[kind].name.trim() || !whole(slot[kind].n)">Add</button>
          </form>
        </div>
      </section>

      <section class="card" aria-label="Timing and budgets">
        <h3>Timing and budgets</h3>
        <div class="formgrid">
          <label v-for="f in GENERAL" :key="f.path.join('.')" class="field">{{ f.label }}
            <input type="number" :min="f.min" :value="getPath(s, f.path)" :aria-label="f.label" @change="setField(f, $event)" />
            <span class="muted small">{{ f.help }}</span>
          </label>
        </div>
      </section>

      <section class="card" aria-label="What an attempt does">
        <h3>What an attempt does</h3>
        <label v-for="f in RUN_BOOLS" :key="f.path.join('.')" class="row">
          <input type="checkbox" :checked="getPath(s, f.path)" :disabled="busy" :aria-label="f.label" @change="setField(f, $event)" /> {{ f.label }} <span class="muted small">{{ f.help }}</span>
        </label>
        <div class="formgrid">
          <label v-for="f in RUN_LIMITS" :key="f.path.join('.')" class="field">{{ f.label }}
            <textarea v-if="f.kind === 'lines'" rows="2" :value="(getPath(s, f.path) as string[]).join('\n')" :aria-label="f.label" class="mono" @change="setField(f, $event)"></textarea>
            <input v-else type="number" :min="f.min" :value="getPath(s, f.path)" :aria-label="f.label" @change="setField(f, $event)" />
            <span class="muted small">{{ f.help }}</span>
          </label>
        </div>
      </section>

      <section class="card" aria-label="Publishing">
        <h3>Publishing</h3>
        <p class="muted small">These apply only when publishing is on. No token is read from this app: the hub uses the machine's own forge sign-in, and a token is never shown or stored here.</p>
        <label v-for="f in PUBLISH_BOOLS" :key="f.path.join('.')" class="row">
          <input type="checkbox" :checked="getPath(s, f.path)" :disabled="busy" :aria-label="f.label" @change="setField(f, $event)" /> {{ f.label }} <span class="muted small">{{ f.help }}</span>
        </label>
        <div class="formgrid">
          <label v-for="f in PUBLISH_LIMITS" :key="f.path.join('.')" class="field">{{ f.label }}
            <input v-if="f.kind === 'text'" type="text" :value="getPath(s, f.path)" :aria-label="f.label" @change="setField(f, $event)" />
            <input v-else type="number" :min="f.min" :value="getPath(s, f.path)" :aria-label="f.label" @change="setField(f, $event)" />
          </label>
        </div>
      </section>
    </div>
  </div>
</template>

<script setup lang="ts">
import { onMounted, reactive, ref } from 'vue'
import AgentsBar from '@/components/AgentsBar.vue'
import { call } from '@/transport'
import {
  BACKENDS, GENERAL, MODES, PUBLISH_BOOLS, PUBLISH_LIMITS, RUN_BOOLS, RUN_LIMITS, SLOTS,
  explain, getPath, patchFor, readField, whole,
  type AgentsSettings, type Field, type Probe, type SandboxState,
} from '@/agents'

const s = ref<AgentsSettings | null>(null)
const offered = ref<string[] | null>(null)
const probeResult = ref<Probe | null>(null)
const error = ref('')
const message = ref('')
const busy = ref(false)
const barKey = ref(0)
const shown = ref(0) // bumped after a refusal so every control shows what the hub holds again
const slot = reactive({ lanes: { name: '', n: '' }, projects: { name: '', n: '' }, providers: { name: '', n: '' } })

const chk = (e: Event) => (e.target as HTMLInputElement).checked
const val = (e: Event) => (e.target as HTMLInputElement | HTMLSelectElement).value
const yn = (b: boolean) => (b ? 'yes' : 'NO')

async function guard(fn: () => Promise<void>, done = 'Saved.') {
  busy.value = true
  error.value = ''
  message.value = ''
  try {
    await fn()
    message.value = done
  } catch (e) {
    error.value = explain(e)
    await load().catch(() => undefined) // show what the hub really holds after a refusal
    shown.value++
  } finally {
    busy.value = false
  }
}

async function load() {
  s.value = (await call('agents.settings.get')) as AgentsSettings
  try {
    offered.value = ((await call('agents.sandbox.get')) as SandboxState).offered_here
  } catch (_) {
    offered.value = null
  }
}

const set = (path: string[], value: unknown) =>
  guard(async () => {
    s.value = (await call('agents.settings.set', patchFor(path, value))) as AgentsSettings
    barKey.value++
  })

function setField(f: Field, e: Event) {
  const t = e.target as HTMLInputElement
  const v = readField(f, f.kind === 'bool' ? t.checked : t.value)
  if (v === null) {
    error.value = f.kind === 'int' ? `${f.label || 'This value'} must be a whole number of at least ${f.min ?? 1}.` : 'This value may not be empty.'
    t.value = String(getPath(s.value, f.path) ?? '')
    return Promise.resolve()
  }
  return set(f.path, v)
}

const setSandbox = (patch: Record<string, unknown>) =>
  guard(async () => {
    const r = await call('agents.sandbox.set', patch)
    if (s.value) s.value.sandbox = r
    barKey.value++
  })

const probe = () => guard(async () => { probeResult.value = (await call('agents.sandbox.probe')) as Probe }, 'The test finished.')

function slotMap(kind: 'lanes' | 'projects' | 'providers') {
  return { ...(s.value?.slots[kind] || {}) }
}
const addSlot = (kind: 'lanes' | 'projects' | 'providers') =>
  set(['slots', kind], { ...slotMap(kind), [slot[kind].name.trim()]: whole(slot[kind].n) }).then(() => {
    if (!error.value) Object.assign(slot[kind], { name: '', n: '' })
  })
const removeSlot = (kind: 'lanes' | 'projects' | 'providers', name: string) => {
  const m = slotMap(kind)
  delete m[name]
  return set(['slots', kind], m)
}

onMounted(async () => {
  try {
    await load()
  } catch (e) {
    error.value = explain(e)
  }
})
</script>
