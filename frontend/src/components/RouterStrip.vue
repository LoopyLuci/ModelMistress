<template>
  <div class="strip" role="status">
    <template v-if="st">
      <span class="strip-label">Route</span>
      <span class="muted small">fast, main, or deep</span>
      <span
        v-for="r in st.roles"
        :key="r.role"
        class="pill"
        :class="r.status === 'ready' ? 'ok' : 'warn'"
        :title="`${r.role}: ${r.model || 'no model'}${r.status !== 'ready' ? ' (' + (STATUS_TEXT[r.status] || r.status) + ')' : ''}${r.loaded ? ', loaded' : ''}`"
      >{{ r.role }}<span class="sep">·</span>{{ r.model ? short(r.model) : 'none' }}</span>
      <router-link class="small" :to="{ path: '/models', query: { tab: 'router' } }">Choose models</router-link>
    </template>
    <span v-else-if="error" class="muted small">{{ error }}</span>
  </div>
</template>

<script setup lang="ts">
import { onMounted, ref, watch } from 'vue'
import { routerStatus, STATUS_TEXT, type RouterStatus } from '@/chat/router'

// `refresh` changes after every reply: a model the router loaded shows as loaded.
const props = defineProps<{ refresh?: number }>()
const st = ref<RouterStatus | null>(null)
const error = ref('')

/** Pill label: drop the path, container suffix, and quant tag. The full id stays on the title. */
function short(id: string): string {
  const file = id.split(/[\\/]/).pop() || id
  const stem = file.replace(/\.(gguf|bin|safetensors)$/i, '')
  const compact = stem.replace(/-q\d[\w.]*/i, '')
  if (!compact) return file
  return compact.length > 24 ? compact.slice(0, 22) + '…' : compact
}

async function load() {
  try {
    st.value = await routerStatus()
    error.value = ''
  } catch (e: any) {
    error.value = `The router is not available: ${e?.message || e}`
  }
}
onMounted(load)
watch(() => props.refresh, load)
</script>

<style scoped>
.strip { display: flex; align-items: center; flex-wrap: wrap; gap: 6px 8px; padding: 7px 14px; border-bottom: 1px solid var(--border); background: var(--bg-elevated); }
.strip-label { font-size: 0.68rem; font-weight: 700; letter-spacing: 0.08em; text-transform: uppercase; color: var(--accent); }
.sep { opacity: 0.45; margin: 0 4px; }
</style>
