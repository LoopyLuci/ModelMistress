<template>
  <section class="card wide" aria-label="Usage">
    <h3>Usage</h3>
    <p v-if="error" class="error-box" role="alert">{{ error }}</p>
    <p v-if="!models.length && !peers.length" class="muted small">Nothing has been used yet.</p>

    <template v-if="models.length">
      <h4>By model, since the hub started</h4>
      <table class="t">
        <thead><tr><th>Model</th><th>Requests</th><th>Errors</th><th>Prompt tokens</th><th>Reply tokens</th></tr></thead>
        <tbody>
          <tr v-for="m in models" :key="m.id">
            <td class="mono">{{ m.id }}</td><td>{{ m.requests }}</td><td>{{ m.errors }}</td>
            <td>{{ m.prompt_tokens.toLocaleString() }}</td><td>{{ m.completion_tokens.toLocaleString() }}</td>
          </tr>
        </tbody>
      </table>
    </template>

    <template v-if="peers.length">
      <h4>By key</h4>
      <table class="t">
        <thead><tr><th>Key</th><th>Requests</th><th>Errors</th><th>Tokens today</th><th>Prompt tokens</th><th>Reply tokens</th></tr></thead>
        <tbody>
          <tr v-for="p in peers" :key="p.id">
            <td>{{ p.peer }}<span v-if="p.revoked" class="muted small"> (revoked)</span></td><td>{{ p.requests }}</td><td>{{ p.errors }}</td>
            <td>{{ p.tokens_today.toLocaleString() }}</td>
            <td>{{ p.prompt_tokens.toLocaleString() }}</td><td>{{ p.completion_tokens.toLocaleString() }}</td>
          </tr>
        </tbody>
      </table>
    </template>
  </section>
</template>

<script setup lang="ts">
import { onBeforeUnmount, onMounted, ref } from 'vue'
import { call } from '@/transport'

interface Count { requests: number; errors: number; prompt_tokens: number; completion_tokens: number }
const models = ref<(Count & { id: string })[]>([])
const peers = ref<(Count & { id: string; peer: string; revoked?: string | null; tokens_today: number })[]>([])
const error = ref('')
let timer: number | undefined

async function load() {
  try {
    const m = ((await call('metrics.get', {})) || {}) as Record<string, Count>
    models.value = Object.entries(m).map(([id, c]) => ({ ...c, id })).sort((a, b) => b.requests - a.requests)
    const u = await call('usage.get', {})
    peers.value = Array.isArray(u) ? u.filter((p) => p.requests) : []
    error.value = ''
  } catch (e: any) {
    error.value = String(e?.message || e)
  }
}
onMounted(() => {
  load()
  timer = window.setInterval(load, 5000)
})
onBeforeUnmount(() => window.clearInterval(timer))
</script>
