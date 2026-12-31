<template>
  <div class="page">
    <div class="row bar">
      <h2 class="grow">Sentinel</h2>
      <span class="pill">sample data</span>
    </div>
    <p class="muted small">This page shows a fixed sample. It does not read the hub and it does not record anything.</p>
    <SentinelTelemetry demo :panel="panel" />
  </div>
</template>

<script setup lang="ts">
import { computed } from 'vue'
import { useRoute } from 'vue-router'
import SentinelTelemetry from '@/components/SentinelTelemetry.vue'

const route = useRoute()
const panel = computed(() => String(route.query.panel || 'stream'))
</script>

<style scoped>
.bar { margin-bottom: 8px; }
.small { font-size: 0.85rem; margin-bottom: 10px; }
</style>
