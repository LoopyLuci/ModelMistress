// Off-screen preview entry. Vite serves this page; it is not part of the production bundle.
import { createApp } from 'vue'
import { createMemoryHistory, createRouter } from 'vue-router'
import TableView from '@/views/TableView.vue'
import '@/styles/global.css'

const router = createRouter({
  history: createMemoryHistory(),
  routes: [{ path: '/', component: TableView }],
})

createApp(TableView).use(router).mount('#app')

const started = Date.now()
await new Promise<void>((resolve) => {
  const tick = () => {
    const el = document.querySelector('.workspace')
    if (el?.getAttribute('data-ready') === '1' || Date.now() - started > 8000) resolve()
    else setTimeout(tick, 40)
  }
  tick()
})
await new Promise((resolve) => setTimeout(resolve, 200))
document.documentElement.dataset.shot = 'ready'
