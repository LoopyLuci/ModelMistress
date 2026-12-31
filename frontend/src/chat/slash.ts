// Slash commands in the unified chat composer: BrainBuilder actions and ReferenceEngine search.
// They run as hub operations and render as an assistant turn with tool and citation telemetry.

export type SlashCommand =
  | { kind: 'help' }
  | { kind: 'bb-status' }
  | { kind: 'bb-models'; filter: string }
  | { kind: 'bb-distill'; teacher: string; student: string; epochs: number }
  | { kind: 'bb-benchmark'; model: string }
  | { kind: 'bb-promote'; model: string; tier: string }
  | { kind: 'ref'; query: string }
  | { kind: 'invalid'; message: string }

export interface ToolNote {
  name: string
  ok: boolean
}

export interface CitationNote {
  index: number
  title: string
  source_type?: string
}

export interface SavingsNote {
  tokens_saved: number
  savings_pct: number
  compressed_tokens: number
}

export interface SlashTurn {
  markdown: string
  agent: string
  tools: ToolNote[]
  citations?: CitationNote[]
  savings?: SavingsNote
  promptTokens: number | null
  completionTokens: number | null
}

export interface SlashApi {
  status: () => Promise<any>
  models: (filter: string) => Promise<any>
  distill: (teacher: string, student: string, epochs: number) => Promise<any>
  benchmark: (model: string) => Promise<any>
  promote: (model: string, tier: string) => Promise<any>
  search: (query: string) => Promise<any>
}

const HELP = `**Chat commands**

- \`/bb status\` — BrainBuilder specs, experiments, and the install root
- \`/bb models [filter]\` — browse local GGUF files and checkpoints
- \`/bb distill [teacher] [student] [epochs]\` — dry-run a GPU-courtesy distillation plan
- \`/bb benchmark [model]\` — read held-out benchmark reports
- \`/bb promote <model> [tier]\` — queue a Promotion Gate request
- \`/ref <query>\` — ReferenceEngine search with compressed citations`

export function slashHint(raw: string): string {
  const t = raw.trimStart()
  if (!t.startsWith('/')) return ''
  if (t === '/' || t === '/b' || t.startsWith('/bb')) {
    return '/bb status · models [filter] · distill [teacher] [student] [epochs] · benchmark [model] · promote <model> [tier]'
  }
  if (t.startsWith('/ref')) return '/ref <query> — token-efficient local and web search with numbered citations'
  return 'Commands: /bb status, /bb models, /bb distill, /bb benchmark, /bb promote, /ref <query>'
}

/** Parse a composer line. Returns null when the text is an ordinary message. */
export function parseSlash(raw: string): SlashCommand | null {
  const text = raw.trim()
  if (!text.startsWith('/')) return null
  const match = text.match(/^\/([A-Za-z][\w-]*)(?:\s+([\s\S]*))?$/)
  if (!match) return null
  const cmd = match[1].toLowerCase()
  const rest = (match[2] || '').trim()
  if (cmd === 'ref') {
    if (!rest) return { kind: 'invalid', message: 'Usage: `/ref <query>`' }
    return { kind: 'ref', query: rest.slice(0, 500) }
  }
  if (cmd !== 'bb') return null
  const parts = rest.split(/\s+/).filter(Boolean)
  const sub = (parts[0] || 'help').toLowerCase()
  const args = parts.slice(1)
  switch (sub) {
    case 'help':
    case '?':
      return { kind: 'help' }
    case 'status':
      return { kind: 'bb-status' }
    case 'models':
    case 'browse':
      return { kind: 'bb-models', filter: args.join(' ') }
    case 'distill': {
      const epochs = Math.min(20, Math.max(1, Math.trunc(Number(args[2]) || 3)))
      return {
        kind: 'bb-distill',
        teacher: args[0] || 'omni-v7-8gb',
        student: args[1] || 'omni-v7-2gb',
        epochs,
      }
    }
    case 'benchmark':
    case 'bench':
      return { kind: 'bb-benchmark', model: args.join(' ') }
    case 'promote':
      if (!args[0]) return { kind: 'invalid', message: 'Usage: `/bb promote <model> [tier]`' }
      return { kind: 'bb-promote', model: args[0], tier: args[1] || 'candidate' }
    default:
      return { kind: 'invalid', message: `Unknown BrainBuilder command \`/bb ${sub}\`.\n\n${HELP}` }
  }
}

function turn(markdown: string, agent: string, tools: ToolNote[], extra: Partial<SlashTurn> = {}): SlashTurn {
  return {
    markdown,
    agent,
    tools,
    citations: extra.citations,
    savings: extra.savings,
    promptTokens: extra.promptTokens ?? null,
    completionTokens: extra.completionTokens ?? Math.max(1, Math.round(markdown.length / 4)),
  }
}

function fail(agent: string, tool: string, message: string): SlashTurn {
  return turn(`**${tool}** failed.\n\n${message}`, agent, [{ name: tool, ok: false }], { completionTokens: null })
}

function asRecord(v: unknown): Record<string, unknown> {
  return v && typeof v === 'object' ? (v as Record<string, unknown>) : {}
}

function textOf(v: unknown, fallback = '—'): string {
  if (v == null || v === '') return fallback
  if (typeof v === 'string' || typeof v === 'number' || typeof v === 'boolean') return String(v)
  return fallback
}

export async function executeSlash(cmd: SlashCommand, api: SlashApi, promptChars = 0): Promise<SlashTurn> {
  const promptTokens = Math.max(1, Math.round(promptChars / 4))
  if (cmd.kind === 'help') return turn(HELP, 'Misty', [], { promptTokens, completionTokens: 80 })
  if (cmd.kind === 'invalid') return turn(cmd.message, 'Misty', [], { promptTokens })

  try {
    if (cmd.kind === 'bb-status') {
      const raw = await api.status()
      const specs = Array.isArray(raw.saved_specs) ? raw.saved_specs.length : 0
      const experiments = Array.isArray(raw.experiments) ? raw.experiments.length : 0
      const md = [
        '**BrainBuilder status**',
        '',
        `- **Installed:** ${raw.installed === false ? 'no' : 'yes'}`,
        `- **Root:** \`${textOf(raw.brainbuilder_root, 'default')}\``,
        `- **Saved specs:** ${specs}`,
        `- **Experiments:** ${experiments}`,
      ].join('\n')
      return turn(md, 'Brainy', [{ name: 'bb_status', ok: raw.ok !== false }], { promptTokens })
    }

    if (cmd.kind === 'bb-models') {
      const raw = await api.models(cmd.filter)
      const models = (Array.isArray(raw.models) ? (raw.models as unknown[]) : []).map((item: unknown) => asRecord(item))
      const lines = models.slice(0, 8).map((m: Record<string, unknown>, i: number) => {
        const mb = Number(m.size_mb) || 0
        const size = mb >= 1024 ? `${(mb / 1024).toFixed(2)} GB` : `${Math.round(mb)} MB`
        return `${i + 1}. \`${textOf(m.name)}\` · ${textOf(m.format, 'file')} · ${size}`
      })
      const md = [
        `**Local models**${cmd.filter ? ` matching \`${cmd.filter}\`` : ''}`,
        '',
        `${textOf(raw.count, String(models.length))} found.`,
        '',
        lines.join('\n') || '_No models matched._',
        models.length > 8 ? `\n…and ${models.length - 8} more.` : '',
      ].join('\n')
      return turn(md, 'Brainy', [{ name: 'bb_browse_models', ok: raw.ok !== false }], { promptTokens })
    }

    if (cmd.kind === 'bb-distill') {
      const raw = await api.distill(cmd.teacher, cmd.student, cmd.epochs)
      const plan = asRecord(raw.plan)
      const courtesy = asRecord(plan.courtesy)
      const md = [
        '**Distillation plan** (dry run)',
        '',
        `- **Teacher:** \`${textOf(plan.teacher, cmd.teacher)}\``,
        `- **Student:** \`${textOf(plan.student, cmd.student)}\``,
        `- **Epochs:** ${textOf(plan.epochs, String(cmd.epochs))}`,
        `- **GPU courtesy:** ≤${textOf(courtesy.max_gpu_compute_pct, '65')}% compute, ≤${textOf(courtesy.max_vram_pct, '72')}% VRAM, ${textOf(courtesy.process_priority, 'BelowNormal')}`,
        '- **Launch:** not started. An active GPU run is left alone.',
        raw.saved_to ? `- **Saved:** \`${textOf(raw.saved_to)}\`` : '',
      ]
        .filter(Boolean)
        .join('\n')
      return turn(md, 'Brainy', [{ name: 'bb_distill', ok: raw.ok !== false }], { promptTokens })
    }

    if (cmd.kind === 'bb-benchmark') {
      const raw = await api.benchmark(cmd.model)
      const n = Number(raw.report_count ?? (Array.isArray(raw.reports) ? raw.reports.length : 0))
      const md = [
        '**Benchmarks**',
        '',
        `- **Suite:** ${textOf(raw.suite, 'held_out_v2')}`,
        `- **Model:** ${cmd.model || 'all candidates'}`,
        `- **Reports:** ${Number.isFinite(n) ? n : 0}`,
        raw.hint ? `\n${textOf(raw.hint)}` : '',
      ].join('\n')
      return turn(md, 'Brainy', [{ name: 'bb_benchmark', ok: raw.ok !== false }], { promptTokens })
    }

    if (cmd.kind === 'bb-promote') {
      const raw = await api.promote(cmd.model, cmd.tier)
      const req = asRecord(raw.request)
      const md = [
        '**Promotion request**',
        '',
        `- **Model:** \`${textOf(req.model, cmd.model)}\``,
        `- **Tier:** ${textOf(req.target_tier, cmd.tier)}`,
        `- **Status:** ${textOf(req.status, 'pending_promotion_gate')}`,
        '- The Promotion Gate evaluates honesty, accuracy, and speed. This command only queues the request.',
      ].join('\n')
      return turn(md, 'Brainy', [{ name: 'bb_promote', ok: raw.ok !== false }], { promptTokens })
    }

    const raw = await api.search(cmd.query)
    const hits = (Array.isArray(raw.hits) ? (raw.hits as unknown[]) : []).map((item: unknown) => asRecord(item))
    const compression = asRecord(raw.compression)
    const citations: CitationNote[] = hits.slice(0, 6).map((h: Record<string, unknown>, i: number) => ({
      index: Number(h.index) || i + 1,
      title: textOf(h.title, 'Untitled'),
      source_type: typeof h.source_type === 'string' ? h.source_type : undefined,
    }))
    const body = hits
      .slice(0, 6)
      .map((h: Record<string, unknown>, i: number) => {
        const n = Number(h.index) || i + 1
        const kind = textOf(h.source_type, 'source')
        const snip = textOf(h.snippet, '')
        return `**[${n}] ${textOf(h.title, 'Untitled')}** · ${kind}\n\n${snip}`
      })
      .join('\n\n')
    const saved = Number(compression.tokens_saved)
    const pct = Number(compression.savings_pct)
    const compressed = Number(compression.compressed_tokens)
    const savings =
      Number.isFinite(saved) && Number.isFinite(pct)
        ? { tokens_saved: saved, savings_pct: pct, compressed_tokens: Number.isFinite(compressed) ? compressed : 0 }
        : undefined
    const offline = raw.reachable === false
    const md = [
      `**ReferenceEngine** · ${cmd.query}`,
      '',
      offline
        ? textOf(raw.error, 'ReferenceEngine is offline.')
        : savings
          ? `${citations.length} citations · ${savings.compressed_tokens} tok · saved ${savings.savings_pct}% (${savings.tokens_saved} tok).`
          : `${citations.length} citations.`,
      '',
      body || (offline ? '' : '_No matching sources._'),
    ]
      .filter((line) => line !== '')
      .join('\n')
    return turn(md, 'Misty', [{ name: 'ref_search', ok: raw.ok !== false && !offline }], {
      promptTokens,
      citations,
      savings,
      completionTokens: savings?.compressed_tokens ?? null,
    })
  } catch (e: unknown) {
    const message = e instanceof Error ? e.message : String(e)
    const tool =
      cmd.kind === 'ref'
        ? 'ref_search'
        : cmd.kind === 'bb-status'
          ? 'bb_status'
          : cmd.kind === 'bb-models'
            ? 'bb_browse_models'
            : cmd.kind === 'bb-distill'
              ? 'bb_distill'
              : cmd.kind === 'bb-benchmark'
                ? 'bb_benchmark'
                : 'bb_promote'
    return fail(cmd.kind === 'ref' ? 'Misty' : 'Brainy', tool, message)
  }
}
