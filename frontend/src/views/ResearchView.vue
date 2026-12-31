<template>
  <div class="page">
    <div class="row bar">
      <div class="grow">
        <h2>ReferenceEngine Research</h2>
        <p class="muted small">Token-efficient hybrid search across local files, Git repos, web, GitHub, and academic sources.</p>
      </div>
      <span class="pill" :class="health?.ok ? 'ok' : 'warn'" role="status">
        <span class="status-dot" :class="health?.ok ? 'live' : 'warn'"></span>
        {{ health?.ok ? 'ReferenceEngine Online' : 'Service Offline' }}
      </span>
      <button type="button" class="btn" :disabled="loadingHealth" @click="refreshAll">Refresh</button>
    </div>

    <div v-if="health && !health.ok" class="info-box">
      <strong>ReferenceEngine is not reachable at <span class="mono">{{ health.base_url }}</span>.</strong>
      <div class="muted small" style="margin-top: 4px">
        {{ health.hint || health.error }}
      </div>
    </div>

    <p v-if="error" class="error-box" role="alert">{{ error }}</p>

    <div class="research-grid">
      <section class="main-col">
        <!-- Search Card -->
        <form class="card" @submit.prevent="runSearch">
          <div class="row" style="margin-bottom: 10px">
            <input
              v-model="query"
              type="search"
              class="grow"
              placeholder="Search local codebase, indexed docs, GitHub, web, or Crossref papers..."
              aria-label="ReferenceEngine query"
            />
            <select v-model="mode" aria-label="Search mode">
              <option value="hybrid">Hybrid (BM25 + Semantic)</option>
              <option value="fulltext">Fulltext (Fast BM25)</option>
            </select>
            <button type="submit" class="btn primary" :disabled="searching || !query.trim()">
              {{ searching ? 'Searching...' : 'Search' }}
            </button>
          </div>

          <div class="row controls-row">
            <div class="source-pills" role="group" aria-label="Source type filter">
              <button
                v-for="s in SOURCES"
                :key="s.id"
                type="button"
                class="btn sm"
                :class="{ primary: sourceType === s.id }"
                @click="sourceType = s.id"
              >
                {{ s.label }}
              </button>
            </div>
            <span class="grow"></span>
            <label class="row small muted">
              Token budget: <strong class="mono">{{ maxTokens }}</strong>
              <input v-model.number="maxTokens" type="range" min="300" max="4000" step="100" aria-label="Token budget" />
            </label>
          </div>
        </form>

        <!-- Token Efficiency Telemetry -->
        <div v-if="result?.compression" class="kpi-grid">
          <div class="kpi-card">
            <span class="kpi-label">Compressed Payload</span>
            <span class="kpi-value">{{ result.compression.compressed_tokens }} <span class="small muted">tok</span></span>
            <span class="kpi-sub">Budget: {{ result.compression.budget_tokens }} tok</span>
          </div>
          <div class="kpi-card">
            <span class="kpi-label">Token Savings</span>
            <span class="kpi-value" style="color: var(--good)">{{ result.compression.savings_pct }}%</span>
            <span class="kpi-sub">{{ result.compression.tokens_saved }} tokens trimmed</span>
          </div>
          <div class="kpi-card">
            <span class="kpi-label">Ranked Citations</span>
            <span class="kpi-value">{{ result.hits.length }}</span>
            <span class="kpi-sub">{{ result.compression.deduped_count }} duplicates removed</span>
          </div>
          <div class="kpi-card">
            <span class="kpi-label">Cache Status</span>
            <span class="kpi-value">{{ result.cached ? 'HIT' : 'LIVE' }}</span>
            <span class="kpi-sub">120s query TTL cache</span>
          </div>
        </div>

        <!-- Results List -->
        <section v-if="result" class="card">
          <div class="row bar">
            <h3 class="grow">Citations ({{ result.hits.length }})</h3>
            <button v-if="result.context_block" type="button" class="btn sm" @click="copyContext">
              {{ copied ? 'Copied!' : 'Copy Grounding Block' }}
            </button>
          </div>

          <div v-if="result.hits.length" class="hit-list">
            <article v-for="h in result.hits" :key="h.index" class="hit-card">
              <div class="row">
                <span class="pill accent">[{{ h.index }}]</span>
                <strong class="grow">{{ h.title }}</strong>
                <span class="pill cyan">{{ h.source_type }}</span>
                <span class="mono small muted">{{ (h.score * 100).toFixed(0) }}%</span>
              </div>
              <div v-if="h.url_or_path" class="mono small muted hit-loc">{{ h.url_or_path }}</div>
              <p class="hit-snippet">{{ h.snippet }}</p>
            </article>
          </div>
          <div v-else class="empty-state">
            <h4>No matching results</h4>
            <p class="small">Try broadening the source filter or switching to Hybrid mode.</p>
          </div>
        </section>

        <div v-else class="empty-state">
          <h4>Ready for token-efficient research</h4>
          <p class="small">Query local files, Git repositories, web search, and academic works with automatic deduplication, snippet compression, and citations.</p>
        </div>
      </section>

      <!-- Indexed Sources Sidebar -->
      <aside class="side-col">
        <section class="card">
          <div class="row bar">
            <h3 class="grow">Indexed Sources</h3>
            <button type="button" class="btn sm" :disabled="indexing || !health?.ok" @click="triggerIndex()">
              {{ indexing ? 'Indexing...' : 'Re-index' }}
            </button>
          </div>
          <div v-if="sources.length" class="src-list">
            <div v-for="(s, idx) in sources" :key="s.id || idx" class="src-item">
              <div class="row">
                <strong class="grow">{{ s.name || s.id || 'Source' }}</strong>
                <span class="pill">{{ s.type || 'local' }}</span>
              </div>
              <div class="mono small muted" style="word-break: break-all">{{ s.path || s.url || '' }}</div>
            </div>
          </div>
          <p v-else class="muted small">
            {{ health?.ok ? 'No indexed sources reported yet.' : 'Connect ReferenceEngine to inspect indexed folders, repos, and sites.' }}
          </p>
        </section>

        <section class="card">
          <h3>Agent Integration</h3>
          <p class="muted small">
            Misty and Brainy can call <span class="mono">ref_search</span>, <span class="mono">ref_context</span>, and <span class="mono">ref_sources</span> directly during tool turns, keeping context windows lean.
          </p>
        </section>
      </aside>
    </div>
  </div>
</template>

<script setup lang="ts">
import { onMounted, ref } from 'vue'
import {
  refHealth,
  refSearch,
  refSources,
  refTriggerIndex,
  type RefHealth,
  type RefSearchResult,
  type RefSource,
} from '@/refengine'

const SOURCES = [
  { id: 'all', label: 'All' },
  { id: 'local', label: 'Local' },
  { id: 'web', label: 'Web' },
  { id: 'github', label: 'GitHub' },
  { id: 'academic', label: 'Academic' },
]

const health = ref<RefHealth | null>(null)
const sources = ref<RefSource[]>([])
const loadingHealth = ref(false)
const searching = ref(false)
const indexing = ref(false)
const error = ref('')
const copied = ref(false)

const query = ref('')
const mode = ref<'hybrid' | 'fulltext'>('hybrid')
const sourceType = ref('all')
const maxTokens = ref(1200)
const result = ref<RefSearchResult | null>(null)

async function refreshAll() {
  loadingHealth.value = true
  error.value = ''
  try {
    const [h, s] = await Promise.all([refHealth(), refSources()])
    health.value = h
    sources.value = s.sources || []
  } catch (e: unknown) {
    error.value = e instanceof Error ? e.message : String(e)
  } finally {
    loadingHealth.value = false
  }
}

async function runSearch() {
  if (!query.value.trim()) return
  searching.value = true
  error.value = ''
  try {
    result.value = await refSearch({
      query: query.value.trim(),
      mode: mode.value,
      source_type: sourceType.value,
      limit: 12,
      max_tokens: maxTokens.value,
    })
    if (!result.value.ok && result.value.error) {
      error.value = result.value.error
    }
  } catch (e: unknown) {
    error.value = e instanceof Error ? e.message : String(e)
  } finally {
    searching.value = false
  }
}

async function triggerIndex(id?: string) {
  indexing.value = true
  try {
    await refTriggerIndex(id)
    await refreshAll()
  } catch (e: unknown) {
    error.value = e instanceof Error ? e.message : String(e)
  } finally {
    indexing.value = false
  }
}

async function copyContext() {
  if (!result.value?.context_block) return
  try {
    await navigator.clipboard.writeText(result.value.context_block)
    copied.value = true
    window.setTimeout(() => (copied.value = false), 1800)
  } catch {
    // ignore clipboard restrictions in headless tests
  }
}

onMounted(refreshAll)
</script>

<style scoped>
.research-grid {
  display: grid;
  grid-template-columns: minmax(0, 1fr) 280px;
  gap: 16px;
  align-items: start;
}
.kpi-grid {
  grid-template-columns: repeat(4, minmax(0, 1fr));
  gap: 10px;
}
.kpi-card { padding: 12px 12px; }
.kpi-value { font-size: 1.28rem; }
.controls-row { gap: 10px; }
.source-pills { display: flex; gap: 6px; flex-wrap: wrap; }
.hit-list { display: flex; flex-direction: column; gap: 10px; }
.hit-card {
  background: var(--bg-elevated);
  border: 1px solid var(--border);
  border-left: 3px solid var(--accent);
  border-radius: var(--radius-md);
  padding: 12px 14px;
}
.hit-loc { margin: 4px 0 6px; word-break: break-all; }
.hit-snippet { font-size: 0.88rem; line-height: 1.5; color: var(--fg); }
.src-list { display: flex; flex-direction: column; gap: 8px; }
.src-item {
  padding: 8px 10px;
  background: var(--bg-elevated);
  border: 1px solid var(--border);
  border-radius: var(--radius-sm);
}
@media (max-width: 1180px) {
  .kpi-grid { grid-template-columns: 1fr 1fr; }
}
@media (max-width: 960px) {
  .research-grid { grid-template-columns: 1fr; }
}
</style>
