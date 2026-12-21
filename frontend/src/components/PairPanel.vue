<template>
  <section class="card" aria-label="Pair a phone">
    <h3>Pair a phone</h3>
    <p class="muted small">
      Type the phrase on the phone, or scan the code with it (ModelMistress for Android, Desktops, Pair with a phrase or QR code).
      This makes a key for the phone, so it can use this hub from anywhere through the Transferd overlay.
    </p>
    <div class="row">
      <label class="grow">
        Phone name
        <input v-model="name" type="text" maxlength="32" placeholder="phone" :disabled="busy" />
      </label>
      <button class="btn primary" type="button" :disabled="!nameOk || busy || waiting" @click="start">Pair</button>
      <button v-if="waiting || busy" class="btn" type="button" @click="cancel">Cancel</button>
    </div>
    <p v-if="!nameOk" class="muted small">The name is 1 to 32 letters, digits, - or _.</p>
    <p v-if="error" class="error-box" role="alert">{{ error }}</p>
    <div v-if="waiting && pairing?.phrase" class="pair-code">
      <p>Phrase: <code class="pair-phrase">{{ pairing.phrase }}</code></p>
      <!-- the SVG is built from numbers only (see pairing.ts) -->
      <div class="pair-qr" role="img" aria-label="QR code for pairing" v-html="svg"></div>
      <p class="muted small">Waiting for the phone. The code works once.</p>
    </div>
    <p v-else-if="pairing && pairing.state !== 'idle' && pairing.message" class="muted small" role="status">{{ pairing.message }}</p>
  </section>
</template>

<script setup lang="ts">
import { computed, onBeforeUnmount, ref } from 'vue'
import { cancelPairing, pairingStatus, qrSvg, startPairing, validPhoneName, type PairingState } from '@/pairing'

const name = ref('phone')
const busy = ref(false)
const error = ref('')
const pairing = ref<PairingState | null>(null)
let timer: ReturnType<typeof setInterval> | undefined

const nameOk = computed(() => validPhoneName(name.value))
const waiting = computed(() => pairing.value?.state === 'waiting' || pairing.value?.state === 'starting')
const svg = computed(() => (pairing.value?.qr_text ? qrSvg(pairing.value.qr_text) : ''))

function poll() {
  stop()
  timer = setInterval(async () => {
    try {
      pairing.value = await pairingStatus()
      if (!waiting.value) stop()
    } catch (e) {
      error.value = (e as Error).message
      stop()
    }
  }, 1500)
}

function stop() {
  if (timer) clearInterval(timer)
  timer = undefined
}

async function start() {
  error.value = ''
  busy.value = true
  try {
    pairing.value = await startPairing(name.value.trim())
    if (waiting.value) poll()
  } catch (e) {
    error.value = (e as Error).message
  } finally {
    busy.value = false
  }
}

async function cancel() {
  stop()
  try {
    pairing.value = await cancelPairing()
  } catch (e) {
    error.value = (e as Error).message
  }
}

onBeforeUnmount(stop)
</script>

<style scoped>
.pair-phrase {
  font-size: 1.2em;
}
.pair-qr {
  width: 220px;
  max-width: 100%;
}
.pair-qr :deep(svg) {
  width: 100%;
  height: auto;
}
</style>
