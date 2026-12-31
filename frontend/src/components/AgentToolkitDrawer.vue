<template>
  <section class="toolkit-bar" aria-label="Agent and BrainBuilder toolkit">
    <div class="row toolkit-top">
      <div class="persona-group" role="group" aria-label="Active agent persona">
        <button
          type="button"
          class="persona-pill"
          :class="{ on: activePersona === 'auto' }"
          @click="pickPersona('auto')"
          title="Automatic model router (fast / main / deep)"
        >
          <span class="dot dot-auto"></span> Auto Router
        </button>
        <button
          type="button"
          class="persona-pill"
          :class="{ on: activePersona === 'misty' }"
          @click="pickPersona('misty')"
          title="Misty agent (omni-v7 default)"
        >
          <span class="dot dot-misty"></span> Misty <span class="mono small muted">omni-v7</span>
        </button>
        <button
          type="button"
          class="persona-pill"
          :class="{ on: activePersona === 'brainy' }"
          @click="pickPersona('brainy')"
          title="Brainy agent (model architecture, distillation & training specialist)"
        >
          <span class="dot dot-brainy"></span> Brainy <span class="mono small muted">4B</span>
        </button>
      </div>

      <span class="grow"></span>

      <button type="button" class="btn sm" :class="{ primary: drawer === 'bb' }" @click="toggle('bb')">
        BrainBuilder
      </button>
      <button type="button" class="btn sm" :class="{ primary: drawer === 'ref' }" @click="toggle('ref')">
        ReferenceEngine
      </button>
    </div>

    <!-- BrainBuilder Action Drawer -->
    <div v-if="drawer === 'bb'" class="drawer-body">
      <div class="row tab-row">
        <button v-for="t in BB_TABS" :key="t.id" type="button" class="btn sm" :class="{ primary: bbTab === t.id }" @click="bbTab = t.id">
          {{ t.label }}
        </button>
        <span class="grow"></span>
        <button type="button" class="btn sm ghost" @click="drawer = ''">Close</button>
      </div>

      <p v-if="bbError" class="error-box">{{ bbError }}</p>

      <!-- Models Browser -->
      <div v-if="bbTab === 'models'" class="bb-pane">
        <div class="row">
          <input v-model="modelFilter" type="text" class="grow" placeholder="Filter local GGUFs & checkpoints (e.g. omni-v7, brainy, qwen)..." @keydown.enter="loadModels" />
          <button type="button" class="btn primary sm" :disabled="bbBusy" @click="loadModels">{{ bbBusy ? 'Scanning...' : 'Browse Models' }}</button>
        </div>
        <div v-if="bbModels.length" class="mini-list">
          <div v-for="m in bbModels.slice(0, 12)" :key="m.path" class="mini-row">
            <div class="grow">
              <strong class="mono">{{ m.name }}</strong>
              <span class="muted small"> · {{ m.path }}</span>
            </div>
            <span class="pill accent">{{ m.family }}</span>
            <span class="pill">{{ m.size_mb >= 1024 ? (m.size_mb / 1024).toFixed(2) + ' GB' : m.size_mb.toFixed(0) + ' MB' }}</span>
            <button type="button" class="btn sm" @click="$emit('inject', 'Inspect and evaluate model: ' + m.path)">Ask</button>
          </div>
        </div>
        <p v-else class="muted small">Click Browse Models to scan D:\Models, E:\AIModels, C:\AIModels, X:\models, and BrainBuilder outputs.</p>
      </div>

      <!-- Distill -->
      <div v-else-if="bbTab === 'distill'" class="bb-pane">
        <div class="row">
          <input v-model="distillTeacher" type="text" class="grow" placeholder="Teacher (e.g. omni-v7-8gb)" aria-label="Teacher model" />
          <input v-model="distillStudent" type="text" class="grow" placeholder="Student (e.g. omni-v7-2gb)" aria-label="Student model" />
          <input v-model.number="distillEpochs" type="number" min="1" max="20" style="width: 78px" aria-label="Epochs" title="Epochs" />
          <button type="button" class="btn primary sm" :disabled="bbBusy" @click="runDistill">Plan Distillation</button>
        </div>
        <p class="muted small">Enforces GPU courtesy caps (&le;65% compute, &le;72% VRAM, BelowNormal priority) and Truthful-AI data filtering.</p>
      </div>

      <!-- Design / Plan -->
      <div v-else-if="bbTab === 'design'" class="bb-pane">
        <div class="row">
          <input v-model="designGoal" type="text" class="grow" placeholder="Describe the model to design (e.g. ultra-fast 2B vision+audio game agent)..." @keydown.enter="runDesign" />
          <button type="button" class="btn primary sm" :disabled="bbBusy || !designGoal.trim()" @click="runDesign">Design Hybrid</button>
        </div>
      </div>

      <!-- Benchmark & Promote -->
      <div v-else-if="bbTab === 'bench'" class="bb-pane">
        <div class="row">
          <input v-model="benchModel" type="text" class="grow" placeholder="Candidate model ID or GGUF path (e.g. omni-v7-2gb)" />
          <button type="button" class="btn sm" :disabled="bbBusy" @click="runBenchmark">Check Benchmarks</button>
          <button type="button" class="btn primary sm" :disabled="bbBusy || !benchModel.trim()" @click="runPromote">Queue Promotion Gate</button>
        </div>
      </div>

      <!-- Status -->
      <div v-else-if="bbTab === 'status'" class="bb-pane">
        <div class="row">
          <button type="button" class="btn primary sm" :disabled="bbBusy" @click="runStatus">{{ bbBusy ? 'Loading...' : 'Refresh BrainBuilder Status' }}</button>
          <span class="muted small">Reads saved hybrid specs, recent run logs, and experiment metrics.</span>
        </div>
      </div>

      <div v-if="bbResult" class="bb-output">
        <div class="row" style="margin-bottom: 6px">
          <span class="pill ok">BrainBuilder result</span>
          <span class="grow"></span>
          <button type="button" class="btn sm" @click="$emit('inject', 'Analyze this BrainBuilder result:\n\n' + bbResult)">Send to Chat</button>
        </div>
        <pre class="mini-pre">{{ bbResult }}</pre>
      </div>
    </div>

    <!-- ReferenceEngine Quick-Ground Drawer -->
    <div v-if="drawer === 'ref'" class="drawer-body">
      <div class="row">
        <input
          v-model="refQuery"
          type="text"
          class="grow"
          placeholder="Token-efficient search across local docs, GitHub, web & academic..."
          @keydown.enter="runRefSearch"
        />
        <select v-model="refSource" aria-label="Source filter">
          <option value="all">All sources</option>
          <option value="local">Local files</option>
          <option value="web">Web</option>
          <option value="github">GitHub</option>
          <option value="academic">Academic</option>
        </select>
        <button type="button" class="btn primary sm" :disabled="refBusy || !refQuery.trim()" @click="runRefSearch">
          {{ refBusy ? 'Searching...' : 'Search' }}
        </button>
        <button type="button" class="btn sm ghost" @click="drawer = ''">Close</button>
      </div>

      <p v-if="refError" class="error-box" style="margin-top: 8px">{{ refError }}</p>

      <div v-if="refData" style="margin-top: 10px">
        <div class="row" style="margin-bottom: 8px">
          <span class="pill" :class="refData.ok ? 'ok' : 'warn'">{{ refData.hits?.length || 0 }} hits</span>
          <span v-if="refData.compression" class="pill cyan">
            {{ refData.compression.compressed_tokens }} tok (saved {{ refData.compression.savings_pct }}%)
          </span>
          <span v-if="refData.cached" class="pill accent">cache hit</span>
          <span class="grow"></span>
          <button
            v-if="refData.context_block"
            type="button"
            class="btn primary sm"
            @click="$emit('inject', 'Grounded ReferenceEngine context:\n' + refData.context_block + '\n\nQuestion: ')"
          >
            Inject Citations into Prompt
          </button>
        </div>
        <div v-if="refData.hits?.length" class="mini-list">
          <div v-for="h in refData.hits.slice(0, 6)" :key="h.index" class="mini-row">
            <div class="grow">
              <strong>[{{ h.index }}] {{ h.title }}</strong>
              <span class="pill" style="margin-left: 6px">{{ h.source_type }}</span>
              <div class="muted small">{{ h.snippet }}</div>
            </div>
            <span class="mono small">{{ (h.score * 100).toFixed(0) }}%</span>
          </div>
        </div>
        <p v-else-if="!refData.reachable" class="muted small">
          {{ refData.error }} — <router-link to="/research">Open Research Workbench</router-link>
        </p>
      </div>
    </div>
  </section>
</template>

<script setup lang="ts">
import { ref } from 'vue'
import {
  bbBenchmark,
  bbBrowseModels,
  bbDesignHybrid,
  bbDistill,
  bbPromote,
  bbStatus,
  type LocalModelArtifact,
} from '@/brainbuilder'
import { refSearch, type RefSearchResult } from '@/refengine'

const emit = defineEmits<{
  (e: 'persona', persona: 'auto' | 'misty' | 'brainy'): void
  (e: 'inject', text: string): void
}>()

const activePersona = ref<'auto' | 'misty' | 'brainy'>('auto')
const drawer = ref<'' | 'bb' | 'ref'>('')

const BB_TABS = [
  { id: 'models', label: 'Browse Models' },
  { id: 'distill', label: 'Distill' },
  { id: 'design', label: 'Design Hybrid' },
  { id: 'bench', label: 'Benchmark & Promote' },
  { id: 'status', label: 'Status' },
] as const

const bbTab = ref<(typeof BB_TABS)[number]['id']>('models')
const bbBusy = ref(false)
const bbError = ref('')
const bbResult = ref('')
const bbModels = ref<LocalModelArtifact[]>([])
const modelFilter = ref('omni-v7')
const distillTeacher = ref('omni-v7-8gb')
const distillStudent = ref('omni-v7-2gb')
const distillEpochs = ref(3)
const designGoal = ref('')
const benchModel = ref('omni-v7-2gb')

const refQuery = ref('')
const refSource = ref('all')
const refBusy = ref(false)
const refError = ref('')
const refData = ref<RefSearchResult | null>(null)

function pickPersona(p: 'auto' | 'misty' | 'brainy') {
  activePersona.value = p
  emit('persona', p)
}

function toggle(which: 'bb' | 'ref') {
  drawer.value = drawer.value === which ? '' : which
}

async function runOp(fn: () => Promise<unknown>) {
  bbBusy.value = true
  bbError.value = ''
  try {
    const res = await fn()
    bbResult.value = JSON.stringify(res, null, 2).slice(0, 3200)
  } catch (e: unknown) {
    bbError.value = e instanceof Error ? e.message : String(e)
  } finally {
    bbBusy.value = false
  }
}

async function loadModels() {
  bbBusy.value = true
  bbError.value = ''
  try {
    const res = await bbBrowseModels(modelFilter.value.trim(), 40)
    bbModels.value = res.models || []
    bbResult.value = ''
  } catch (e: unknown) {
    bbError.value = e instanceof Error ? e.message : String(e)
  } finally {
    bbBusy.value = false
  }
}

const runDistill = () =>
  runOp(() =>
    bbDistill({
      teacher: distillTeacher.value.trim(),
      student: distillStudent.value.trim(),
      epochs: distillEpochs.value,
      max_gpu_compute_pct: 60,
      max_vram_pct: 70,
      launch: false,
    }),
  )

const runDesign = () => runOp(() => bbDesignHybrid(designGoal.value.trim()))
const runBenchmark = () => runOp(() => bbBenchmark(benchModel.value.trim() || undefined))
const runPromote = () => runOp(() => bbPromote({ model: benchModel.value.trim(), target_tier: 'candidate' }))
const runStatus = () => runOp(() => bbStatus(12))

async function runRefSearch() {
  if (!refQuery.value.trim()) return
  refBusy.value = true
  refError.value = ''
  try {
    refData.value = await refSearch({
      query: refQuery.value.trim(),
      source_type: refSource.value,
      limit: 8,
      max_tokens: 1000,
    })
  } catch (e: unknown) {
    refError.value = e instanceof Error ? e.message : String(e)
  } finally {
    refBusy.value = false
  }
}
</script>

<style scoped>
.toolkit-bar {
  background: var(--panel);
  border: 1px solid var(--border);
  border-radius: var(--radius-md);
  padding: 8px 12px;
  margin-bottom: 10px;
}
.persona-group { display: flex; gap: 6px; flex-wrap: wrap; }
.persona-pill {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  padding: 4px 10px;
  border-radius: 999px;
  border: 1px solid var(--border);
  background: var(--panel-2);
  font-size: 0.8rem;
  font-weight: 500;
  transition: border-color 140ms ease, background 140ms ease;
}
.persona-pill:hover { border-color: var(--border-strong); }
.persona-pill.on {
  border-color: var(--accent);
  background: var(--accent-soft);
  color: var(--fg);
}
.dot { width: 7px; height: 7px; border-radius: 999px; }
.dot-auto { background: var(--good); }
.dot-misty { background: var(--accent); }
.dot-brainy { background: var(--cyan); }
.drawer-body {
  margin-top: 10px;
  padding-top: 10px;
  border-top: 1px solid var(--border);
}
.tab-row { margin-bottom: 10px; }
.bb-pane { display: flex; flex-direction: column; gap: 8px; }
.mini-list { display: flex; flex-direction: column; gap: 6px; max-height: 210px; overflow-y: auto; }
.mini-row {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 7px 10px;
  background: var(--bg-elevated);
  border: 1px solid var(--border);
  border-radius: var(--radius-sm);
}
.bb-output { margin-top: 10px; }
.mini-pre { max-height: 180px; margin: 0; font-size: 0.78rem; }
</style>
