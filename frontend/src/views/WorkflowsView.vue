<template>
  <div class="page wf">
    <header class="row head">
      <div>
        <h2>Workflows</h2>
        <p class="muted">Graphs, loops, and durable runs. Budgets and the Do-Not list sit outside the model.</p>
      </div>
    </header>

    <div class="tabs" role="tablist" aria-label="Workflow sections">
      <button v-for="item in tabs" :key="item.id" type="button" role="tab" :aria-selected="tab === item.id" :aria-controls="`panel-${item.id}`" @click="show(item.id)">
        {{ item.label }}
      </button>
    </div>
    <p v-if="error" class="error-box" role="alert">{{ error }}</p>

    <section v-if="tab === 'studio'" id="panel-studio" role="tabpanel" aria-label="Studio">
      <div class="gallery">
        <button
          v-for="item in templates"
          :key="item.name"
          type="button"
          class="tile"
          :aria-pressed="graph?.id === item.name"
          @click="openTemplate(item.name)"
        >
          <h3>{{ item.title }}</h3>
          <p class="muted small">{{ item.summary }}</p>
        </button>
      </div>

      <div class="split studio">
        <div class="card graph-card">
          <div class="row">
            <h3>Graph</h3>
            <span class="grow"></span>
            <label class="field inline">
              <span class="sr-only">Saved workflows</span>
              <select aria-label="Saved workflows" :value="graph?.id || ''" @change="openSaved(($event.target as HTMLSelectElement).value)">
                <option value="">Saved workflows</option>
                <option v-for="item in saved" :key="item.id" :value="item.id">{{ item.name }}</option>
              </select>
            </label>
            <button class="btn" type="button" @click="fresh">New</button>
          </div>
          <p v-if="!graph" class="muted">Pick a template or start a new graph.</p>
          <template v-else>
            <svg
              class="graph"
              role="img"
              :aria-label="`${graph.name} graph`"
              :viewBox="`0 0 ${layout.width} ${layout.height}`"
            >
              <defs>
                <marker id="wf-arrow" markerWidth="8" markerHeight="8" refX="6" refY="3" orient="auto">
                  <path d="M 0 0 L 6 3 L 0 6 z" class="arrow" />
                </marker>
              </defs>
              <path
                v-for="(edge, index) in layout.edges"
                :key="`${edge.from}-${edge.to}-${index}`"
                :d="edge.path"
                class="edge"
                :class="{ loop: edge.loop, exit: edge.role === 'exit' }"
                marker-end="url(#wf-arrow)"
              />
              <text
                v-for="(edge, index) in layout.edges.filter((item) => item.label)"
                :key="`label-${index}`"
                class="edge-label"
                :x="edge.labelX"
                :y="edge.labelY"
                :text-anchor="edge.loop ? 'middle' : 'end'"
              >
                {{ edge.label }}
              </text>
              <g
                v-for="node in layout.nodes"
                :key="node.id"
                class="node"
                :class="[`kind-${node.kind}`, { selected: node.id === selectedId, entry: node.entry }]"
                :transform="`translate(${node.x} ${node.y})`"
                tabindex="0"
                role="button"
                :aria-pressed="node.id === selectedId"
                :aria-label="`${node.id}, ${kindLabel(node.kind)}`"
                @click="selectedId = node.id"
                @keydown.enter.prevent="selectedId = node.id"
              >
                <rect :width="node.w" :height="node.h" rx="8" />
                <text class="node-title" x="12" y="24">{{ node.id }}</text>
                <text class="node-kind" x="12" y="44">{{ kindLabel(node.kind) }}{{ node.entry ? ' · entry' : '' }}</text>
              </g>
            </svg>

            <div class="row builder">
              <label class="field">
                Kind
                <select v-model="newKind" aria-label="New node kind" :disabled="dirty">
                  <option v-for="item in NODE_KINDS" :key="item.kind" :value="item.kind">{{ item.label }}</option>
                </select>
              </label>
              <label class="field">
                Id
                <input v-model="newId" type="text" aria-label="New node id" maxlength="64" :disabled="dirty" />
              </label>
              <button class="btn" type="button" :disabled="dirty || !newId.trim()" @click="addNode">Add node</button>
              <button class="btn danger" type="button" :disabled="dirty || !selected" @click="removeNode">Remove</button>
            </div>

            <div v-if="selected && !dirty" class="formgrid node-form">
              <label class="field">
                Output key
                <input :value="textField('output_key')" type="text" aria-label="Output key" @input="setField('output_key', fieldValue($event))" />
              </label>
              <label v-if="selected.kind === 'llm_call' || selected.kind === 'human_approval'" class="field">
                Prompt
                <textarea :value="textField('prompt')" aria-label="Prompt" rows="2" @input="setField('prompt', fieldValue($event))"></textarea>
              </label>
              <label v-if="selected.kind === 'code' || selected.kind === 'router'" class="field">
                Expression
                <input :value="textField(selected.kind === 'code' ? 'expression' : 'expression')" type="text" aria-label="Expression" @input="setField('expression', fieldValue($event))" />
              </label>
              <label v-if="selected.kind === 'tool_call'" class="field">
                Tool
                <input :value="textField('tool')" type="text" aria-label="Tool name" @input="setField('tool', fieldValue($event))" />
              </label>
              <label v-if="selected.kind === 'evaluator'" class="field">
                Criteria
                <input :value="textField('criteria')" type="text" aria-label="Criteria" @input="setField('criteria', fieldValue($event))" />
              </label>
            </div>
            <p v-else-if="dirty" class="muted small">Apply the editor before changing nodes. The picture follows the last applied graph.</p>
          </template>
        </div>

        <div class="card">
          <div class="row">
            <h3>Definition</h3>
            <span class="grow"></span>
            <div class="tabs format" role="tablist" aria-label="Definition format">
              <button type="button" role="tab" :aria-selected="format === 'json'" @click="setFormat('json')">JSON</button>
              <button type="button" role="tab" :aria-selected="format === 'yaml'" @click="setFormat('yaml')">YAML</button>
            </div>
          </div>
          <div v-if="graph" class="formgrid">
            <label class="field">
              Name
              <input :value="graph.name" type="text" aria-label="Workflow name" :disabled="dirty" @input="rename('name', fieldValue($event))" />
            </label>
            <label class="field">
              Id
              <input :value="graph.id" type="text" aria-label="Workflow id" :disabled="dirty" @input="rename('id', fieldValue($event))" />
            </label>
          </div>
          <textarea v-model="editor" class="editor" aria-label="Workflow definition" spellcheck="false" rows="16" @input="dirty = true"></textarea>
          <p class="muted small">JSON apply updates the picture. YAML apply is checked and saved by the hub.</p>
          <ul v-if="issues.length" class="issues" aria-label="Validation issues">
            <li v-for="issue in issues" :key="issue.path + issue.message"><span class="mono">{{ issue.path }}</span> {{ issue.message }}</li>
          </ul>
          <div class="row actions">
            <button class="btn" type="button" :disabled="busy" @click="applyEditor">Apply</button>
            <button class="btn" type="button" :disabled="busy || !graph" @click="checkGraph">Check</button>
            <button class="btn" type="button" :disabled="busy || !graph" @click="save">Save</button>
            <button class="btn primary" type="button" :disabled="busy || !graph" @click="runGraph">Run</button>
            <button class="btn" type="button" :disabled="!graph" @click="download">Export</button>
          </div>
          <label class="field">
            Run input
            <textarea v-model="runInput" aria-label="Run input" rows="3" class="editor short" spellcheck="false"></textarea>
          </label>
        </div>
      </div>
    </section>

    <section v-else-if="tab === 'monitor'" id="panel-monitor" role="tabpanel" aria-label="Run monitor">
      <div class="split monitor">
        <div class="card">
          <h3>Runs</h3>
          <p v-if="!runs.length" class="muted">No runs yet. Start one from the studio.</p>
          <ul v-else class="runs">
            <li v-for="item in runs" :key="item.id">
              <button type="button" class="run" :aria-current="item.id === run?.id ? 'true' : undefined" @click="openRun(item.id)">
                <span class="row">
                  <span class="mono">{{ item.id.slice(0, 8) }}</span>
                  <span class="pill" :class="statusClass(item.status)">{{ item.status.replace(/_/g, ' ') }}</span>
                </span>
                <span class="muted small">{{ item.workflow_id }} · {{ item.steps }} steps</span>
              </button>
            </li>
          </ul>
        </div>

        <div v-if="run" class="stack">
          <div class="card">
            <div class="row">
              <h3>Run {{ run.id.slice(0, 8) }}</h3>
              <span class="pill" :class="statusClass(run.status)">{{ run.status.replace(/_/g, ' ') }}</span>
              <span class="grow"></span>
              <button class="btn" type="button" :disabled="busy" @click="control('pause')">Pause</button>
              <button class="btn" type="button" :disabled="busy" @click="control('resume')">Resume</button>
              <button class="btn danger" type="button" :disabled="busy" @click="control('cancel')">Cancel</button>
            </div>
            <p v-if="run.error" class="error-box" role="alert">{{ run.error }}</p>
            <p class="muted small">Node {{ run.current_node || '—' }} · updated {{ formatWhen(run.updated_ms) }}</p>
            <div class="gauges" aria-label="Budget">
              <div v-for="gauge in gauges" :key="gauge.label" class="gauge">
                <div class="row">
                  <span>{{ gauge.label }}</span>
                  <span class="grow"></span>
                  <span class="mono small">{{ gauge.text }}</span>
                </div>
                <div class="track"><div class="fill" :class="gauge.level" :style="{ width: `${gauge.percent}%` }"></div></div>
              </div>
            </div>
          </div>

          <div class="split">
            <div class="card">
              <h3>Events</h3>
              <p v-if="!events.length" class="muted">Waiting for the first step.</p>
              <ol v-else class="timeline">
                <li v-for="event in events" :key="event.id">
                  <span class="muted mono">{{ clock(event.ts_ms) }}</span>
                  <span class="pill">{{ event.kind.replace(/_/g, ' ') }}</span>
                  <span>{{ eventLine(event) }}</span>
                </li>
              </ol>
            </div>
            <div class="card">
              <h3>Plan and progress</h3>
              <p class="small muted">PLAN.md</p>
              <pre class="markdown">{{ plan || 'No plan yet.' }}</pre>
              <p class="small muted">PROGRESS.md</p>
              <pre class="markdown">{{ progress || 'No progress yet.' }}</pre>
            </div>
          </div>

          <div class="card">
            <div class="row">
              <h3>Time travel</h3>
              <span class="grow"></span>
              <button class="btn primary" type="button" :disabled="busy || !checkpoint" @click="fork">Fork from here</button>
            </div>
            <p v-if="!checkpoints.length" class="muted">This run has no checkpoints yet.</p>
            <div v-else class="tablewrap">
              <table class="t">
                <thead>
                  <tr><th>Seq</th><th>Node</th><th>Phase</th><th>When</th></tr>
                </thead>
                <tbody>
                  <tr
                    v-for="point in checkpoints"
                    :key="point.id"
                    :class="{ sel: point.id === checkpoint?.id }"
                    @click="openCheckpoint(point.id)"
                  >
                    <td class="num">{{ point.seq }}</td>
                    <td class="mono">{{ point.node_id }}</td>
                    <td>{{ point.phase }}</td>
                    <td>{{ formatWhen(point.created_ms) }}</td>
                  </tr>
                </tbody>
              </table>
            </div>
            <template v-if="checkpoint">
              <p class="small muted">State at {{ checkpoint.node_id }} ({{ checkpoint.phase }})</p>
              <pre class="markdown">{{ checkpointState }}</pre>
              <label class="field">
                State override
                <textarea v-model="overrideText" aria-label="State override" rows="3" class="editor short" spellcheck="false" placeholder='{"note": "forked"}'></textarea>
              </label>

            </template>
          </div>
        </div>
        <div v-else class="card">
          <h3>Monitor</h3>
          <p class="muted">Select a run to see its budget, events, plan, and checkpoints.</p>
        </div>
      </div>
    </section>

    <section v-else-if="tab === 'approvals'" id="panel-approvals" role="tabpanel" aria-label="Approvals">
      <div class="card">
        <div class="row">
          <h3>Human approval</h3>
          <span class="grow"></span>
          <button class="btn" type="button" :aria-pressed="approvalStatus === 'pending'" @click="setApprovalStatus('pending')">Pending</button>
          <button class="btn" type="button" :aria-pressed="approvalStatus === ''" @click="setApprovalStatus('')">All</button>
        </div>
        <p v-if="!approvals.length" class="muted">Nothing is waiting. Risky tools and approval nodes show up here.</p>
        <ul v-else class="approvals">
          <li v-for="item in approvals" :key="item.id" class="approval">
            <div class="row">
              <span class="pill" :class="statusClass(item.status)">{{ item.status }}</span>
              <strong>{{ item.node_id }}</strong>
              <span class="muted small mono">{{ item.run_id.slice(0, 8) }}</span>
            </div>
            <p>{{ item.prompt }}</p>
            <div v-if="item.status === 'pending'" class="row">
              <label class="field grow">
                Note
                <input v-model="notes[item.id]" type="text" :aria-label="`Note for ${item.node_id}`" />
              </label>
              <button class="btn primary" type="button" :disabled="busy" @click="decide(item.id, 'approve')">Approve</button>
              <button class="btn danger" type="button" :disabled="busy" @click="decide(item.id, 'reject')">Reject</button>
            </div>
            <p v-else-if="item.note" class="muted small">{{ item.note }}</p>
          </li>
        </ul>
      </div>
    </section>

    <section v-else id="panel-schedules" role="tabpanel" aria-label="Schedules">
      <div class="split">
        <div class="card">
          <h3>Triggers</h3>
          <p v-if="!schedules.length" class="muted">No schedules yet. An interval, a cron expression, a one-shot, or a webhook can start a run.</p>
          <div v-else class="tablewrap">
            <table class="t">
              <thead>
                <tr><th>Kind</th><th>Workflow</th><th>Next</th><th></th></tr>
              </thead>
              <tbody>
                <tr v-for="item in schedules" :key="item.id">
                  <td><span class="pill">{{ item.kind }}</span></td>
                  <td class="mono">{{ item.workflow_id }}</td>
                  <td>{{ item.kind === 'webhook' ? 'on request' : formatWhen(item.next_fire_ms) }}</td>
                  <td><button class="btn danger" type="button" @click="removeSchedule(item.id)">Delete</button></td>
                </tr>
              </tbody>
            </table>
          </div>
          <p v-for="item in schedules.filter((row) => row.kind === 'webhook' && row.token)" :key="`token-${item.id}`" class="small">
            Webhook <span class="mono">/v1/workflows/hooks/{{ item.id }}</span>
            <span class="muted">header</span> <span class="mono">x-workflow-token</span>
            <span class="mono">{{ item.token }}</span>
          </p>
        </div>
        <form class="card" @submit.prevent="addSchedule">
          <h3>New trigger</h3>
          <div class="formgrid">
            <label class="field">
              Workflow
              <select v-model="schedule.workflow_id" aria-label="Schedule workflow" required>
                <option value="" disabled>Choose</option>
                <option v-for="item in saved" :key="item.id" :value="item.id">{{ item.name }}</option>
              </select>
            </label>
            <label class="field">
              Kind
              <select v-model="schedule.kind" aria-label="Schedule kind">
                <option value="interval">Interval</option>
                <option value="cron">Cron</option>
                <option value="once">One-shot</option>
                <option value="webhook">Webhook</option>
              </select>
            </label>
            <label v-if="schedule.kind === 'interval'" class="field">
              Every (ms)
              <input v-model.number="schedule.every_ms" type="number" min="1" aria-label="Interval milliseconds" />
            </label>
            <label v-else-if="schedule.kind === 'cron'" class="field">
              Expression
              <input v-model="schedule.expr" type="text" aria-label="Cron expression" placeholder="*/15 * * * *" />
            </label>
            <label v-else-if="schedule.kind === 'once'" class="field">
              At (ms)
              <input v-model.number="schedule.at_ms" type="number" aria-label="One-shot time" />
            </label>
            <label v-else class="field">
              Token
              <input v-model="schedule.token" type="text" aria-label="Webhook token" placeholder="Generated if empty" />
            </label>
          </div>
          <label class="field">
            Input JSON
            <textarea v-model="schedule.input" aria-label="Schedule input" rows="3" class="editor short" spellcheck="false"></textarea>
          </label>
          <button class="btn primary" type="submit" :disabled="busy">Create trigger</button>
        </form>
      </div>
    </section>
  </div>
</template>

<script setup lang="ts">
import { computed, onMounted, onUnmounted, reactive, ref } from 'vue'
import {
  NODE_KINDS,
  blankGraph,
  budgetOf,
  controlRun,
  createSchedule,
  decideApproval,
  deleteSchedule,
  eventLine,
  forkRun,
  formatDuration,
  formatWhen,
  gaugePercent,
  getCheckpoint,
  getPlan,
  getProgress,
  getRun,
  getTemplate,
  getWorkflow,
  graphText,
  importWorkflow,
  kindLabel,
  layoutGraph,
  listApprovals,
  listCheckpoints,
  listEvents,
  listRuns,
  listSchedules,
  listTemplates,
  listWorkflows,
  newNode,
  saveWorkflow,
  startRun,
  validateGraph,
  watchRun,
  type Approval,
  type Checkpoint,
  type RunEvent,
  type RunSummary,
  type Schedule,
  type StoredRun,
  type TemplateInfo,
  type ValidationIssue,
  type WorkflowGraph,
  type WorkflowSummary,
} from '@/workflows'

const tabs = [
  { id: 'studio', label: 'Studio' },
  { id: 'monitor', label: 'Monitor' },
  { id: 'approvals', label: 'Approvals' },
  { id: 'schedules', label: 'Schedules' },
] as const

type Tab = (typeof tabs)[number]['id']

const tab = ref<Tab>('studio')
const error = ref('')
const busy = ref(false)
const templates = ref<TemplateInfo[]>([])
const saved = ref<WorkflowSummary[]>([])
const graph = ref<WorkflowGraph | null>(null)
const selectedId = ref('')
const format = ref<'json' | 'yaml'>('json')
const editor = ref('')
const dirty = ref(false)
const issues = ref<ValidationIssue[]>([])
const newKind = ref('llm_call')
const newId = ref('')
const runInput = ref('{\n  \n}\n')
const runs = ref<RunSummary[]>([])
const run = ref<StoredRun | null>(null)
const checkpoints = ref<Checkpoint[]>([])
const checkpoint = ref<Checkpoint | null>(null)
const events = ref<RunEvent[]>([])
const plan = ref('')
const progress = ref('')
const overrideText = ref('')
const approvals = ref<Approval[]>([])
const approvalStatus = ref('pending')
const notes = reactive<Record<string, string>>({})
const schedules = ref<Schedule[]>([])
const schedule = reactive({
  workflow_id: '',
  kind: 'interval',
  every_ms: 3_600_000,
  expr: '0 * * * *',
  at_ms: Date.now() + 3_600_000,
  token: '',
  input: '{}\n',
})

let stream: AbortController | null = null

const layout = computed(() => (graph.value ? layoutGraph(graph.value) : { nodes: [], edges: [], width: 360, height: 120 }))
const selected = computed(() => graph.value?.nodes.find((node) => node.id === selectedId.value) ?? null)
const checkpointState = computed(() => {
  const stack = checkpoint.value?.stack ?? []
  const frame = stack[stack.length - 1]
  return frame ? JSON.stringify(frame.state, null, 2) : ''
})

const gauges = computed(() => {
  const current = run.value
  if (!current) return []
  const budget = budgetOf(current.definition)
  const rows = [
    { label: 'Steps', used: current.steps, max: budget.max_steps, text: `${current.steps} / ${budget.max_steps || '∞'}` },
    { label: 'Tokens', used: current.tokens, max: budget.max_tokens, text: `${compactCount(current.tokens)} / ${budget.max_tokens ? compactCount(budget.max_tokens) : '∞'}` },
    { label: 'Tools', used: current.tool_calls, max: budget.max_tool_calls, text: `${current.tool_calls} / ${budget.max_tool_calls || '∞'}` },
    {
      label: 'Cost',
      used: current.cost_micros,
      max: budget.max_cost_micros,
      text: `$${(current.cost_micros / 1_000_000).toFixed(4)}`,
    },
    { label: 'Wall', used: current.active_ms, max: budget.max_wall_ms, text: formatDuration(current.active_ms) },
  ]
  return rows.map((row) => {
    const percent = gaugePercent(row.used, row.max)
    const level = percent >= 90 ? 'bad' : percent >= 70 ? 'warn' : ''
    return { ...row, percent, level }
  })
})

function compactCount(n: number): string {
  if (n >= 1_000_000) return `${(n / 1_000_000).toFixed(n >= 10_000_000 ? 0 : 1)}m`
  if (n >= 10_000) return `${Math.round(n / 1000)}k`
  return String(n)
}

function statusClass(status: string): string {
  if (status === 'succeeded' || status === 'approved') return 'good'
  if (status === 'failed' || status === 'rejected') return 'bad'
  if (status === 'cancelled') return 'cancelled'
  if (status === 'running' || status === 'pending') return 'running'
  if (status === 'paused') return 'warn'
  if (status === 'awaiting_approval') return 'awaiting_approval'
  return ''
}

function clock(ms: number): string {
  if (!ms) return '—'
  const date = new Date(ms)
  if (Number.isNaN(date.getTime())) return '—'
  return date.toLocaleTimeString()
}

function fieldValue(event: Event): string {
  return (event.target as HTMLInputElement | HTMLTextAreaElement).value
}

function textField(key: string): string {
  const value = selected.value?.[key]
  return typeof value === 'string' ? value : ''
}

function fail(err: unknown) {
  error.value = err instanceof Error ? err.message : 'The workflow request failed.'
}

function refreshEditor() {
  if (!graph.value || dirty.value) return
  editor.value = graphText(graph.value, format.value)
}

function setFormat(next: 'json' | 'yaml') {
  if (dirty.value) {
    error.value = 'Apply the editor before switching format.'
    return
  }
  format.value = next
  refreshEditor()
}

async function guard(work: () => Promise<void>) {
  error.value = ''
  busy.value = true
  try {
    await work()
  } catch (err) {
    fail(err)
  } finally {
    busy.value = false
  }
}

async function loadStudio() {
  const [templateBody, workflowBody] = await Promise.all([listTemplates(), listWorkflows()])
  templates.value = templateBody.templates
  saved.value = workflowBody.workflows
}

function adopt(next: WorkflowGraph) {
  graph.value = next
  selectedId.value = next.entry || next.nodes[0]?.id || ''
  dirty.value = false
  issues.value = []
  refreshEditor()
}

async function openTemplate(name: string) {
  await guard(async () => {
    const body = await getTemplate(name)
    adopt(body.workflow)
  })
}

async function openSaved(id: string) {
  if (!id) return
  await guard(async () => {
    const body = await getWorkflow(id)
    adopt(body.workflow)
  })
}

function fresh() {
  adopt(blankGraph())
}

function rename(key: 'name' | 'id', value: string) {
  if (!graph.value || dirty.value) return
  graph.value[key] = value
  refreshEditor()
}

function setField(key: string, value: string) {
  if (!selected.value || dirty.value) return
  selected.value[key] = value
  refreshEditor()
}

function addNode() {
  if (!graph.value || dirty.value) return
  const id = newId.value.trim()
  if (!id || graph.value.nodes.some((node) => node.id === id)) {
    error.value = 'A node needs a new id.'
    return
  }
  const node = newNode(newKind.value, id)
  const from = selectedId.value || graph.value.entry
  graph.value.nodes.push(node)
  if (from && from !== id) graph.value.edges.push({ from, to: id, when: { op: 'always' }, role: 'normal' })
  if (!graph.value.entry) graph.value.entry = id
  selectedId.value = id
  newId.value = ''
  refreshEditor()
}

function removeNode() {
  if (!graph.value || !selected.value || dirty.value) return
  const id = selected.value.id
  graph.value.nodes = graph.value.nodes.filter((node) => node.id !== id)
  graph.value.edges = graph.value.edges.filter((edge) => edge.from !== id && edge.to !== id)
  if (graph.value.entry === id) graph.value.entry = graph.value.nodes[0]?.id || ''
  selectedId.value = graph.value.entry
  refreshEditor()
}

function parseEditor(): WorkflowGraph {
  const text = editor.value.trim()
  if (!text.startsWith('{')) throw new Error('Apply reads JSON. Use Import by switching the text to YAML and pressing Apply.')
  const parsed = JSON.parse(text) as WorkflowGraph
  if (!parsed || typeof parsed !== 'object' || !Array.isArray(parsed.nodes)) throw new Error('A workflow needs a nodes list.')
  return parsed
}

async function applyEditor() {
  await guard(async () => {
    const text = editor.value.trim()
    if (format.value === 'yaml' || !text.startsWith('{')) {
      const body = await importWorkflow(editor.value, format.value === 'json' ? 'json' : 'yaml')
      adopt(body.workflow)
      saved.value = (await listWorkflows()).workflows
      return
    }
    adopt(parseEditor())
  })
}

async function checkGraph() {
  await guard(async () => {
    if (dirty.value) adopt(parseEditor())
    if (!graph.value) return
    issues.value = await validateGraph(graph.value)
    if (!issues.value.length) error.value = ''
  })
}

async function save() {
  await guard(async () => {
    if (dirty.value) adopt(parseEditor())
    if (!graph.value) return
    const exists = saved.value.some((item) => item.id === graph.value?.id)
    const body = await saveWorkflow(graph.value, exists)
    adopt(body.workflow)
    saved.value = (await listWorkflows()).workflows
  })
}

async function runGraph() {
  await guard(async () => {
    if (dirty.value) adopt(parseEditor())
    if (!graph.value) return
    const input = runInput.value.trim() ? JSON.parse(runInput.value) : {}
    const body = await startRun({ graph: graph.value, input, wait: false })
    tab.value = 'monitor'
    await loadRuns(body.run.id)
  })
}

function download() {
  if (!graph.value) return
  const text = dirty.value ? editor.value : graphText(graph.value, format.value)
  const blob = new Blob([text], { type: format.value === 'yaml' ? 'application/yaml' : 'application/json' })
  const url = URL.createObjectURL(blob)
  const link = document.createElement('a')
  link.href = url
  link.download = `${graph.value.id || 'workflow'}.${format.value === 'yaml' ? 'yaml' : 'json'}`
  link.click()
  URL.revokeObjectURL(url)
}

function stopStream() {
  stream?.abort()
  stream = null
}

async function loadRuns(selectId?: string) {
  const body = await listRuns()
  runs.value = body.runs
  const id = selectId || run.value?.id || body.runs[0]?.id
  if (id) await openRun(id)
}

async function openRun(id: string) {
  stopStream()
  const [detail, points, history, planDoc, progressDoc] = await Promise.all([
    getRun(id),
    listCheckpoints(id),
    listEvents(id),
    getPlan(id),
    getProgress(id),
  ])
  run.value = detail.run
  checkpoints.value = points.checkpoints
  const last = points.checkpoints[points.checkpoints.length - 1]
  checkpoint.value = last ?? null
  events.value = history.events
  plan.value = planDoc.markdown
  progress.value = progressDoc.markdown
  const terminal = detail.run.status === 'succeeded' || detail.run.status === 'failed' || detail.run.status === 'cancelled'
  if (!terminal) {
    stream = new AbortController()
    const after = events.value.reduce((max, event) => Math.max(max, event.id), 0)
    const controller = stream
    void watchRun(id, after, (event) => {
      if (events.value.some((item) => item.id === event.id)) return
      events.value = [...events.value, event]
      if (event.kind === 'run_finished' || event.kind === 'run_failed' || event.kind === 'approval_needed') {
        void getRun(id).then((body) => {
          if (run.value?.id === id) run.value = body.run
        }).catch(() => undefined)
      }
    }, controller.signal).catch(() => undefined)
  }
}

async function openCheckpoint(id: string) {
  if (!run.value) return
  await guard(async () => {
    const body = await getCheckpoint(run.value!.id, id)
    checkpoint.value = body.checkpoint
  })
}

async function control(action: 'pause' | 'resume' | 'cancel') {
  if (!run.value) return
  await guard(async () => {
    const body = await controlRun(run.value!.id, action)
    run.value = body.run
    await loadRuns(body.run.id)
  })
}

async function fork() {
  if (!run.value || !checkpoint.value) return
  await guard(async () => {
    const override = overrideText.value.trim() ? JSON.parse(overrideText.value) : null
    const body = await forkRun(run.value!.id, checkpoint.value!.id, override)
    await loadRuns(body.run.id)
  })
}

async function loadApprovals() {
  const body = await listApprovals(approvalStatus.value)
  approvals.value = body.approvals
}

async function setApprovalStatus(status: string) {
  approvalStatus.value = status
  await guard(loadApprovals)
}

async function decide(id: string, decision: 'approve' | 'reject') {
  await guard(async () => {
    await decideApproval(id, decision, notes[id] || '')
    await loadApprovals()
  })
}

async function loadSchedules() {
  const [scheduleBody, workflowBody] = await Promise.all([listSchedules(), listWorkflows()])
  schedules.value = scheduleBody.schedules
  saved.value = workflowBody.workflows
  if (!schedule.workflow_id && saved.value[0]) schedule.workflow_id = saved.value[0].id
}

async function addSchedule() {
  await guard(async () => {
    const input = schedule.input.trim() ? JSON.parse(schedule.input) : {}
    const spec =
      schedule.kind === 'interval'
        ? { every_ms: schedule.every_ms }
        : schedule.kind === 'cron'
          ? { expr: schedule.expr }
          : schedule.kind === 'once'
            ? { at_ms: schedule.at_ms }
            : {}
    await createSchedule({
      workflow_id: schedule.workflow_id,
      kind: schedule.kind,
      spec,
      input,
      token: schedule.token,
    })
    await loadSchedules()
  })
}

async function removeSchedule(id: string) {
  await guard(async () => {
    await deleteSchedule(id)
    await loadSchedules()
  })
}

function show(next: Tab) {
  tab.value = next
  void guard(async () => {
    if (next === 'monitor') await loadRuns()
    if (next === 'approvals') await loadApprovals()
    if (next === 'schedules') await loadSchedules()
  })
}

onMounted(() => {
  void guard(loadStudio)
})

onUnmounted(stopStream)
</script>

<style scoped>
.head { margin-bottom: 8px; }
.head h2 { margin-bottom: 2px; }
.gallery {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(180px, 1fr));
  gap: 10px;
  margin-bottom: 14px;
}
.tile {
  text-align: left;
  background: var(--panel);
  border: 1px solid var(--border);
  border-radius: 10px;
  padding: 10px 12px;
  min-height: 92px;
}
.tile h3 {
  font-size: 0.95rem;
  margin-bottom: 4px;
  color: var(--text);
}
.tile p {
  display: -webkit-box;
  -webkit-line-clamp: 3;
  -webkit-box-orient: vertical;
  overflow: hidden;
}
.tile[aria-pressed='true'] {
  border-color: var(--accent);
  box-shadow: inset 0 0 0 1px var(--accent);
}
.studio { grid-template-columns: minmax(0, 1.15fr) minmax(320px, 0.85fr); }
.monitor { grid-template-columns: 260px minmax(0, 1fr); }
.graph-card { min-width: 0; }
.graph {
  width: 100%;
  height: auto;
  min-height: 240px;
  background: var(--panel-2);
  border: 1px solid var(--border);
  border-radius: 8px;
  margin: 8px 0;
}
.edge { fill: none; stroke: var(--muted); stroke-width: 1.5; }
.edge.loop { stroke-dasharray: 5 4; }
.edge.exit { stroke: var(--good); }
.arrow { fill: var(--muted); }
.edge-label {
  fill: var(--text);
  font-size: 11px;
  paint-order: stroke;
  stroke: var(--panel-2);
  stroke-width: 4px;
}
.node rect { fill: var(--panel); stroke: var(--border); stroke-width: 1.5; }
.node.selected rect { stroke: var(--accent); stroke-width: 2.5; }
.kind-llm_call rect, .kind-router rect { stroke: var(--accent); }
.kind-tool_call rect, .kind-code rect { stroke: var(--good); }
.kind-human_approval rect, .kind-evaluator rect { stroke: var(--warn); }
.kind-parallel_fan_out rect, .kind-agent_handoff rect, .kind-sub_agent rect { stroke: var(--bad); }
.node-title { fill: var(--text); font-size: 13px; font-weight: 650; }
.node-kind { fill: var(--muted); font-size: 11px; }
.builder, .actions { margin-top: 8px; }
.field.inline { min-width: 180px; }
.format { margin: 0; border-bottom: 0; }
.format button { padding: 4px 8px; }
.editor {
  font-family: var(--mono);
  font-size: 0.82rem;
  min-height: 240px;
  background: var(--panel-2);
}
.editor.short { min-height: 0; }
.issues { margin: 8px 0; padding-left: 18px; color: var(--bad); font-size: 0.85rem; }
.gauges {
  display: grid;
  grid-template-columns: repeat(5, minmax(0, 1fr));
  gap: 12px;
  margin-top: 10px;
}
.gauge .row { flex-wrap: nowrap; justify-content: space-between; gap: 6px; }
.gauge .mono { white-space: nowrap; font-size: 0.75rem; }
@media (max-width: 800px) { .gauges { grid-template-columns: repeat(2, minmax(0, 1fr)); } }
.track {
  height: 8px;
  background: var(--bg);
  border: 1px solid var(--border);
  border-radius: 99px;
  overflow: hidden;
  margin-top: 4px;
}
.fill { height: 100%; background: var(--accent); }
.fill.warn { background: var(--warn); }
.fill.bad { background: var(--bad); }
.runs, .approvals, .timeline { list-style: none; }
.run {
  width: 100%;
  text-align: left;
  background: transparent;
  border: 0;
  border-bottom: 1px solid var(--border);
  padding: 8px 2px;
  display: flex;
  flex-direction: column;
  gap: 2px;
}
.run[aria-current='true'] { background: var(--panel-2); border-radius: 8px; padding-inline: 6px; }
.timeline { max-height: 220px; overflow: auto; }
.timeline li {
  display: grid;
  grid-template-columns: 88px max-content minmax(0, 1fr);
  gap: 8px;
  align-items: baseline;
  padding: 5px 0;
  border-bottom: 1px solid var(--border);
  font-size: 0.85rem;
}
.markdown {
  white-space: pre-wrap;
  word-break: break-word;
  font-family: var(--mono);
  font-size: 0.8rem;
  background: var(--panel-2);
  color: var(--text);
  border-radius: 8px;
  padding: 8px 10px;
  max-height: 140px;
  overflow: auto;
  margin: 4px 0 8px;
}
.approval { padding: 10px 0; border-bottom: 1px solid var(--border); }
.approval p { margin: 6px 0; }
.stack { display: flex; flex-direction: column; gap: 0; min-width: 0; }
.stack > .split { margin-bottom: 14px; }
.node-form { margin-top: 8px; }
tr.sel { cursor: pointer; }
tbody tr { cursor: pointer; }
@media (max-width: 900px) {
  .studio, .monitor { grid-template-columns: minmax(0, 1fr); }
}
</style>
