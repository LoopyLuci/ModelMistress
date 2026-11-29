<template>
  <section class="card" aria-label="Protocols">
    <h3>Protocols</h3>
    <p class="muted small">
      This hub speaks five protocols, and each reaches the same models and settings. <strong>MCP</strong> is for agents
      such as Claude Code, the <strong>HTTP API</strong> for programs, the <strong>CLI</strong> for terminals,
      <strong>A2A</strong> for other agents, and <strong>ACP</strong> for editors such as Zed. Check runs each one once
      against this hub.
    </p>

    <div class="row">
      <button class="btn primary" type="button" :disabled="checking || !protocols.length" @click="runChecks">
        {{ checking ? 'Checking...' : 'Check all' }}
      </button>
      <span class="muted small" role="status">{{ summary }}</span>
    </div>
    <p v-if="loadError" class="error-box" role="alert">{{ loadError }}</p>

    <article v-for="p in protocols" :key="p.id" class="connect-tool" :aria-label="p.name">
      <h4>{{ p.name }} <span class="pill">{{ statusLabel(statusOf(result, p.id)) }}</span></h4>
      <p class="muted small">{{ p.summary }}</p>
      <p v-if="checkRow(result, p.id)" class="small" role="status">{{ checkRow(result, p.id)?.detail }}</p>

      <p class="small">
        Address or command: <code>{{ addressOf(p) }}</code>
        <button class="btn" type="button" @click="copy(addressOf(p))">Copy</button>
      </p>
      <p v-if="p.all_tools_command" class="small">All tools: <code>{{ p.all_tools_command }}</code></p>
      <template v-if="configText(p)">
        <pre class="snippet">{{ configText(p) }}</pre>
        <button class="btn" type="button" @click="copy(configText(p) ?? '')">Copy config</button>
      </template>

      <details>
        <summary>Send a message</summary>
        <div v-if="p.id === 'mcp'" class="row">
          <label class="grow">
            Tool
            <select v-model="tool">
              <option v-for="t in MCP_TRY_TOOLS" :key="t" :value="t">{{ t }}</option>
            </select>
          </label>
          <button class="btn" type="button" :disabled="busy === p.id" @click="send(p.id)">Call</button>
        </div>
        <div v-else-if="p.id === 'cli'" class="row">
          <button class="btn" type="button" :disabled="busy === p.id" @click="send(p.id)">Run model-mistress status</button>
        </div>
        <div v-else class="row">
          <label class="grow">
            Message
            <input
              v-model="messages[p.id]"
              type="text"
              maxlength="4000"
              placeholder="Say hello in five words"
              @keydown.enter.prevent="send(p.id)"
            />
          </label>
          <button class="btn primary" type="button" :disabled="busy === p.id" @click="send(p.id)">Send</button>
        </div>
        <p v-if="busy === p.id" class="muted small" role="status">Waiting for the answer...</p>
        <pre v-if="replies[p.id]" class="snippet" :aria-label="`${p.name} answer`">{{ replies[p.id] }}</pre>
      </details>
    </article>
    <p v-if="copied" class="muted small" role="status">{{ copied }}</p>
  </section>
</template>

<script setup lang="ts">
import { computed, onMounted, reactive, ref } from 'vue'
import { hubFetch } from '@/transport'
import {
  addressOf,
  answerText,
  checkRow,
  checkSummary,
  configText,
  failureText,
  MCP_TRY_TOOLS,
  statusLabel,
  statusOf,
  tryBody,
  type CheckResult,
  type ProtocolId,
  type ProtocolInfo,
  type ProtocolsReply,
  type TryReply,
} from '@/protocols'

const protocols = ref<ProtocolInfo[]>([])
const result = ref<CheckResult | null>(null)
const checking = ref(false)
const loadError = ref('')
const messages = reactive<Record<string, string>>({})
const replies = reactive<Record<string, string>>({})
const busy = ref<ProtocolId | ''>('')
const tool = ref<string>('service_status')
const copied = ref('')

const summary = computed(() => checkSummary(result.value))

/** The hub's own words for a failed answer: its error message, or the status line when it sends none. */
async function errorOf(r: Response): Promise<string> {
  try {
    const body = await r.json()
    return body?.error?.message || body?.error || `${r.status} ${r.statusText}`
  } catch (_) {
    return `${r.status} ${r.statusText}`
  }
}

async function load() {
  try {
    const r = await hubFetch('/v1/protocols')
    if (!r.ok) throw new Error(await errorOf(r))
    protocols.value = ((await r.json()) as ProtocolsReply).protocols
  } catch (e) {
    loadError.value = e instanceof Error ? e.message : String(e)
  }
}

async function runChecks() {
  checking.value = true
  loadError.value = ''
  try {
    const r = await hubFetch('/v1/protocols/check', { method: 'POST' })
    if (!r.ok) throw new Error(await errorOf(r))
    result.value = (await r.json()) as CheckResult
  } catch (e) {
    loadError.value = e instanceof Error ? e.message : String(e)
  } finally {
    checking.value = false
  }
}

async function send(id: ProtocolId) {
  const body = tryBody(id, messages[id] ?? '', tool.value)
  if (!body) {
    replies[id] = 'Type a message first.'
    return
  }
  busy.value = id
  replies[id] = ''
  try {
    const r = await hubFetch('/v1/protocols/try', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(body),
    })
    if (!r.ok) throw new Error(await errorOf(r))
    const reply = (await r.json()) as TryReply
    replies[id] = reply.ok ? answerText(reply) : failureText(reply)
  } catch (e) {
    replies[id] = `Failed: ${e instanceof Error ? e.message : String(e)}`
  } finally {
    busy.value = ''
  }
}

async function copy(text: string) {
  try {
    await navigator.clipboard.writeText(text)
    copied.value = 'Copied.'
  } catch (_) {
    copied.value = 'Could not reach the clipboard; select the text and copy it by hand.'
  }
}

onMounted(load)
</script>
