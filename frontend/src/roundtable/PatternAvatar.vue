<template>
  <span class="av" :class="kind" :style="{ width: size + 'px', height: size + 'px' }" :title="titleText">
    <svg :width="size" :height="size" viewBox="0 0 32 32" role="img" :aria-label="titleText">
      <defs>
        <clipPath :id="clipId">
          <circle v-if="kind === 'human'" cx="16" cy="16" r="16" />
          <rect v-else-if="kind === 'agent'" x="1.2" y="1.2" width="29.6" height="29.6" rx="8" />
          <polygon v-else points="16,1.2 30.8,16 16,30.8 1.2,16" />
        </clipPath>
      </defs>
      <g :clip-path="`url(#${clipId})`">
        <rect width="32" height="32" :fill="art.bg" />
        <rect v-for="(q, i) in art.wash" :key="'w' + i" :x="q.x" :y="q.y" width="16" height="16" :fill="q.fill" />
        <template v-for="(s, i) in art.shapes" :key="i">
          <circle v-if="s.t === 0" :cx="s.x" :cy="s.y" :r="s.s" :fill="s.fill" />
          <rect v-else-if="s.t === 1" :x="s.x" :y="s.y" :width="s.s" :height="s.s" rx="2.5" :fill="s.fill" :transform="`rotate(${s.rot} ${s.x + s.s / 2} ${s.y + s.s / 2})`" />
          <polygon v-else :points="triangle(s)" :fill="s.fill" />
        </template>
      </g>
    </svg>
    <i v-if="dot" class="dot" :class="dot" />
  </span>
</template>

<script lang="ts">
let clipSeq = 0
</script>

<script setup lang="ts">
import { computed } from 'vue'

const props = withDefaults(defineProps<{
  seed?: number
  kind?: string
  presence?: string
  size?: number
  name?: string
}>(), {
  seed: 1,
  kind: 'agent',
  presence: '',
  size: 36,
  name: '',
})

const clipId = `pa${++clipSeq}`

function mulberry32(seed: number) {
  let a = seed >>> 0
  return () => {
    a = (a + 0x6d2b79f5) | 0
    let t = Math.imul(a ^ (a >>> 15), 1 | a)
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296
  }
}

interface Shape { t: number; x: number; y: number; s: number; fill: string; rot: number }

const art = computed(() => {
  const rnd = mulberry32((props.seed >>> 0) || 1)
  const hue = Math.floor(rnd() * 360)
  const bg = `hsl(${hue} 38% 42%)`
  const ink = `hsl(${hue} 28% 18%)`
  const paper = `hsl(${(hue + 28) % 360} 62% 78%)`
  const alt = `hsl(${(hue + 168) % 360} 42% 62%)`
  const wash = [0, 1, 2, 3].map((i) => ({
    x: (i % 2) * 16,
    y: Math.floor(i / 2) * 16,
    fill: rnd() > 0.55 ? `hsl(${hue} 36% ${36 + rnd() * 10}%)` : 'transparent',
  }))
  const shapes: Shape[] = []
  const n = 4 + Math.floor(rnd() * 3)
  for (let i = 0; i < n; i++) {
    const s = 5 + rnd() * 9
    shapes.push({
      t: Math.floor(rnd() * 3),
      x: 2 + rnd() * (28 - s),
      y: 2 + rnd() * (28 - s),
      s,
      rot: Math.floor(rnd() * 40) - 20,
      fill: i % 3 === 0 ? paper : i % 3 === 1 ? alt : ink,
    })
  }
  return { bg, wash, shapes }
})

function triangle(s: Shape) {
  const x = s.x
  const y = s.y
  const w = s.s
  return `${x},${y + w} ${x + w / 2},${y} ${x + w},${y + w}`
}

const dot = computed(() => {
  const s = (props.presence || '').toLowerCase()
  if (!s) return ''
  if (s === 'online' || s === 'listening' || s === 'active') return 'live'
  if (s === 'away' || s === 'idle') return 'away'
  return 'off'
})

const titleText = computed(() => {
  const who = props.name || (props.kind === 'human' ? 'Person' : props.kind === 'system' ? 'System' : 'Agent')
  return props.presence ? `${who}, ${props.presence}` : who
})
</script>

<style scoped>
.av {
  position: relative;
  display: inline-flex;
  flex: none;
  line-height: 0;
}
.av svg { display: block; }
.dot {
  position: absolute;
  right: -1px;
  bottom: -1px;
  width: clamp(7px, 30%, 12px);
  height: clamp(7px, 30%, 12px);
  border-radius: 50%;
  background: var(--muted);
  box-shadow: 0 0 0 2px var(--av-ring, var(--panel));
}
.dot.live { background: var(--good); }
.dot.away { background: var(--warn); }
</style>
