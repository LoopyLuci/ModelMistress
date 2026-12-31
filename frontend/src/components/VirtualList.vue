<template>
  <div ref="box" class="vl" @scroll="onScroll">
    <div class="vl-sizer" :style="{ height: total + 'px' }">
      <div class="vl-win" :style="{ transform: `translateY(${offset}px)` }">
        <div v-for="item in slice" :key="keyOf(item)" class="vl-row">
          <slot :item="item" />
        </div>
      </div>
    </div>
  </div>
</template>

<script setup lang="ts" generic="T">
import { computed, onMounted, ref } from 'vue'
import { visibleRange } from '@/sentinel/demo'

const props = defineProps<{ items: T[]; itemHeight?: number; rowKey?: string }>()
const h = computed(() => props.itemHeight ?? 76)
const box = ref<HTMLElement | null>(null)
const scrollTop = ref(0)
const viewH = ref(480)

const range = computed(() => visibleRange(scrollTop.value, viewH.value, h.value, props.items.length))
const slice = computed(() => props.items.slice(range.value.start, range.value.end))
const offset = computed(() => range.value.start * h.value)
const total = computed(() => Math.max(props.items.length, 1) * h.value)

function keyOf(item: T) {
  const rec = item as Record<string, unknown>
  const k = props.rowKey || 'seq'
  return String(rec[k] ?? rec.event_id ?? rec.name)
}
function onScroll(e: Event) {
  const el = e.target as HTMLElement
  scrollTop.value = el.scrollTop
  viewH.value = el.clientHeight || viewH.value
}
onMounted(() => {
  if (box.value) viewH.value = box.value.clientHeight || 480
})
</script>

<style scoped>
.vl { height: calc(100vh - 280px); min-height: 420px; overflow: auto; position: relative; }
.vl-sizer { position: relative; }
.vl-win { position: absolute; left: 0; right: 0; top: 0; }
.vl-row { min-height: 64px; }
</style>
