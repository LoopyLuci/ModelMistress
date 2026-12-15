<template>
  <div>
    <div class="row bar">
      <h2 class="grow">Agents</h2>
      <nav class="row tabs" aria-label="Agents pages">
        <router-link v-for="t in TABS" :key="t.to" :to="t.to" class="btn" :class="{ primary: current === t.to }" :aria-current="current === t.to ? 'page' : undefined">{{ t.label }}</router-link>
      </nav>
    </div>
    <p v-if="status && !status.enabled" class="error-box" role="status">
      The orchestrator is off. Nothing runs and no task is accepted. Switch it on in
      <router-link to="/agents/settings">Agents, Settings</router-link>.
    </p>
    <p v-else-if="status" class="muted small" role="status">
      On, queue {{ status.paused ? 'paused' : status.running ? 'running' : 'stopped' }},
      publishing {{ status.publishing ? 'on' : 'off' }}, {{ status.lanes_enabled }} lane{{ status.lanes_enabled === 1 ? '' : 's' }} on.
    </p>
    <p v-if="unreachable" class="muted small" role="status">{{ unreachable }}</p>
  </div>
</template>

<script setup lang="ts">
import { onMounted, ref } from 'vue'
import { useRoute } from 'vue-router'
import { call } from '@/transport'
import { explain, type AgentsStatus } from '@/agents'

const TABS = [
  { to: '/agents', label: 'Tasks' },
  { to: '/agents/projects', label: 'Projects' },
  { to: '/agents/lanes', label: 'Lanes' },
  { to: '/agents/providers', label: 'Providers and spend' },
  { to: '/agents/settings', label: 'Settings' },
]
const route = useRoute()
const current = (route?.path as string) || ''
const status = ref<AgentsStatus | null>(null)
const unreachable = ref('')

onMounted(async () => {
  try {
    status.value = (await call('agents.status')) as AgentsStatus
  } catch (e) {
    unreachable.value = explain(e)
  }
})
</script>
