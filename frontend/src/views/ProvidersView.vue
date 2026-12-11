<template>
  <div class="page">
    <h2>Providers</h2>
    <p class="muted small">
      Switch a provider or a single model off to take it out of every model picker. A model that is switched off can still be
      asked for by name through the API. A cloud model is billed by its provider to your key.
    </p>
    <p v-if="error" class="error-box" role="alert">{{ error }}</p>
    <p v-if="message" class="muted small" role="status">{{ message }}</p>

    <section class="card" aria-label="On this machine">
      <h3>On this machine</h3>
      <div v-for="g in data?.local || []" :key="g.id" class="row line">
        <label class="grow row">
          <input type="checkbox" :checked="g.shown" :disabled="busy" @change="showProvider(g.id, checked($event))" />
          {{ g.name }}
          <span class="muted small">{{ countOf(g.id) }}</span>
        </label>
        <button v-if="localOf(g.id).length" class="btn" type="button" :aria-expanded="!!open[g.id]" @click="open[g.id] = !open[g.id]">
          {{ open[g.id] ? 'Hide list' : 'Models' }}
        </button>
        <ul v-if="open[g.id]" class="models">
          <li v-for="m in localOf(g.id)" :key="m.id">
            <label class="row">
              <input type="checkbox" :checked="!hidden.has(m.id)" :disabled="busy || !g.shown" @change="showModels([m.id], checked($event))" />
              <span class="mono">{{ m.id }}</span>
            </label>
          </li>
        </ul>
      </div>
    </section>

    <section v-for="p in data?.providers || []" :key="p.id" class="card" :aria-label="p.name">
      <div class="row">
        <label class="grow row">
          <input type="checkbox" :checked="p.shown" :disabled="busy" :aria-label="`Show ${p.name} in the model pickers`" @change="showProvider(p.id, checked($event))" />
          <strong>{{ p.name }}</strong>
          <span class="pill" :class="{ good: p.has_key }">{{ p.has_key ? 'key saved' : 'no key' }}</span>
          <span class="muted small">{{ p.models.filter((m) => m.shown).length }} of {{ p.models.length }} models on</span>
        </label>
        <button class="btn" type="button" :disabled="busy || !p.has_key" @click="refresh(p)">Fetch models</button>
        <button class="btn" type="button" @click="removing = p">Remove</button>
      </div>
      <p class="muted small mono">{{ p.base_url }}</p>

      <form class="row" @submit.prevent="saveKey(p)">
        <label class="grow field">
          API key
          <input v-model="keys[p.id]" type="password" autocomplete="off" spellcheck="false" :placeholder="p.has_key ? 'Saved: type a new one to replace it' : 'Type or paste your key'" />
        </label>
        <button class="btn" type="submit" :disabled="busy || !keys[p.id]?.trim()">Save key</button>
        <button v-if="p.has_key" class="btn" type="button" :disabled="busy" @click="clearKey(p)">Forget key</button>
      </form>

      <div v-if="p.models.length" class="row">
        <label class="grow field">
          Find a model
          <input v-model="filter[p.id]" type="search" />
        </label>
        <button class="btn" type="button" :disabled="busy" @click="showModels(matching(p).map((m) => m.id), true)">All on</button>
        <button class="btn" type="button" :disabled="busy" @click="showModels(matching(p).map((m) => m.id), false)">All off</button>
      </div>
      <ul class="models">
        <li v-for="m in matching(p)" :key="m.id">
          <label class="row">
            <input type="checkbox" :checked="m.shown" :disabled="busy || !p.shown" @change="showModels([m.id], checked($event))" />
            <span class="mono">{{ m.name }}</span>
          </label>
        </li>
      </ul>
      <form class="row" @submit.prevent="addModel(p)">
        <label class="grow field">
          Add a model by name
          <input v-model="typed[p.id]" type="text" spellcheck="false" />
        </label>
        <button class="btn" type="submit" :disabled="busy || !typed[p.id]?.trim()">Add</button>
      </form>
    </section>

    <section class="card" aria-label="Add a provider">
      <h3>Add a provider</h3>
      <form class="row" @submit.prevent="add">
        <label class="field">
          Provider
          <select v-model="pick">
            <option v-for="x in unused" :key="x.id" :value="x.id">{{ x.name }}</option>
            <option value="">Another (OpenAI-compatible)</option>
          </select>
        </label>
        <template v-if="!pick">
          <label class="field">
            Short id
            <input v-model="custom.id" type="text" placeholder="my-server" pattern="[a-z0-9_\-]{1,32}" required />
          </label>
          <label class="grow field">
            Address
            <input v-model="custom.url" type="url" placeholder="https://example.com/v1" required />
          </label>
        </template>
        <button class="btn primary" type="submit" :disabled="busy">Add</button>
      </form>
    </section>

    <ConfirmDialog :open="!!removing" title="Remove this provider?" action="Remove" @confirm="remove" @cancel="removing = null">
      {{ removing?.name }} and its saved key are removed from this machine.
    </ConfirmDialog>
  </div>
</template>

<script setup lang="ts">
import { computed, onMounted, reactive, ref } from 'vue'
import ConfirmDialog from '@/components/ConfirmDialog.vue'
import { listModels, type HubModel } from '@/chat/models'
import { providerCall, type CloudProvider, type Providers } from '@/chat/providers'

const data = ref<Providers | null>(null)
const local = ref<HubModel[]>([])
const error = ref('')
const message = ref('')
const busy = ref(false)
const keys = reactive<Record<string, string>>({})
const filter = reactive<Record<string, string>>({})
const typed = reactive<Record<string, string>>({})
const open = reactive<Record<string, boolean>>({})
const pick = ref('')
const custom = reactive({ id: '', url: '' })
const removing = ref<CloudProvider | null>(null)

const hidden = computed(() => new Set(data.value?.hidden_models || []))
const unused = computed(() => (data.value?.presets || []).filter((x) => !data.value?.providers.some((p) => p.id === x.id)))
const localOf = (group: string) => local.value.filter((m) => m.provider === group)
const countOf = (group: string) => {
  const n = localOf(group).length
  return n ? `${n} model${n === 1 ? '' : 's'}` : ''
}
const matching = (p: CloudProvider) => {
  const f = (filter[p.id] || '').trim().toLowerCase()
  return f ? p.models.filter((m) => m.name.toLowerCase().includes(f)) : p.models
}
const checked = (e: Event) => (e.target as HTMLInputElement).checked

/** One change: the hub answers with the new state. */
async function run(op: string, args: Record<string, unknown>, done = ''): Promise<boolean> {
  busy.value = true
  error.value = ''
  message.value = ''
  try {
    data.value = await providerCall(op, args)
    message.value = done
    return true
  } catch (e) {
    error.value = e instanceof Error ? e.message : String(e)
    return false
  } finally {
    busy.value = false
  }
}

const showProvider = (id: string, show: boolean) => run('provider.show', { provider: id, show })
const showModels = (models: string[], show: boolean) => (models.length ? run('provider.show', { models, show }) : undefined)
const refresh = (p: CloudProvider) => run('provider.refresh', { id: p.id }, `Fetched the models of ${p.name}.`)

async function saveKey(p: CloudProvider) {
  if (!(await run('provider.key.set', { id: p.id, key: keys[p.id].trim() }))) return
  keys[p.id] = ''
  await refresh(p)
}
const clearKey = (p: CloudProvider) => run('provider.key.set', { id: p.id, key: '' }, 'The key was removed.')

async function addModel(p: CloudProvider) {
  if (await run('provider.save', { id: p.id, models: [typed[p.id].trim()] })) typed[p.id] = ''
}

async function add() {
  const args = pick.value ? { id: pick.value } : { id: custom.id.trim(), base_url: custom.url.trim() }
  if (await run('provider.save', args, 'Added. Now save its API key.')) {
    custom.id = ''
    custom.url = ''
    pick.value = unused.value[0]?.id || ''
  }
}

async function remove() {
  const p = removing.value
  removing.value = null
  if (p) await run('provider.remove', { id: p.id }, `Removed ${p.name}.`)
}

onMounted(async () => {
  await run('provider.list', {})
  pick.value = unused.value[0]?.id || ''
  try {
    local.value = await listModels()
  } catch (_) {
    /* the groups can still be switched without the list of their models */
  }
})
</script>

<style scoped>
.card { display: flex; flex-direction: column; gap: 8px; margin-bottom: 12px; }
.line { border-bottom: 1px solid var(--border); padding-bottom: 6px; }
.models { list-style: none; margin: 0; padding: 0; max-height: 280px; overflow: auto; width: 100%; display: grid;
  grid-template-columns: repeat(auto-fill, minmax(260px, 1fr)); gap: 2px 12px; }
.models label { overflow-wrap: anywhere; }
</style>
