<template>
  <div class="app-frame" :class="{ collapsed }">
    <a href="#main" class="skip" @click.prevent="focusMain">Skip to content</a>

    <!-- Collapsible Left Navigation Rail -->
    <aside class="sidebar" aria-label="Main navigation">
      <div class="brand-row">
        <router-link to="/" class="brand-link" title="ModelMistress">
          <img :src="appIcon" alt="ModelMistress" class="brand-icon" />
          <div v-if="!collapsed" class="brand-text">
            <strong>ModelMistress</strong>
            <span class="brand-sub">Hub &amp; Agents</span>
          </div>
        </router-link>
        <button
          type="button"
          class="btn ghost sm collapse-btn"
          :title="collapsed ? 'Expand sidebar' : 'Collapse sidebar'"
          :aria-label="collapsed ? 'Expand sidebar' : 'Collapse sidebar'"
          @click="collapsed = !collapsed"
        >
          {{ collapsed ? '&raquo;' : '&laquo;' }}
        </button>
      </div>

      <nav class="nav-scroll" aria-label="main">
        <div v-for="sec in sections" :key="sec.title" class="nav-section">
          <div v-if="!collapsed" class="nav-section-title">{{ sec.title }}</div>
          <router-link
            v-for="g in sec.items"
            :key="g.to"
            :to="g.to"
            active-class="x"
            exact-active-class="x"
            class="nav-item"
            :class="{ 'router-link-active': g === active }"
            :aria-current="g === active ? 'page' : undefined"
            :title="collapsed ? g.label : undefined"
          >
            <span class="nav-glyph" aria-hidden="true">{{ g.glyph }}</span>
            <span v-if="!collapsed" class="nav-label">{{ g.label }}</span>
            <span v-if="!collapsed && g.badge" class="pill accent nav-badge">{{ g.badge }}</span>
          </router-link>
        </div>
      </nav>

      <div class="sidebar-foot">
        <button type="button" class="btn sm cmd-btn" @click="paletteOpen = true" title="Command Palette (Ctrl+K)">
          <span v-if="!collapsed">Command Palette</span>
          <kbd class="kbd">Ctrl K</kbd>
        </button>
      </div>
    </aside>

    <!-- Main Workspace Column -->
    <div class="workspace">
      <header class="topbar">
        <div class="row grow">
          <strong class="page-crumb">{{ active?.label || 'ModelMistress' }}</strong>
          <nav v-if="active && active.pages.length > 1" class="subtabs" :aria-label="`${active.label} pages`">
            <router-link
              v-for="p in active.pages"
              :key="p.to"
              :to="p.to"
              active-class="x"
              exact-active-class="x"
              class="subtab"
              :class="{ 'router-link-active': p === activePage }"
            >
              {{ p.label }}
            </router-link>
          </nav>
        </div>

        <div class="row telemetry-strip" aria-label="Live telemetry">
          <router-link to="/overview" class="pill" :class="hubUp ? 'ok' : 'warn'" title="Hub status and routing telemetry">
            <span class="status-dot" :class="hubUp ? 'live' : 'warn'"></span>
            {{ hubUp ? `Hub · ${loadedCount} loaded` : 'Hub offline' }}
          </router-link>
          <span v-if="vramLabel" class="pill cyan" title="Active GPU buffer usage">{{ vramLabel }}</span>
          <router-link to="/research" class="pill" :class="refUp ? 'ok' : ''" title="ReferenceEngine status">
            RefEngine {{ refUp ? 'on' : 'idle' }}
          </router-link>
          <button class="btn sm" :title="`Switch to ${dark ? 'light' : 'dark'}`" @click="toggle">
            {{ dark ? 'Light' : 'Dark' }}
          </button>
          <button v-if="!tauri && auth.token" class="btn sm" @click="signOut()">Sign out</button>
        </div>
      </header>

      <main id="main" class="content">
        <TokenGate v-if="gate" />
        <router-view v-else />
      </main>
    </div>

    <CommandPalette :open="paletteOpen" @close="paletteOpen = false" @toggle-theme="toggle" />
  </div>
</template>

<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref } from 'vue'
import { useRoute } from 'vue-router'
import TokenGate from '@/components/TokenGate.vue'
import CommandPalette from '@/components/CommandPalette.vue'
import { auth, call, inTauri, signOut } from '@/transport'
import appIcon from '@/assets/icon.png'

interface NavGroup {
  label: string
  to: string
  glyph: string
  badge?: string
  pages: { label: string; to: string }[]
}

const sections: { title: string; items: NavGroup[] }[] = [
  {
    title: 'Workspace',
    items: [
      { label: 'Chat', to: '/', glyph: '◆', pages: [{ label: 'Chat', to: '/' }] },
      {
        label: 'Misty & Brainy',
        to: '/misty',
        glyph: '✦',
        pages: [
          { label: 'Agent Chat', to: '/misty' },
          { label: 'Environments', to: '/misty/environments' },
          { label: 'Setup & Status', to: '/misty/system' },
        ],
      },
      { label: 'Research', to: '/research', glyph: '◎', badge: 'Ref', pages: [{ label: 'ReferenceEngine', to: '/research' }] },
      { label: 'Round Table', to: '/table', glyph: '◈', pages: [{ label: 'Round Table', to: '/table' }] },
    ],
  },
  {
    title: 'Models & Routing',
    items: [
      {
        label: 'Models',
        to: '/models',
        glyph: '⬡',
        pages: [
          { label: 'Models', to: '/models' },
          { label: 'Providers', to: '/providers' },
        ],
      },
      { label: 'Routing & Status', to: '/overview', glyph: '⚡', pages: [{ label: 'Routing & Telemetry', to: '/overview' }] },
    ],
  },
  {
    title: 'Observability',
    items: [
      { label: 'Traces', to: '/traces', glyph: '⟐', pages: [{ label: 'Traces', to: '/traces' }] },
      { label: 'Thoughts', to: '/thoughts', glyph: '◐', pages: [{ label: 'Thoughts', to: '/thoughts' }] },
      { label: 'Sentinel', to: '/sentinel', glyph: '⛨', pages: [{ label: 'Activity & Safety', to: '/sentinel' }] },
    ],
  },
  {
    title: 'Studio',
    items: [
      {
        label: 'Knowledge',
        to: '/knowledge',
        glyph: '▤',
        pages: [
          { label: 'Library', to: '/knowledge' },
          { label: 'Residency', to: '/residency' },
          { label: 'Vocabulary', to: '/vocabulary' },
        ],
      },
      { label: 'Data', to: '/data', glyph: '▦', pages: [{ label: 'Data Studio', to: '/data' }] },
      {
        label: 'Factory',
        to: '/factory',
        glyph: '⚙',
        pages: [
          { label: 'Tasks', to: '/factory' },
          { label: 'Review Queue', to: '/factory/review' },
        ],
      },
      {
        label: 'Media',
        to: '/speech',
        glyph: '♫',
        pages: [
          { label: 'Speech', to: '/speech' },
          { label: 'Images', to: '/images' },
          { label: 'Vision', to: '/vision' },
        ],
      },
    ],
  },
  {
    title: 'System',
    items: [
      {
        label: 'Settings',
        to: '/settings',
        glyph: '☰',
        pages: [
          { label: 'Settings', to: '/settings' },
          { label: 'Routing & Status', to: '/overview' },
        ],
      },
    ],
  },
]

const groups = sections.flatMap((s) => s.items)
const route = useRoute()
const within = (path: string, base: string) => path === base || (base !== '/' && path.startsWith(base + '/'))
const active = computed(() => groups.find((g) => g.pages.some((p) => within(route.path, p.to))) || groups[0])
const activePage = computed(() =>
  [...(active.value?.pages || [])].sort((a, b) => b.to.length - a.to.length).find((p) => within(route.path, p.to)),
)

const focusMain = () => {
  const m = document.getElementById('main')
  m?.setAttribute('tabindex', '-1')
  m?.focus()
}

const tauri = inTauri()
const gate = computed(() => !tauri && !auth.token)
const collapsed = ref(false)
const paletteOpen = ref(false)

const dark = ref(document.documentElement.dataset.theme !== 'light')
const toggle = () => {
  dark.value = !dark.value
  document.documentElement.dataset.theme = dark.value ? 'dark' : 'light'
  try {
    localStorage.setItem('mm.theme', dark.value ? 'dark' : 'light')
  } catch {}
}

const hubUp = ref(false)
const loadedCount = ref(0)
const vramLabel = ref('')
const refUp = ref(false)
let telemetryTimer: number | undefined

async function pollTelemetry() {
  if (gate.value) return
  try {
    const st: any = await call('service.status', {})
    hubUp.value = true
    loadedCount.value = (st?.loaded || []).length
    const gpuMb = (st?.loaded || []).reduce(
      (n: number, l: any) =>
        n +
        (l.buffers || [])
          .filter((b: any) => !/^(CPU|Vulkan_Host|CUDA_Host)/i.test(b.what))
          .reduce((m: number, b: any) => m + (b.mib || 0), 0),
      0,
    )
    vramLabel.value = gpuMb > 0 ? (gpuMb >= 1024 ? `VRAM ${(gpuMb / 1024).toFixed(1)} GB` : `VRAM ${Math.round(gpuMb)} MB`) : ''
  } catch {
    hubUp.value = false
    vramLabel.value = ''
  }
  try {
    const rh: any = await call('refengine.health', {})
    refUp.value = Boolean(rh?.ok)
  } catch {
    refUp.value = false
  }
}

function onKeydown(e: KeyboardEvent) {
  if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'k') {
    e.preventDefault()
    paletteOpen.value = !paletteOpen.value
  }
}

onMounted(() => {
  try {
    const saved = localStorage.getItem('mm.theme')
    if (saved === 'light' || saved === 'dark') {
      dark.value = saved === 'dark'
      document.documentElement.dataset.theme = saved
    }
  } catch {}
  window.addEventListener('keydown', onKeydown)
  pollTelemetry()
  telemetryTimer = window.setInterval(pollTelemetry, 8000)
})

onBeforeUnmount(() => {
  window.removeEventListener('keydown', onKeydown)
  if (telemetryTimer) window.clearInterval(telemetryTimer)
})
</script>

<style scoped>
.app-frame {
  display: grid;
  grid-template-columns: 232px 1fr;
  min-height: 100vh;
  background: var(--bg);
}
.app-frame.collapsed {
  grid-template-columns: 66px 1fr;
}
.skip {
  position: absolute;
  left: -9999px;
}
.skip:focus {
  left: 12px;
  top: 10px;
  z-index: 2000;
  background: var(--accent);
  color: var(--accent-text);
  padding: 6px 12px;
  border-radius: var(--radius-sm);
}
.sidebar {
  background: var(--bg-elevated);
  border-right: 1px solid var(--border);
  display: flex;
  flex-direction: column;
  height: 100vh;
  position: sticky;
  top: 0;
  overflow: hidden;
}
.brand-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding: 12px 12px 10px;
  border-bottom: 1px solid var(--border);
}
.brand-link {
  display: flex;
  align-items: center;
  gap: 10px;
  color: var(--fg);
  text-decoration: none;
  min-width: 0;
}
.brand-link:hover { text-decoration: none; }
.brand-icon {
  width: 30px;
  height: 30px;
  border-radius: 8px;
  object-fit: cover;
  flex-shrink: 0;
  box-shadow: 0 2px 8px rgba(124, 108, 255, 0.3);
}
.brand-text { display: flex; flex-direction: column; line-height: 1.15; min-width: 0; }
.brand-text strong { font-size: 0.94rem; letter-spacing: -0.02em; }
.brand-sub { font-size: 0.7rem; color: var(--muted); }
.collapse-btn { padding: 3px 7px; }
.nav-scroll {
  flex: 1;
  overflow-y: auto;
  padding: 10px 8px;
}
.nav-section { margin-bottom: 12px; }
.nav-section-title {
  font-size: 0.68rem;
  font-weight: 600;
  text-transform: uppercase;
  letter-spacing: 0.06em;
  color: var(--subtle);
  padding: 4px 10px;
}
.nav-item {
  display: flex;
  align-items: center;
  gap: 9px;
  padding: 7px 10px;
  margin-bottom: 2px;
  border-radius: var(--radius-sm);
  color: var(--muted);
  font-size: 0.85rem;
  font-weight: 500;
  text-decoration: none;
  transition: background 120ms ease, color 120ms ease;
}
.nav-item:hover {
  background: var(--panel-2);
  color: var(--fg);
  text-decoration: none;
}
.nav-item.router-link-active {
  background: var(--accent-soft);
  color: var(--fg);
}
.nav-glyph { width: 16px; text-align: center; font-size: 0.85rem; color: var(--accent); flex-shrink: 0; }
.nav-label { flex: 1; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
.nav-badge { font-size: 0.66rem; padding: 0 6px; }
.sidebar-foot {
  padding: 10px;
  border-top: 1px solid var(--border);
}
.cmd-btn {
  width: 100%;
  justify-content: space-between;
  background: var(--panel);
}
.kbd {
  font-family: var(--mono);
  font-size: 0.68rem;
  padding: 1px 5px;
  border-radius: 4px;
  border: 1px solid var(--border);
  background: var(--panel-2);
  color: var(--muted);
}
.workspace {
  display: flex;
  flex-direction: column;
  min-width: 0;
  min-height: 100vh;
}
.topbar {
  height: 50px;
  display: flex;
  align-items: center;
  gap: 12px;
  padding: 0 20px;
  background: var(--bg-elevated);
  border-bottom: 1px solid var(--border);
  position: sticky;
  top: 0;
  z-index: 40;
}
.page-crumb { font-size: 0.92rem; letter-spacing: -0.01em; }
.subtabs { display: flex; gap: 4px; margin-left: 10px; }
.subtab {
  padding: 4px 10px;
  border-radius: var(--radius-sm);
  font-size: 0.8rem;
  color: var(--muted);
  text-decoration: none;
}
.subtab:hover { background: var(--panel-2); color: var(--fg); text-decoration: none; }
.subtab.router-link-active { background: var(--accent-soft); color: var(--fg); font-weight: 600; }
.telemetry-strip { gap: 6px; flex-wrap: nowrap; }
.content { flex: 1; min-width: 0; }

@media (max-width: 820px) {
  .app-frame { grid-template-columns: 1fr; }
  .sidebar { position: static; height: auto; border-right: none; border-bottom: 1px solid var(--border); }
  .telemetry-strip { display: none; }
}
</style>
