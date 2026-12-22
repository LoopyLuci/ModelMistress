<template>
  <div class="page">
    <AgentsBar />
    <p v-if="error" class="error-box" role="alert">{{ error }}</p>
    <p v-if="message" class="muted small" role="status">{{ message }}</p>

    <section class="card" aria-label="Projects">
      <div class="row">
        <h3 class="grow">Projects</h3>
        <button class="btn" type="button" @click="startNew">New project</button>
      </div>
      <p class="muted small">A project is a repository an agent may work on, and what may happen to it. A new project allows no providers and no lanes until you add them.</p>
      <div v-for="p in projects" :key="p.id" class="row line">
        <button class="btn grow" type="button" :aria-pressed="form.id === p.id && !isNew" @click="pick(p)">{{ p.id }}</button>
        <span class="pill">{{ label(PROFILES, p.effective.profile) }}</span>
        <span class="pill">{{ label(INTERNET, p.effective.internet) }}</span>
        <span class="pill" :class="p.effective.allow_paid ? 'warn' : ''">{{ p.effective.allow_paid ? 'paid models allowed' : 'free models only' }}</span>
      </div>
      <p v-if="!projects.length" class="muted">No projects yet.</p>
    </section>

    <form class="card" :aria-label="isNew ? 'New project' : `Project ${form.id}`" @submit.prevent="save">
      <h3>{{ isNew ? 'New project' : `Project ${form.id}` }}</h3>
      <label class="field">Name (the repository's id)
        <input v-model="form.id" type="text" aria-label="Project id" :disabled="!isNew" required />
      </label>

      <h4>Privacy</h4>
      <label class="field">What kind of data is in it
        <select v-model="form.data_class" aria-label="Data class">
          <option v-for="d in DATA_CLASSES" :key="d.id" :value="d.id">{{ d.label }}</option>
        </select>
      </label>
      <fieldset class="field">
        <legend>Which models may see this project</legend>
        <label class="row"><input v-model="form.profile" type="radio" value="" name="profile" aria-label="Profile: hub default" /> Use the hub's default ({{ label(PROFILES, defaults?.profile) }})</label>
        <label v-for="x in PROFILES" :key="x.id" class="row"><input v-model="form.profile" type="radio" :value="x.id" name="profile" :aria-label="`Profile: ${x.label}`" /> <strong>{{ x.label }}</strong> <span class="muted small">{{ x.what }}</span></label>
      </fieldset>
      <label class="field">Internet for the agent
        <select v-model="form.internet" aria-label="Internet level">
          <option value="">Use the hub's default ({{ label(INTERNET, defaults?.internet) }})</option>
          <option v-for="x in INTERNET" :key="x.id" :value="x.id">{{ x.label }}: {{ x.what }}</option>
        </select>
      </label>
      <label v-if="form.internet === 'allowlist'" class="field">Sites it may reach (one per line)
        <textarea v-model="form.domains" rows="3" aria-label="Allowed sites"></textarea>
      </label>
      <label class="field">Paid models
        <select v-model="form.allow_paid" aria-label="Allow paid models">
          <option value="">Use the hub's default ({{ defaults?.allow_paid ? 'allowed' : 'not allowed' }})</option>
          <option value="yes">Allowed: the agent may use models that cost money</option>
          <option value="no">Not allowed: free and local models only</option>
        </select>
      </label>
      <label class="field">Providers it may use (one per line)
        <textarea v-model="form.providers" rows="2" aria-label="Allowed providers"></textarea>
      </label>
      <label class="field">Lanes it may use (one per line)
        <textarea v-model="form.lanes" rows="2" aria-label="Allowed lanes" :placeholder="laneIds.join('\n')"></textarea>
      </label>

      <h4>What the agent may do</h4>
      <label class="row"><input v-model="form.may_write" type="checkbox" aria-label="May write" /> The agent may change files (off: audit only)</label>
      <label class="row"><input v-model="form.open_pr" type="checkbox" aria-label="Open a pull request" /> Open a pull request for its result (only when publishing is on in Settings)</label>

      <h4>Repository</h4>
      <div class="formgrid">
        <label class="field">Folder on this machine<input v-model="form.repo" type="text" aria-label="Repository folder" /></label>
        <label class="field">Remote (where to push)<input v-model="form.remote" type="text" aria-label="Remote" /></label>
        <label class="field">Forge repository (owner/name)<input v-model="form.forge_repo" type="text" aria-label="Forge repository" /></label>
        <label class="field">Base branch<input v-model="form.base_branch" type="text" aria-label="Base branch" /></label>
        <label class="field">Base commit (blank: the branch head)<input v-model="form.base_commit" type="text" aria-label="Base commit" /></label>
      </div>
      <label class="field">Scope: the paths a task may change (one per line; blank means unrestricted by default)
        <textarea v-model="form.scope" rows="3" aria-label="Scope"></textarea>
      </label>
      <button class="btn primary" type="submit" :disabled="busy || !form.id.trim()">Save project</button>
    </form>
  </div>
</template>

<script setup lang="ts">
import { onMounted, reactive, ref } from 'vue'
import AgentsBar from '@/components/AgentsBar.vue'
import { call } from '@/transport'
import {
  DATA_CLASSES, INTERNET, PROFILES, blankProject, explain, formOf, projectArgs,
  type Defaults, type Lane, type Project,
} from '@/agents'

const projects = ref<Project[]>([])
const defaults = ref<Defaults | null>(null)
const laneIds = ref<string[]>([])
const form = reactive(blankProject())
const isNew = ref(true)
const error = ref('')
const message = ref('')
const busy = ref(false)

const label = (list: { id: string; label: string }[], id?: string) => list.find((x) => x.id === id)?.label ?? '-'
const fill = (f: ReturnType<typeof blankProject>) => Object.assign(form, f)
const startNew = () => { isNew.value = true; fill(blankProject()) }
const pick = (p: Project) => { isNew.value = false; fill(formOf(p)); message.value = '' }

async function load() {
  error.value = ''
  try {
    projects.value = (await call('project.list')).projects as Project[]
    defaults.value = (await call('provider.policy.defaults.get')) as Defaults
    laneIds.value = ((await call('agents.lane.list')).lanes as Lane[]).map((l) => l.id)
  } catch (e) {
    error.value = explain(e)
  }
}

async function save() {
  busy.value = true
  error.value = ''
  message.value = ''
  try {
    const saved = (await call('project.set', projectArgs(form))) as Project
    message.value = `Saved ${saved.id}.`
    isNew.value = false
    await load()
    fill(formOf(projects.value.find((p) => p.id === saved.id) ?? saved))
  } catch (e) {
    error.value = explain(e)
  } finally {
    busy.value = false
  }
}

onMounted(load)
</script>
