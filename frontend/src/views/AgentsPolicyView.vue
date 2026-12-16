<template>
  <div class="page">
    <AgentsBar />
    <p v-if="error" class="error-box" role="alert">{{ error }}</p>
    <p v-if="message" class="muted small" role="status">{{ message }}</p>

    <section class="card" aria-label="Defaults">
      <h3>Hub-wide defaults</h3>
      <p class="muted small">Every project starts from these. A project can choose its own on the Projects page. Each change is saved at once.</p>
      <template v-if="defaults">
        <label class="field">Which models may see a project
          <select :value="defaults.profile" aria-label="Default profile" :disabled="busy" @change="setDefault({ profile: val($event) })">
            <option v-for="x in PROFILES" :key="x.id" :value="x.id">{{ x.label }}: {{ x.what }}</option>
          </select>
        </label>
        <label class="field">Internet for agents
          <select :value="defaults.internet" aria-label="Default internet" :disabled="busy" @change="setDefault({ internet: val($event) })">
            <option v-for="x in INTERNET" :key="x.id" :value="x.id">{{ x.label }}: {{ x.what }}</option>
          </select>
        </label>
        <label class="row"><input type="checkbox" :checked="defaults.allow_paid" :disabled="busy" aria-label="Default allow paid" @change="setDefault({ allow_paid: chk($event) })" /> Allow models that cost money</label>
        <label class="row"><input type="checkbox" :checked="defaults.tokenless_during_runs" :disabled="busy" aria-label="Tokenless during runs" @change="setDefault({ tokenless_during_runs: chk($event) })" /> Let a request with no credentials pass while a sandboxed task runs (off is safer)</label>
      </template>
    </section>

    <section class="card" aria-label="Provider policy">
      <h3>A provider's policy</h3>
      <p class="muted small">
        Say what tasks may do with a provider. A provider starts off, not free, third party and covering no data. Only the fields you
        change are sent; "leave as is" keeps the value the hub has.
      </p>
      <form @submit.prevent="saveProvider">
        <div class="formgrid">
          <label class="field">Provider
            <select v-model="prov.id" aria-label="Provider">
              <option value="" disabled>choose a provider</option>
              <option v-for="p in providers" :key="p.id" :value="p.id">{{ p.name }}</option>
            </select>
          </label>
          <label class="field">Used for tasks
            <select v-model="prov.enabled" aria-label="Provider enabled"><option value="">leave as is</option><option value="yes">on</option><option value="no">off</option></select>
          </label>
          <label class="field">Costs nothing
            <select v-model="prov.free" aria-label="Provider free"><option value="">leave as is</option><option value="yes">free</option><option value="no">paid</option></select>
          </label>
          <label class="field">Where it runs
            <select v-model="prov.locality" aria-label="Provider locality">
              <option value="">leave as is</option><option value="this_machine">this machine</option><option value="own_devices">my own devices</option><option value="third_party">a third party</option>
            </select>
          </label>
          <label class="field">Most sensitive data it may see
            <select v-model="prov.max_data_class" aria-label="Provider data class">
              <option value="">leave as is</option><option value="none">none (covers no data)</option>
              <option v-for="d in DATA_CLASSES" :key="d.id" :value="d.id">{{ d.label }}</option>
            </select>
          </label>
          <label class="field">Trains on your data
            <select v-model="prov.trains_on_data" aria-label="Provider trains"><option value="">leave as is</option><option value="no">no</option><option value="yes">yes</option><option value="unknown">unknown</option></select>
          </label>
          <label class="field">Days it keeps data (blank: leave, -1: unknown)
            <input v-model="prov.retention_days" type="number" min="-1" aria-label="Provider retention days" />
          </label>
        </div>
        <button class="btn primary" type="submit" :disabled="busy || !prov.id">Save provider policy</button>
      </form>
      <pre v-if="saved" class="mono small" aria-label="Saved provider record">{{ JSON.stringify(saved, null, 2) }}</pre>
    </section>

    <section class="card" aria-label="Spend limits">
      <h3>Spend limits</h3>
      <p class="muted small">Caps are dollars per UTC day. At a cap the broker refuses new calls until the next day.</p>
      <template v-if="spend">
        <label class="row"><input type="checkbox" :checked="spend.record_usage" :disabled="busy" aria-label="Record usage" @change="setSpend({ record_usage: chk($event) })" /> Record what calls use and cost (counts and dollars only, never text)</label>
        <label class="row"><input type="checkbox" :checked="spend.limits_enabled" :disabled="busy" aria-label="Limits on" @change="setSpend({ limits_enabled: chk($event) })" /> Enforce the caps</label>
        <label class="row"><input type="checkbox" :checked="spend.refuse_unpriced" :disabled="busy" aria-label="Refuse unpriced" @change="setSpend({ refuse_unpriced: chk($event) })" /> Refuse a paid model that has no price while a cap applies</label>
        <form class="row" @submit.prevent="saveCap('per_day')">
          <label class="field grow">All together, per day (blank: no cap)<input v-model="cap.per_day" type="number" min="0" step="any" aria-label="Daily cap" /></label>
          <button class="btn" type="submit" :disabled="busy">Save daily cap</button>
        </form>
        <div v-for="kind in (['projects', 'providers'] as const)" :key="kind">
          <h4>Per {{ kind === 'projects' ? 'project' : 'provider' }}</h4>
          <div v-for="(v, name) in spend[kind]" :key="name" class="row line">
            <span class="grow">{{ name }}</span><span>{{ dollars(v) }} per day</span>
            <button class="btn" type="button" :disabled="busy" @click="setSpend({ [kind]: { [name]: null } })">Remove cap</button>
          </div>
          <form class="row" @submit.prevent="addCap(kind)">
            <label class="field grow">{{ kind === 'projects' ? 'Project' : 'Provider' }}<input v-model="newCap[kind].name" type="text" :aria-label="`New ${kind} cap name`" /></label>
            <label class="field">Dollars per day<input v-model="newCap[kind].amount" type="number" min="0" step="any" :aria-label="`New ${kind} cap amount`" /></label>
            <button class="btn" type="submit" :disabled="busy || !newCap[kind].name.trim() || newCap[kind].amount === ''">Add cap</button>
          </form>
        </div>
      </template>
    </section>

    <section class="card" aria-label="Prices">
      <h3>Prices</h3>
      <p class="muted small">Dollars per million tokens, for <span class="mono">provider/model</span> or a bare model name. A paid model with no price has an unknown cost, counted apart and never as zero.</p>
      <table v-if="Object.keys(prices).length" class="terms">
        <thead><tr><th>Model</th><th>Input</th><th>Output</th><th>Reasoning</th><th></th></tr></thead>
        <tbody>
          <tr v-for="(p, key) in prices" :key="key">
            <td class="mono">{{ key }}</td><td>{{ dollars(p.input_per_mtok) }}</td><td>{{ dollars(p.output_per_mtok) }}</td><td>{{ p.reasoning_per_mtok == null ? 'as output' : dollars(p.reasoning_per_mtok) }}</td>
            <td><button class="btn" type="button" :disabled="busy" :aria-label="`Remove price of ${key}`" @click="removePrice(String(key))">Remove</button></td>
          </tr>
        </tbody>
      </table>
      <p v-else class="muted">No prices set.</p>
      <form class="row" @submit.prevent="addPrice">
        <label class="field grow">Model<input v-model="price.key" type="text" aria-label="Price model" placeholder="provider/model" /></label>
        <label class="field">Input<input v-model="price.input" type="number" min="0" step="any" aria-label="Price input" /></label>
        <label class="field">Output<input v-model="price.output" type="number" min="0" step="any" aria-label="Price output" /></label>
        <label class="field">Reasoning (optional)<input v-model="price.reasoning" type="number" min="0" step="any" aria-label="Price reasoning" /></label>
        <button class="btn" type="submit" :disabled="busy || !price.key.trim() || price.input === '' || price.output === ''">Save price</button>
      </form>
    </section>

    <section class="card" aria-label="Usage">
      <h3>Usage</h3>
      <form class="row" @submit.prevent="loadUsage">
        <label class="field">Group by
          <select v-model="uq.group_by" aria-label="Group by"><option value="">latest calls</option><option v-for="g in GROUPS" :key="g" :value="g">{{ g }}</option></select>
        </label>
        <label class="field">Project<input v-model="uq.project" type="text" aria-label="Usage project" /></label>
        <label class="field">Provider<input v-model="uq.provider" type="text" aria-label="Usage provider" /></label>
        <label class="field">From<input v-model="uq.from" type="date" aria-label="Usage from" /></label>
        <label class="field">To<input v-model="uq.to" type="date" aria-label="Usage to" /></label>
        <button class="btn" type="submit" :disabled="busy">Show</button>
      </form>
      <template v-if="usage">
        <p aria-label="Usage totals">
          {{ usage.totals.calls }} calls, {{ usage.totals.input_tokens }} tokens in, {{ usage.totals.output_tokens }} out, {{ dollars(usage.totals.cost_usd) }}
          <span v-if="usage.totals.unknown_cost_calls" class="pill warn">{{ usage.totals.unknown_cost_calls }} calls with unknown cost</span>
        </p>
        <div v-if="chart.length" class="chart" aria-label="Usage chart">
          <div v-for="b in chart" :key="b.name" class="row bar-row">
            <span class="name mono small">{{ b.name }}</span>
            <span class="track"><span class="fill" :style="{ width: b.pct + '%' }"></span></span>
            <span class="small">{{ dollars(b.totals.cost_usd) }}</span>
          </div>
        </div>
        <table v-if="chart.length" class="terms" aria-label="Usage table">
          <thead><tr><th>{{ uq.group_by }}</th><th>Calls</th><th>In</th><th>Out</th><th>Cost</th><th>Unknown cost</th></tr></thead>
          <tbody><tr v-for="b in chart" :key="b.name"><td class="mono">{{ b.name }}</td><td>{{ b.totals.calls }}</td><td>{{ b.totals.input_tokens }}</td><td>{{ b.totals.output_tokens }}</td><td>{{ dollars(b.totals.cost_usd) }}</td><td>{{ b.totals.unknown_cost_calls }}</td></tr></tbody>
        </table>
        <table v-if="usage.records?.length" class="terms" aria-label="Usage records">
          <thead><tr><th>Day</th><th>Task</th><th>Provider</th><th>Model</th><th>In</th><th>Out</th><th>Cost</th></tr></thead>
          <tbody><tr v-for="(r, i) in usage.records" :key="i"><td>{{ r.day }}</td><td>{{ r.task }}</td><td>{{ r.provider }}</td><td class="mono">{{ r.model }}</td><td>{{ r.input_tokens }}</td><td>{{ r.output_tokens }}</td><td>{{ r.cost_usd == null ? 'unknown' : dollars(r.cost_usd) }}</td></tr></tbody>
        </table>
        <p v-if="!chart.length && !usage.records?.length" class="muted">No calls recorded for this filter.</p>
      </template>
    </section>
  </div>
</template>

<script setup lang="ts">
import { computed, onMounted, reactive, ref } from 'vue'
import AgentsBar from '@/components/AgentsBar.vue'
import { call } from '@/transport'
import {
  DATA_CLASSES, INTERNET, PROFILES, bars, dollars, explain,
  type Defaults, type Price, type Spend, type Usage,
} from '@/agents'

const GROUPS = ['task', 'project', 'provider', 'model', 'day']
const defaults = ref<Defaults | null>(null)
const spend = ref<Spend | null>(null)
const prices = ref<Record<string, Price>>({})
const providers = ref<{ id: string; name: string }[]>([])
const usage = ref<Usage | null>(null)
const saved = ref<unknown>(null)
const error = ref('')
const message = ref('')
const busy = ref(false)

const prov = reactive({ id: '', enabled: '', free: '', locality: '', max_data_class: '', trains_on_data: '', retention_days: '' })
const cap = reactive({ per_day: '' })
const newCap = reactive({ projects: { name: '', amount: '' }, providers: { name: '', amount: '' } })
const price = reactive({ key: '', input: '', output: '', reasoning: '' })
const uq = reactive({ group_by: 'provider', project: '', provider: '', from: '', to: '' })

const val = (e: Event) => (e.target as HTMLSelectElement).value
const chk = (e: Event) => (e.target as HTMLInputElement).checked
const chart = computed(() => bars(usage.value?.groups))

async function guard(fn: () => Promise<unknown>, done = '') {
  busy.value = true
  error.value = ''
  message.value = ''
  try {
    await fn()
    message.value = done
  } catch (e) {
    error.value = explain(e)
  } finally {
    busy.value = false
  }
}

const setDefault = (patch: Record<string, unknown>) =>
  guard(async () => { defaults.value = (await call('provider.policy.defaults.set', patch)) as Defaults }, 'Saved.')

const showSpend = (s: Spend) => {
  spend.value = s
  cap.per_day = s.per_day == null ? '' : String(s.per_day)
}
const setSpend = (patch: Record<string, unknown>) =>
  guard(async () => showSpend((await call('provider.policy.limits.set', patch)) as Spend), 'Saved.')
const saveCap = (k: 'per_day') => setSpend({ [k]: cap[k] === '' ? null : Number(cap[k]) })
async function addCap(kind: 'projects' | 'providers') {
  const n = newCap[kind]
  await setSpend({ [kind]: { [n.name.trim()]: Number(n.amount) } })
  if (!error.value) Object.assign(n, { name: '', amount: '' })
}

const addPrice = () =>
  guard(async () => {
    const p: Record<string, unknown> = { input_per_mtok: Number(price.input), output_per_mtok: Number(price.output) }
    if (price.reasoning !== '') p.reasoning_per_mtok = Number(price.reasoning)
    prices.value = (await call('provider.policy.prices.set', { key: price.key.trim(), price: p })).prices
    Object.assign(price, { key: '', input: '', output: '', reasoning: '' })
  }, 'Price saved.')
const removePrice = (key: string) =>
  guard(async () => { prices.value = (await call('provider.policy.prices.set', { key, price: null })).prices }, 'Price removed.')

const saveProvider = () =>
  guard(async () => {
    const yn = (s: string) => s === 'yes'
    const a: Record<string, unknown> = { id: prov.id }
    if (prov.enabled) a.enabled = yn(prov.enabled)
    if (prov.free) a.free = yn(prov.free)
    if (prov.locality) a.locality = prov.locality
    if (prov.max_data_class) a.max_data_class = prov.max_data_class === 'none' ? null : prov.max_data_class
    if (prov.trains_on_data) a.trains_on_data = prov.trains_on_data
    if (prov.retention_days !== '') a.retention_days = Number(prov.retention_days) < 0 ? null : Number(prov.retention_days)
    saved.value = await call('provider.policy.set', a)
  }, 'Provider policy saved.')

const loadUsage = () =>
  guard(async () => {
    const a: Record<string, unknown> = {}
    for (const k of ['group_by', 'project', 'provider', 'from', 'to'] as const) if (uq[k]) a[k] = uq[k]
    usage.value = (await call('provider.policy.usage', a)) as Usage
  })

onMounted(async () => {
  await guard(async () => {
    defaults.value = (await call('provider.policy.defaults.get')) as Defaults
    showSpend((await call('provider.policy.limits.get')) as Spend)
    prices.value = (await call('provider.policy.prices.get')).prices || {}
  })
  try {
    providers.value = (await call('provider.list')).providers || []
  } catch (_) {
    providers.value = []
  }
  await loadUsage()
})
</script>

<style scoped>
.bar-row { gap: 8px; }
.bar-row .name { width: 10rem; overflow: hidden; text-overflow: ellipsis; }
.track { flex: 1; height: 10px; background: var(--panel-2); border-radius: 5px; overflow: hidden; }
.fill { display: block; height: 100%; background: var(--accent); }
</style>
