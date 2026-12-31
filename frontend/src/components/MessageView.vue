<template>
  <article class="msg" :class="[msg.role, { err: !!msg.error }]" :aria-label="msg.role === 'user' ? 'You' : 'Reply'">
    <header class="who">
      <strong>{{ who }}</strong>
      <span v-if="msg.agent && msg.role === 'assistant'" class="pill accent">{{ msg.agent }}</span>
      <span v-if="msg.route?.role" class="pill good" :title="msg.route.model ? `Routed to ${msg.route.model}` : 'The router chose this role'">router: {{ msg.route.role }}</span>
      <span class="grow"></span>
      <button v-if="msg.role === 'assistant' && msg.content" class="mini" type="button" @click="copyAll">{{ copied === 'all' ? 'Copied' : 'Copy' }}</button>
      <button v-if="msg.role === 'assistant' && parts.answer" class="mini" type="button" :disabled="speaking" title="Hear this reply (the hub's voice)" @click="readAloud">{{ speaking ? 'Reading...' : 'Read aloud' }}</button>
      <button v-if="canRetry" class="mini" type="button" @click="emit('retry')">Regenerate</button>
    </header>

    <div v-if="msg.images?.length" class="imgs">
      <img v-for="(u, i) in msg.images" :key="i" :src="u" alt="attached picture" />
    </div>

    <details v-if="parts.reasoning" class="think" :open="streaming && parts.thinking && !parts.answer">
      <summary>{{ parts.thinking && streaming ? 'Thinking...' : 'Reasoning' }} <span class="muted small">({{ parts.reasoning.length }} characters)</span></summary>
      <div class="thinktext">{{ parts.reasoning }}</div>
    </details>

    <template v-if="msg.role === 'user'">
      <div v-if="msg.files?.length" class="filechips" aria-label="Attached files">
        <span v-for="f in msg.files" :key="f.name" class="fchip">{{ f.name }}<span v-if="f.cut" class="muted small"> (cut to 2000 characters)</span></span>
      </div>
      <div class="usertext">{{ userText }}</div>
    </template>
    <!-- eslint-disable-next-line vue/no-v-html -->
    <div v-else-if="parts.answer" class="md" @click="onClick" v-html="html"></div>
    <p v-else-if="streaming && !msg.error" class="muted wait">{{ waiting }}</p>

    <div v-if="assets.length" class="assets" aria-label="Media in this reply">
      <button v-for="a in assets" :key="a.id" class="asset" type="button" :title="`Open ${a.title} in the canvas`" @click="emit('open-asset', a.id)">
        <img v-if="a.kind === 'image' && !isHubPath(a.src)" :src="a.src" :alt="a.title" loading="lazy" />
        <span v-else class="glyph" aria-hidden="true">{{ glyph(a.kind) }}</span>
        <span class="aname">{{ a.title }}</span>
      </button>
    </div>

    <p v-if="msg.error" class="error-box" role="alert">{{ msg.error }}</p>
    <p v-if="speakError" class="error-box small" role="alert">{{ speakError }}</p>
    <p v-if="msg.stopped" class="muted small">Stopped.</p>

    <details v-if="msg.route?.why?.length" class="why muted small">
      <summary>Why the router chose {{ msg.route.model }}</summary>
      <ul><li v-for="(w, i) in msg.route.why" :key="i">{{ w }}</li></ul>
    </details>

    <footer v-if="showTelem" class="telem" aria-label="Reply telemetry">
      <span v-if="msg.stats?.tps != null" class="pill cyan" title="Generation speed">{{ msg.stats.tps }} tok/s</span>
      <span v-if="msg.stats?.prompt_tokens != null" class="pill" title="Prompt tokens">in {{ msg.stats.prompt_tokens }}</span>
      <span v-if="msg.stats?.completion_tokens != null" class="pill" title="Completion tokens">out {{ msg.stats.completion_tokens }}</span>
      <span v-if="msg.stats?.ttft_ms != null" class="pill" title="Time to first token">ttft {{ sec(msg.stats.ttft_ms) }}</span>
      <span v-if="msg.stats?.total_ms != null" class="pill" title="Total time">{{ sec(msg.stats.total_ms) }}</span>
      <span v-if="msg.savings" class="pill good" :title="`${msg.savings.tokens_saved} tokens trimmed`">saved {{ msg.savings.savings_pct }}%</span>
      <span v-for="t in msg.tools || []" :key="t.name" class="pill" :class="t.ok ? 'good' : 'bad'">{{ t.name }}</span>
      <span v-for="c in citeChips" :key="c.index" class="pill" :title="c.title">[{{ c.index }}] {{ c.title }}</span>
      <router-link v-if="msg.traceId" class="telem-link" :to="`/traces/${msg.traceId}`">Trace</router-link>
      <router-link v-if="msg.traceId" class="telem-link" to="/thoughts">Thoughts</router-link>
    </footer>
  </article>
</template>

<script setup lang="ts">
import { computed, onBeforeUnmount, ref } from 'vue'
import { renderMarkdown, splitThink } from '@/chat/markdown'
import type { Msg } from '@/chat/store'
import { extractAssets, isHubPath, type AssetKind } from '@/chat/media'
import { notInBuild, speakClip } from '@/speech'

const props = defineProps<{ msg: Msg; streaming?: boolean; canRetry?: boolean; waiting?: string; index?: number }>()
const emit = defineEmits<{ (e: 'retry'): void; (e: 'open-asset', id: string): void }>()
// the same ids the canvas uses: `<message index>-<n>`
const assets = computed(() => (props.msg.role === 'assistant' ? extractAssets(props.msg.content || '', String(props.index ?? 0)) : []))
const glyph = (k: AssetKind) => ({ image: 'IMG', video: 'VID', audio: 'AUD', model: '3D', svg: 'SVG', html: 'WEB', pdf: 'PDF', text: 'TXT', file: 'FILE' })[k]

const who = computed(() => {
  if (props.msg.role === 'user') return 'You'
  return props.msg.model || props.msg.agent || 'Assistant'
})
const citeChips = computed(() => (props.msg.citations || []).slice(0, 4).map((c) => ({
  index: c.index,
  title: c.title.length > 28 ? c.title.slice(0, 26) + '…' : c.title,
})))
const showTelem = computed(
  () =>
    props.msg.role === 'assistant' &&
    !!(
      props.msg.stats ||
      props.msg.traceId ||
      props.msg.tools?.length ||
      props.msg.citations?.length ||
      props.msg.savings
    ),
)
const parts = computed(() => {
  const m = props.msg
  const t = splitThink(m.content || '')
  const reasoning = [m.reasoning || '', t.reasoning].filter(Boolean).join('\n')
  return { reasoning, answer: t.answer, thinking: t.thinking || (!!m.reasoning && !t.answer) }
})
const html = computed(() => renderMarkdown(parts.value.answer))
/** The message as typed: the attached files' text (which follows it) is shown as chips, not as a block of text. */
const userText = computed(() => {
  const t = props.msg.content || ''
  if (!props.msg.files?.length) return t
  const i = t.indexOf('[File: ')
  return i >= 0 ? t.slice(0, i).trimEnd() : t
})
const sec = (ms: number) => (ms < 1000 ? `${ms} ms` : `${(ms / 1000).toFixed(ms < 10000 ? 2 : 1)} s`)

// ---- read aloud: the reply's words, spoken by the hub's voice ----------------------------------------------------------
const speaking = ref(false)
const speakError = ref('')
let player: HTMLAudioElement | null = null
async function readAloud() {
  speakError.value = ''
  speaking.value = true
  try {
    const clip = await speakClip(parts.value.answer)
    const url = URL.createObjectURL(clip)
    player?.pause()
    player = new Audio(url)
    player.onended = () => URL.revokeObjectURL(url)
    await player.play()
  } catch (e: any) {
    speakError.value = notInBuild(e) ? 'Read aloud is not available in this build.' : `Read aloud: ${e?.message || e}`
  } finally {
    speaking.value = false
  }
}
onBeforeUnmount(() => player?.pause())

const copied = ref('')
async function copy(text: string): Promise<boolean> {
  try {
    await navigator.clipboard.writeText(text)
    return true
  } catch (_) {
    const t = document.createElement('textarea')
    t.value = text
    t.style.position = 'fixed'
    t.style.opacity = '0'
    document.body.appendChild(t)
    t.select()
    const ok = document.execCommand('copy')
    t.remove()
    return ok
  }
}
async function copyAll() {
  if (await copy(parts.value.answer)) {
    copied.value = 'all'
    setTimeout(() => (copied.value = ''), 1200)
  }
}
async function onClick(e: MouseEvent) {
  const b = (e.target as HTMLElement).closest('[data-copy]') as HTMLElement | null
  if (!b) return
  const code = b.closest('.codeblock')?.querySelector('code')?.textContent || ''
  if (await copy(code)) {
    b.textContent = 'Copied'
    setTimeout(() => (b.textContent = 'Copy'), 1200)
  }
}
</script>

<style scoped>
.msg { padding: 10px 14px; border-radius: 12px; border: 1px solid var(--border); background: var(--panel); max-width: 100%; }
.msg.user { background: var(--panel-2); }
.msg.err { border-color: var(--bad); }
.who { display: flex; align-items: center; gap: 6px; margin-bottom: 4px; font-size: 0.85rem; color: var(--muted); }
.mini { background: none; border: 1px solid var(--border); border-radius: 6px; padding: 1px 8px; font-size: 0.75rem; color: var(--muted); }
.mini:hover { border-color: var(--accent); color: var(--text); }
.usertext { white-space: pre-wrap; word-break: break-word; }
.filechips { display: flex; gap: 6px; flex-wrap: wrap; margin-bottom: 6px; }
.fchip { display: inline-flex; align-items: center; gap: 4px; padding: 2px 8px; border: 1px solid var(--border); border-radius: 8px; background: var(--bg); font-size: 0.85rem; }
.assets { display: flex; flex-wrap: wrap; gap: 6px; margin: 8px 0 2px; }
.asset { display: flex; align-items: center; gap: 6px; max-width: 220px; padding: 3px 8px 3px 3px; background: var(--panel-2); border: 1px solid var(--border); border-radius: 8px; font-size: 0.8rem; color: var(--text); }
.asset:hover { border-color: var(--accent); }
.asset img { height: 44px; width: 44px; object-fit: cover; border-radius: 5px; }
.glyph { display: inline-flex; align-items: center; justify-content: center; height: 44px; width: 44px; border-radius: 5px; background: var(--bg); font-size: 0.7rem; color: var(--muted); }
.aname { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.imgs { display: flex; gap: 6px; flex-wrap: wrap; margin-bottom: 6px; }
.imgs img { max-height: 140px; max-width: 100%; border-radius: 8px; border: 1px solid var(--border); }
.think { margin: 4px 0 8px; border: 1px dashed var(--border); border-radius: 8px; padding: 4px 10px; color: var(--muted); }
.think summary { cursor: pointer; font-size: 0.85rem; }
.thinktext { white-space: pre-wrap; word-break: break-word; font-size: 0.85rem; margin-top: 6px; max-height: 320px; overflow-y: auto; }
.wait { font-size: 0.9rem; }
.why { margin-top: 6px; }
.why summary { cursor: pointer; }
.why ul { margin: 4px 0 0 1.2em; }
.telem {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 6px;
  margin-top: 10px;
  padding-top: 8px;
  border-top: 1px solid var(--border);
}
.telem-link { font-size: 0.75rem; margin-left: 2px; }
.md { word-break: break-word; }
.md :deep(p) { margin: 0 0 0.6em; }
.md :deep(p:last-child) { margin-bottom: 0; }
.md :deep(h3), .md :deep(h4), .md :deep(h5), .md :deep(h6) { margin: 0.8em 0 0.3em; font-size: 1.05em; }
.md :deep(h3) { font-size: 1.2em; }
.md :deep(ul), .md :deep(ol) { margin: 0 0 0.6em 1.4em; }
.md :deep(blockquote) { margin: 0 0 0.6em; padding-left: 10px; border-left: 3px solid var(--border); color: var(--muted); }
.md :deep(hr) { border: 0; border-top: 1px solid var(--border); margin: 0.8em 0; }
.md :deep(code) { font-family: var(--mono); font-size: 0.88em; background: var(--panel-2); padding: 1px 5px; border-radius: 5px; }
.md :deep(.codeblock) { margin: 0.4em 0 0.8em; border: 1px solid var(--border); border-radius: 8px; overflow: hidden; background: var(--bg); }
.md :deep(.cbhead) { display: flex; justify-content: space-between; align-items: center; padding: 2px 10px; background: var(--panel-2); font-size: 0.75rem; color: var(--muted); }
.md :deep(.cbcopy) { background: none; border: 0; color: var(--muted); font-size: 0.75rem; padding: 2px 4px; }
.md :deep(.cbcopy:hover) { color: var(--text); }
.md :deep(pre) { margin: 0; padding: 10px 12px; overflow-x: auto; }
.md :deep(pre code) { background: none; padding: 0; font-size: 0.85rem; white-space: pre; }
.md :deep(.tablewrap) { overflow-x: auto; margin-bottom: 0.6em; }
.md :deep(table) { border-collapse: collapse; font-size: 0.9em; }
.md :deep(th), .md :deep(td) { border: 1px solid var(--border); padding: 3px 8px; text-align: left; }
</style>
