<template>
  <section class="card" aria-label="Keys and phone control">
    <div class="row">
      <h3 class="grow">Keys and phone control</h3>
      <button class="btn" type="button" :disabled="busy" @click="load">Refresh</button>
    </div>
    <p class="muted small">
      Let a key manage this hub and the ModelMistress phone app holding it can load, download and delete models, add cloud
      providers and their API keys, choose the default model and see usage. It is off for every key until you switch it on.
      The hub accepts it over Tailscale or the Transferd overlay only.
    </p>
    <p v-if="error" class="error-box" role="alert">{{ error }}</p>
    <p v-if="!keys.length" class="muted small">No keys yet.</p>
    <div v-for="k in keys" :key="k.id" class="row">
      <span class="grow">
        <strong>{{ k.peer }}</strong>
        <span class="muted small mono"> {{ k.id }}</span>
      </span>
      <label class="row">
        <input type="checkbox" :checked="k.manage" :disabled="busy" :aria-label="`Let ${k.peer} (${k.id}) manage this hub`" @change="setManage(k, ($event.target as HTMLInputElement).checked)" />
        May manage this hub
      </label>
      <button class="btn" type="button" :disabled="busy" :aria-label="`Revoke the key of ${k.peer} (${k.id})`" @click="revoking = k">Revoke</button>
    </div>
    <ConfirmDialog :open="!!revoking" title="Revoke this key?" action="Revoke" @confirm="revoke" @cancel="revoking = null">
      The key of {{ revoking?.peer }} stops working at once. It cannot be restored.
    </ConfirmDialog>
  </section>
</template>

<script setup lang="ts">
import { onMounted, ref, watch } from 'vue'
import ConfirmDialog from '@/components/ConfirmDialog.vue'
import { call } from '@/transport'

interface PeerKey { id: string; peer: string; manage?: boolean; revoked?: string | null }

/** `made` changes when a key is made elsewhere on the page, so the list is read again. */
const props = defineProps<{ made?: string }>()
const keys = ref<PeerKey[]>([])
const busy = ref(false)
const error = ref('')
const revoking = ref<PeerKey | null>(null)

async function run(work: () => Promise<unknown>) {
  busy.value = true
  error.value = ''
  try {
    await work()
  } catch (e: any) {
    error.value = String(e?.message || e)
  }
  // read again either way: the boxes show what the hub has
  try {
    const all = await call('key.list', {})
    keys.value = (Array.isArray(all) ? (all as PeerKey[]) : []).filter((k) => !k.revoked)
  } catch (e: any) {
    error.value ||= String(e?.message || e)
  }
  busy.value = false
}

const load = () => run(async () => {})
const setManage = (k: PeerKey, manage: boolean) => run(() => call('key.manage', { key: k.id, manage }))
const revoke = () => {
  const k = revoking.value
  revoking.value = null
  if (k) run(() => call('key.revoke', { key: k.id }))
}

onMounted(load)
watch(() => props.made, load)
</script>
