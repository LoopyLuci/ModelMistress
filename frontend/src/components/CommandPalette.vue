<template>
  <Teleport to="body">
    <div v-if="open" class="cp-backdrop" role="dialog" aria-modal="true" aria-label="Command palette" @click.self="close">
      <div class="cp-panel">
        <div class="cp-head">
          <svg class="cp-ico" viewBox="0 0 20 20" fill="none" aria-hidden="true">
            <circle cx="9" cy="9" r="6" stroke="currentColor" stroke-width="1.8" />
            <path d="M13.6 13.6L17.5 17.5" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" />
          </svg>
          <input
            ref="inputEl"
            v-model="query"
            type="text"
            class="cp-input"
            placeholder="Jump to view, switch agent, or run BrainBuilder / Research..."
            aria-label="Search commands"
            @keydown.down.prevent="move(1)"
            @keydown.up.prevent="move(-1)"
            @keydown.enter.prevent="runSelected"
            @keydown.esc.prevent="close"
          />
          <kbd class="cp-kbd">ESC</kbd>
        </div>
        <ul class="cp-list" role="listbox">
          <li
            v-for="(item, idx) in filtered"
            :key="item.id"
            role="option"
            :aria-selected="idx === cursor"
            class="cp-item"
            :class="{ active: idx === cursor }"
            @mouseenter="cursor = idx"
            @click="execute(item)"
          >
            <div class="cp-item-main">
              <span class="cp-title">{{ item.title }}</span>
              <span class="cp-desc">{{ item.description }}</span>
            </div>
            <span class="pill">{{ item.group }}</span>
          </li>
          <li v-if="!filtered.length" class="cp-empty">No matching commands.</li>
        </ul>
      </div>
    </div>
  </Teleport>
</template>

<script setup lang="ts">
import { computed, nextTick, ref, watch } from 'vue'
import { useRouter } from 'vue-router'

interface CommandItem {
  id: string
  title: string
  description: string
  group: string
  to?: string
  action?: () => void
}

const props = defineProps<{ open: boolean }>()
const emit = defineEmits<{ (e: 'close'): void; (e: 'toggle-theme'): void }>()

const router = useRouter()
const query = ref('')
const cursor = ref(0)
const inputEl = ref<HTMLInputElement | null>(null)

const items: CommandItem[] = [
  { id: 'chat', title: 'Chat Workspace', description: 'Unified Misty, Brainy, and Auto-Router chat', group: 'Workspace', to: '/' },
  { id: 'misty', title: 'Misty & Brainy Agent', description: 'Tool-calling agent sessions, environments, and skills', group: 'Workspace', to: '/misty' },
  { id: 'research', title: 'ReferenceEngine Research', description: 'Token-efficient local & web hybrid search with citations', group: 'Workspace', to: '/research' },
  { id: 'table', title: 'Agentic Round Table', description: 'Multi-agent discussion and consensus room', group: 'Workspace', to: '/table' },
  { id: 'models', title: 'Models Hub', description: 'Browse, load, quantize, and configure serving profiles', group: 'Models', to: '/models' },
  { id: 'overview', title: 'Routing & Telemetry', description: 'Live VRAM/RAM telemetry, agent roster, and route simulator', group: 'Routing', to: '/overview' },
  { id: 'providers', title: 'Providers & Clusters', description: 'Upstream providers, Ollama, and paired hubs', group: 'Models', to: '/providers' },
  { id: 'traces', title: 'Traces & Latency', description: 'Inspect request traces, token timings, and diffs', group: 'Observe', to: '/traces' },
  { id: 'thoughts', title: 'Thoughts', description: 'Reasoning traces and chain-of-thought inspection', group: 'Observe', to: '/thoughts' },
  { id: 'sentinel', title: 'Sentinel Safety', description: 'Activity monitor and guardrails', group: 'Observe', to: '/sentinel' },
  { id: 'knowledge', title: 'Knowledge Library', description: 'Knowledge modules, residency, and vocabulary', group: 'Studio', to: '/knowledge' },
  { id: 'data', title: 'Data Studio', description: 'Datasets and training corpus curation', group: 'Studio', to: '/data' },
  { id: 'factory', title: 'Asset Factory', description: 'Forge tasks and review queue', group: 'Studio', to: '/factory' },
  { id: 'speech', title: 'Media: Speech / Images / Vision', description: 'Audio tokens, TTS/STT, and multimodal tools', group: 'Studio', to: '/speech' },
  { id: 'settings', title: 'Settings', description: 'Hub configuration, serving defaults, and pairing', group: 'System', to: '/settings' },
  { id: 'theme', title: 'Toggle Dark / Light Theme', description: 'Switch between Obsidian Dark and Porcelain Light', group: 'System', action: () => emit('toggle-theme') },
]

const filtered = computed(() => {
  const q = query.value.trim().toLowerCase()
  if (!q) return items
  return items.filter(
    (i) =>
      i.title.toLowerCase().includes(q) ||
      i.description.toLowerCase().includes(q) ||
      i.group.toLowerCase().includes(q),
  )
})

watch(
  () => props.open,
  async (v) => {
    if (v) {
      query.value = ''
      cursor.value = 0
      await nextTick()
      inputEl.value?.focus()
    }
  },
)

watch(filtered, () => {
  cursor.value = 0
})

function close() {
  emit('close')
}

function move(delta: number) {
  const len = filtered.value.length
  if (!len) return
  cursor.value = (cursor.value + delta + len) % len
}

function execute(item: CommandItem) {
  close()
  if (item.to) router.push(item.to)
  else if (item.action) item.action()
}

function runSelected() {
  const item = filtered.value[cursor.value]
  if (item) execute(item)
}
</script>

<style scoped>
.cp-backdrop {
  position: fixed;
  inset: 0;
  z-index: 1200;
  background: rgba(5, 8, 15, 0.65);
  backdrop-filter: blur(6px);
  display: flex;
  align-items: flex-start;
  justify-content: center;
  padding-top: 11vh;
}
.cp-panel {
  width: min(600px, calc(100vw - 24px));
  background: var(--panel);
  border: 1px solid var(--border-strong);
  border-radius: var(--radius-lg);
  box-shadow: var(--shadow-md);
  overflow: hidden;
}
.cp-head {
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 12px 14px;
  border-bottom: 1px solid var(--border);
}
.cp-ico { width: 18px; height: 18px; color: var(--muted); flex-shrink: 0; }
.cp-input {
  flex: 1;
  border: none !important;
  background: transparent !important;
  box-shadow: none !important;
  padding: 2px 0 !important;
  font-size: 0.96rem;
}
.cp-kbd {
  font-family: var(--mono);
  font-size: 0.7rem;
  padding: 2px 6px;
  border-radius: 5px;
  border: 1px solid var(--border);
  background: var(--panel-2);
  color: var(--muted);
}
.cp-list {
  list-style: none;
  margin: 0;
  padding: 6px;
  max-height: 360px;
  overflow-y: auto;
}
.cp-item {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  padding: 9px 12px;
  border-radius: var(--radius-sm);
  cursor: pointer;
}
.cp-item.active {
  background: var(--accent-soft);
}
.cp-item-main { display: flex; flex-direction: column; min-width: 0; }
.cp-title { font-weight: 600; font-size: 0.88rem; }
.cp-desc { font-size: 0.78rem; color: var(--muted); white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
.cp-empty { padding: 20px; text-align: center; color: var(--muted); font-size: 0.86rem; }
</style>
