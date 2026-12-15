import { createRouter, createWebHashHistory } from 'vue-router'
import Dashboard from '../views/Dashboard.vue'
import ModelsView from '../views/ModelsView.vue'
import ChatView from '../views/ChatView.vue'
import SpeechView from '../views/SpeechView.vue'
import ImagesView from '../views/ImagesView.vue'
import VisionView from '../views/VisionView.vue'
import SettingsView from '../views/SettingsView.vue'
import ThoughtsView from '../views/ThoughtsView.vue'
import TracesView from '../views/TracesView.vue'
import TraceDetailView from '../views/TraceDetailView.vue'
import DiffView from '../views/DiffView.vue'
import KnowledgeView from '../views/KnowledgeView.vue'
import KmDetailView from '../views/KmDetailView.vue'
import ResidencyView from '../views/ResidencyView.vue'
import DataView from '../views/DataView.vue'
import VocabularyView from '../views/VocabularyView.vue'
import FactoryView from '../views/FactoryView.vue'
import FactoryTaskView from '../views/FactoryTaskView.vue'
import FactoryReviewView from '../views/FactoryReviewView.vue'
import MistyView from '../views/MistyView.vue'
import MistySystemView from '../views/MistySystemView.vue'
import EnvironmentsView from '../views/EnvironmentsView.vue'
import TableView from '../views/TableView.vue'
import SentinelView from '../views/SentinelView.vue'
import ProvidersView from '../views/ProvidersView.vue'
import AgentsTasksView from '../views/AgentsTasksView.vue'
import AgentsProjectsView from '../views/AgentsProjectsView.vue'
import AgentsLanesView from '../views/AgentsLanesView.vue'
import AgentsPolicyView from '../views/AgentsPolicyView.vue'
import AgentsSettingsView from '../views/AgentsSettingsView.vue'

const routes = [
  { path: '/', name: 'Chat', component: ChatView },
  { path: '/misty', name: 'Misty', component: MistyView },
  { path: '/misty/system', name: 'MistySystem', component: MistySystemView },
  { path: '/misty/environments', name: 'MistyEnvironments', component: EnvironmentsView },
  { path: '/table/:id?', name: 'Table', component: TableView, props: true },
  { path: '/sentinel', name: 'Sentinel', component: SentinelView },
  { path: '/agents', name: 'AgentsTasks', component: AgentsTasksView },
  { path: '/agents/projects', name: 'AgentsProjects', component: AgentsProjectsView },
  { path: '/agents/lanes', name: 'AgentsLanes', component: AgentsLanesView },
  { path: '/agents/providers', name: 'AgentsProviders', component: AgentsPolicyView },
  { path: '/agents/settings', name: 'AgentsSettings', component: AgentsSettingsView },
  { path: '/thoughts', name: 'Thoughts', component: ThoughtsView },
  { path: '/traces', name: 'Traces', component: TracesView },
  { path: '/traces/:id', name: 'Trace', component: TraceDetailView, props: true },
  { path: '/diff/:a/:b', name: 'Diff', component: DiffView, props: true },
  { path: '/knowledge', name: 'Knowledge', component: KnowledgeView },
  { path: '/knowledge/:id', name: 'Km', component: KmDetailView, props: true },
  { path: '/residency', name: 'Residency', component: ResidencyView },
  { path: '/vocabulary', name: 'Vocabulary', component: VocabularyView },
  { path: '/data/:id?', name: 'Data', component: DataView, props: true },
  { path: '/factory', name: 'Factory', component: FactoryView },
  { path: '/factory/review', name: 'FactoryReview', component: FactoryReviewView },
  { path: '/factory/:id', name: 'FactoryTask', component: FactoryTaskView, props: true },
  { path: '/overview', name: 'Dashboard', component: Dashboard },
  { path: '/models', name: 'Models', component: ModelsView },
  { path: '/providers', name: 'Providers', component: ProvidersView },
  { path: '/speech', name: 'Speech', component: SpeechView },
  { path: '/images', name: 'Images', component: ImagesView },
  { path: '/vision', name: 'Vision', component: VisionView },
  { path: '/settings', name: 'Settings', component: SettingsView },
]

// Hash routing: the hub serves one file at /ui/, and the desktop app has no server to fall back on.
export default createRouter({
  history: createWebHashHistory(),
  routes,
})
