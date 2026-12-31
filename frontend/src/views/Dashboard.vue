<template>
  <div class="page">
    <div class="row bar">
      <div class="grow">
        <h2>Routing &amp; Telemetry</h2>
        <p class="muted small">Live hub health, GPU courtesy headroom, Misty &amp; Brainy agent roster, and interactive route simulator.</p>
      </div>
      <span class="pill" :class="up ? 'good' : 'bad'">
        <span class="status-dot" :class="up ? 'live' : 'dead'"></span>
        {{ up ? 'Hub Running' : 'Hub Unreachable' }}
      </span>
      <button type="button" class="btn sm" @click="tick">Refresh</button>
    </div>

    <p v-if="error" class="error-box" role="alert">{{ error }}</p>

    <!-- KPI Telemetry Strip -->
    <div v-if="st" class="kpi-grid">
      <div class="kpi-card">
        <span class="kpi-label">Hub Service</span>
        <span class="kpi-value">v{{ st.version }}</span>
        <span class="kpi-sub">Up {{ dur(st.uptime_s) }} · PID {{ st.pid }}</span>
      </div>
      <div class="kpi-card">
        <span class="kpi-label">Loaded Models</span>
        <span class="kpi-value">{{ st.loaded?.length || 0 }} <span class="small muted">/ {{ st.models_known }}</span></span>
        <span class="kpi-sub">Engine: llama.cpp {{ st.llama_version || '' }}</span>
      </div>
      <div class="kpi-card">
        <span class="kpi-label">System RAM</span>
        <span class="kpi-value">{{ st.system ? gb(st.system.total_mb - st.system.available_mb) : '—' }}</span>
        <div v-if="st.system" class="meter" style="margin-top: 6px">
          <div class="meter-fill" :style="{ width: ramPct + '%' }"></div>
        </div>
        <span v-if="st.system" class="kpi-sub">of {{ gb(st.system.total_mb) }} ({{ ramPct }}%)</span>
      </div>
      <div class="kpi-card">
        <span class="kpi-label">Active GPU Buffers</span>
        <span class="kpi-value">{{ gpuTotal ? gb(gpuTotal) : '0 MB' }}</span>
        <span class="kpi-sub">Courtesy ceiling: &le;72% VRAM · &le;65% compute</span>
      </div>
    </div>

    <!-- Agent Roster (Misty & Brainy) -->
    <section v-if="agentsData?.agents?.length" class="card">
      <div class="row bar">
        <h3 class="grow">Agent Roster</h3>
        <router-link class="btn sm primary" to="/">Open Unified Chat</router-link>
      </div>
      <div class="agent-grid">
        <article v-for="a in agentsData.agents" :key="a.id" class="agent-card">
          <div class="row" style="margin-bottom: 6px">
            <strong style="font-size: 1rem">{{ a.name }}</strong>
            <span class="pill" :class="a.ready ? 'ok' : 'warn'">{{ a.ready ? 'ready' : 'not installed' }}</span>
            <span v-if="a.loaded" class="pill cyan">loaded</span>
            <span class="grow"></span>
            <span class="pill accent">{{ a.role }}</span>
          </div>
          <p class="muted small" style="margin-bottom: 8px">{{ a.tagline }}</p>
          <div class="mono small" style="margin-bottom: 8px">Default: {{ a.default_model }}</div>
          <div class="row">
            <span v-for="cap in a.capabilities" :key="cap" class="pill">{{ cap }}</span>
          </div>
        </article>
      </div>
    </section>

    <div class="dash-grid">
      <!-- Interactive Route Simulator -->
      <section class="card">
        <h3>Interactive Route Simulator</h3>
        <p class="muted small" style="margin-bottom: 10px">Test how ModelMistress classifies a prompt, detects domain signals, and selects a role &amp; fallback.</p>
        <form class="sim-form" @submit.prevent="simulateRoute">
          <input v-model="simPrompt" type="text" placeholder="e.g. Distill omni-v7 2GB from the 8GB teacher with GPU courtesy..." aria-label="Prompt to simulate" />
          <div class="row">
            <label class="row small muted">
              <input v-model="simImage" type="checkbox" /> Image attached
            </label>
            <span class="grow"></span>
            <button type="submit" class="btn primary sm" :disabled="simBusy || !simPrompt.trim()">
              {{ simBusy ? 'Routing...' : 'Explain Route' }}
            </button>
          </div>
        </form>
        <div v-if="simResult" class="sim-out">
          <div class="row" style="margin-bottom: 8px">
            <span class="pill accent">Agent: {{ simResult.recommended_agent }}</span>
            <span class="pill ok">Role: {{ simResult.chosen_role || 'none' }}</span>
            <span class="pill cyan">Model: {{ simResult.chosen_model || 'none' }}</span>
            <span class="pill">{{ simResult.input_tokens }} tok</span>
          </div>
          <div v-if="simResult.signals?.length" class="row" style="margin-bottom: 8px">
            <span class="muted small">Signals:</span>
            <span v-for="sig in simResult.signals" :key="sig" class="pill">{{ sig }}</span>
          </div>
          <p class="small muted">Reason: {{ simResult.reason || 'default policy' }}</p>
          <p v-if="simResult.fallback" class="small muted">
            Fallback: <span class="mono">{{ simResult.fallback.role }} &rarr; {{ simResult.fallback.model }}</span>
          </p>
        </div>
        <p v-else class="sim-empty muted small">Type a prompt to see the agent, role, signals, and fallback chain. Nothing is sent to a model.</p>
      </section>

      <!-- Role Bindings & Overrides -->
      <section class="card">
        <h3>Router Role Bindings</h3>
        <div v-if="roles.length" class="tablewrap">
          <table class="t bindings">
            <thead>
              <tr>
                <th>Role</th>
                <th>Model</th>
                <th>Status</th>
                <th>Override</th>
              </tr>
            </thead>
            <tbody>
              <tr v-for="r in roles" :key="r.role">
                <td><strong class="mono">{{ r.role }}</strong></td>
                <td class="mono model-id" :title="r.model || 'No model bound'"><span>{{ r.model || '—' }}</span></td>
                <td>
                  <span class="pill" :class="r.status === 'ready' ? 'ok' : 'warn'">{{ r.status }}</span>
                  <span v-if="r.loaded" class="pill cyan" style="margin-left: 4px">loaded</span>
                </td>
                <td>
                  <div class="override-row">
                    <input
                      v-model="overrideDraft[r.role]"
                      type="text"
                      placeholder="Model id"
                      :title="'Pin a model id for ' + r.role + ', or leave this empty and press Set to clear the pin'"
                      :aria-label="'Override for ' + r.role"
                    />
                    <button type="button" class="btn sm" @click="applyOverride(r.role)">Set</button>
                  </div>
                </td>
              </tr>
            </tbody>
          </table>
        </div>
        <p v-else class="muted small">Waiting for router status...</p>
      </section>
    </div>

    <!-- Loaded Models -->
    <section v-if="st" class="card">
      <div class="row bar">
        <h3 class="grow">Loaded Models</h3>
        <router-link class="btn sm" to="/models">Manage Models</router-link>
      </div>
      <div v-if="!st.loaded?.length" class="empty-state">
        <h4>No models currently loaded</h4>
        <p class="small"><router-link to="/models">Load a model</router-link> or start a <router-link to="/">chat</router-link> to auto-load on demand.</p>
      </div>
      <div v-for="l in st.loaded" :key="l.model" class="loaded-row">
        <strong class="mono">{{ l.model }}</strong>
        <span v-if="l.rss_mb != null" class="pill">{{ gb(l.rss_mb) }} RAM</span>
        <span v-for="b in l.buffers" :key="b.what" class="pill cyan">{{ b.what }} {{ gb(b.mib) }}</span>
        <span class="grow"></span>
        <span class="muted small">up {{ dur(l.uptime_s) }} · idle {{ dur(l.idle_s) }}</span>
      </div>
    </section>
  </div>
</template>

<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, reactive, ref } from 'vue'
import { call } from '@/transport'
import { routerAgents, routerExplain, routerSetRole } from '@/brainbuilder'

const st = ref<any>(null)
const agentsData = ref<any>(null)
const up = ref(true)
const error = ref('')
let timer: number | undefined

const simPrompt = ref('')
const simImage = ref(false)
const simBusy = ref(false)
const simResult = ref<any>(null)
const overrideDraft = reactive<Record<string, string>>({})

const gb = (mb: number) => (mb >= 1024 ? `${(mb / 1024).toFixed(1)} GB` : `${Math.round(mb)} MB`)
const dur = (s: number) =>
  s < 120 ? `${s} s` : s < 7200 ? `${Math.round(s / 60)} min` : s < 172800 ? `${(s / 3600).toFixed(1)} h` : `${(s / 86400).toFixed(1)} d`

const ramPct = computed(() => {
  if (!st.value?.system?.total_mb) return 0
  return Math.min(100, Math.round(((st.value.system.total_mb - st.value.system.available_mb) / st.value.system.total_mb) * 100))
})

const gpuTotal = computed(() =>
  (st.value?.loaded || []).reduce(
    (n: number, l: any) =>
      n +
      (l.buffers || [])
        .filter((b: any) => !/^(CPU|Vulkan_Host|CUDA_Host)/i.test(b.what))
        .reduce((m: number, b: any) => m + b.mib, 0),
    0,
  ),
)

const roles = computed(() => agentsData.value?.roles || [])

async function tick() {
  try {
    const [statusRes, agRes] = await Promise.all([
      call('service.status', {}),
      routerAgents().catch(() => null),
    ])
    st.value = statusRes
    if (agRes) {
      agentsData.value = agRes
      const ov = (agRes as any).overrides || {}
      for (const r of (agRes as any).roles || []) {
        if (!(r.role in overrideDraft)) {
          overrideDraft[r.role] = ov[r.role] || ''
        }
      }
    }
    up.value = true
    error.value = ''
  } catch (e: any) {
    up.value = false
    error.value = String(e?.message || e)
  }
}

async function simulateRoute() {
  if (!simPrompt.value.trim()) return
  simBusy.value = true
  try {
    simResult.value = await routerExplain(simPrompt.value.trim(), simImage.value)
  } catch (e: any) {
    error.value = String(e?.message || e)
  } finally {
    simBusy.value = false
  }
}

async function applyOverride(role: string) {
  try {
    await routerSetRole(role, (overrideDraft[role] || '').trim())
    await tick()
  } catch (e: any) {
    error.value = String(e?.message || e)
  }
}

onMounted(() => {
  tick()
  timer = window.setInterval(tick, 4000)
})
onBeforeUnmount(() => window.clearInterval(timer))
</script>

<style scoped>
.agent-grid {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(290px, 1fr));
  gap: 12px;
}
.agent-card {
  background: var(--bg-elevated);
  border: 1px solid var(--border);
  border-radius: var(--radius-md);
  padding: 14px;
}
.dash-grid {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(380px, 1fr));
  gap: 14px;
}
.sim-form { display: flex; flex-direction: column; gap: 8px; margin-bottom: 10px; }
.sim-form input[type='text'] { width: 100%; }
.sim-empty { margin: 0; padding: 10px 2px 2px; }
.sim-out {
  background: var(--bg-elevated);
  border: 1px solid var(--border);
  border-radius: var(--radius-md);
  padding: 12px;
}
.bindings { table-layout: fixed; }
.bindings th:nth-child(1), .bindings td:nth-child(1) { width: 64px; }
.bindings th:nth-child(2), .bindings td:nth-child(2) { width: 26%; }
.bindings th:nth-child(3), .bindings td:nth-child(3) { width: 156px; white-space: nowrap; }
.model-id span { display: block; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.override-row { display: flex; gap: 6px; align-items: center; min-width: 0; }
.override-row input { flex: 1 1 auto; min-width: 0; width: 100%; padding: 4px 8px; font-size: 0.78rem; }
.loaded-row {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
  padding: 8px 10px;
  border-radius: var(--radius-sm);
  background: var(--bg-elevated);
  border: 1px solid var(--border);
  margin-bottom: 6px;
}
</style>
