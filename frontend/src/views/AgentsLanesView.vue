<template>
  <div class="page">
    <AgentsBar />
    <p v-if="error" class="error-box" role="alert">{{ error }}</p>
    <p v-if="message" class="muted small" role="status">{{ message }}</p>

    <section class="card" aria-label="Lanes">
      <div class="row">
        <h3 class="grow">Lanes</h3>
        <button class="btn" type="button" @click="startNew">New lane</button>
      </div>
      <p class="muted small">
        A lane is a program that does the work of a task (a coding agent), with the model it uses. A new lane starts switched off.
        A task can run only in a lane that is on, that its project allows, and whose provider may see the project's data.
      </p>
      <div v-for="l in lanes" :key="l.id" class="row line">
        <label class="row grow">
          <input type="checkbox" :checked="l.enabled" :disabled="busy" :aria-label="`Lane ${l.id} on`" @change="toggle(l, ($event.target as HTMLInputElement).checked)" />
          <strong>{{ l.id }}</strong>
          <span class="muted small mono">{{ l.binary }}</span>
          <span class="muted small">{{ l.provider || 'no provider' }} / {{ l.model || 'no model' }}</span>
        </label>
        <button class="btn" type="button" @click="pick(l)">Edit</button>
        <button class="btn danger" type="button" @click="removing = l">Remove</button>
      </div>
      <p v-if="!lanes.length" class="muted">No lanes yet. Tasks are refused with "no lane" until one is on.</p>
    </section>

    <form class="card" :aria-label="isNew ? 'New lane' : `Lane ${form.id}`" @submit.prevent="save">
      <h3>{{ isNew ? 'New lane' : `Lane ${form.id}` }}</h3>
      <div class="formgrid">
        <label class="field">Name<input v-model="form.id" type="text" aria-label="Lane id" :disabled="!isNew" required /></label>
        <label class="field">Program<input v-model="form.binary" type="text" aria-label="Program" required /></label>
        <label class="field">Provider<input v-model="form.provider" type="text" aria-label="Provider" /></label>
        <label class="field">Model<input v-model="form.model" type="text" aria-label="Model" /></label>
        <label class="field">Variable that gets the model's address<input v-model="form.base_url_env" type="text" aria-label="Base URL variable" /></label>
        <label class="field">Variable that gets the run token<input v-model="form.token_env" type="text" aria-label="Token variable" /></label>
      </div>
      <label class="field">Arguments (one per line; {model} is replaced)
        <textarea v-model="form.args" rows="3" aria-label="Arguments" class="mono"></textarea>
      </label>
      <label class="field">Other environment variables (NAME=value, one per line)
        <textarea v-model="form.env" rows="2" aria-label="Environment" class="mono"></textarea>
      </label>
      <p v-if="envBad.length" class="error-box" role="alert">These lines need NAME=value: {{ envBad.join(', ') }}</p>
      <label class="row"><input v-model="form.brief_on_stdin" type="checkbox" aria-label="Brief on stdin" /> Send the task's brief on the program's standard input</label>
      <label class="row"><input v-model="form.enabled" type="checkbox" aria-label="Lane on" /> Switched on</label>
      <button class="btn primary" type="submit" :disabled="busy || !form.id.trim() || !form.binary.trim() || envBad.length > 0">Save lane</button>
    </form>

    <ConfirmDialog :open="!!removing" title="Remove this lane?" action="Remove" @cancel="removing = null" @confirm="remove">
      {{ removing?.id }} is taken out of the list. You can switch a lane off instead, which keeps its settings.
    </ConfirmDialog>
  </div>
</template>

<script setup lang="ts">
import { computed, onMounted, reactive, ref } from 'vue'
import AgentsBar from '@/components/AgentsBar.vue'
import ConfirmDialog from '@/components/ConfirmDialog.vue'
import { call } from '@/transport'
import { blankLane, explain, laneArgs, laneForm, parseEnv, type Lane } from '@/agents'

const lanes = ref<Lane[]>([])
const form = reactive(blankLane())
const isNew = ref(true)
const removing = ref<Lane | null>(null)
const error = ref('')
const message = ref('')
const busy = ref(false)
const envBad = computed(() => parseEnv(form.env).bad)

const startNew = () => { isNew.value = true; Object.assign(form, blankLane()) }
const pick = (l: Lane) => { isNew.value = false; Object.assign(form, laneForm(l)) }

async function guard(fn: () => Promise<unknown>, done: string) {
  busy.value = true
  error.value = ''
  message.value = ''
  try {
    await fn()
    await load()
    message.value = done
  } catch (e) {
    error.value = explain(e)
  } finally {
    busy.value = false
  }
}

async function load() {
  lanes.value = ((await call('agents.lane.list')).lanes as Lane[]) || []
}

const toggle = (l: Lane, on: boolean) =>
  guard(() => call('agents.lane.set', { id: l.id, enabled: on }), `${l.id} is ${on ? 'on' : 'off'}.`)
const save = () => guard(() => call('agents.lane.set', laneArgs(form)), `Saved ${form.id}.`).then(() => { isNew.value = false })
async function remove() {
  const l = removing.value
  removing.value = null
  if (l) await guard(() => call('agents.lane.remove', { id: l.id }), `${l.id} was removed.`)
}

onMounted(async () => {
  try {
    await load()
  } catch (e) {
    error.value = explain(e)
  }
})
</script>
