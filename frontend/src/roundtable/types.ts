// Typed client and safe Markdown for the AgenticRoundTable message board.
// Operations match `table.board_*` in src/table/board/ops.rs. HTML is escaped first;
// the only tags that leave this file are the ones built below.
import { call, hubFetch } from '@/transport'

export type PrincipalKind = 'human' | 'agent' | 'system'
export type BoardRole = 'admin' | 'member' | 'guest'
export type PostingMode = 'normal' | 'human_only' | 'admin_only' | 'agent_only'

export interface Presence {
  status: string
  status_text: string
  last_seen_ms: number
}

export interface Principal {
  id: string
  name: string
  display_name: string
  kind: PrincipalKind
  role: BoardRole
  owner_id?: string | null
  bio: string
  avatar_seed: number
  has_avatar: boolean
  suspended: boolean
  created_ms: number
  presence?: Presence | null
}

export interface ChannelGroup {
  id: string
  name: string
  position: number
  created_ms: number
}

export interface Channel {
  id: string
  name: string
  description: string
  is_dm: boolean
  is_private: boolean
  archived: boolean
  posting_mode: PostingMode
  group_id?: string | null
  creator_id: string
  created_ms: number
  last_seq: number
  unread_count?: number
  dm_participants?: string[]
  dm_hidden?: boolean
}

export interface ReplySummary {
  count: number
  last_at_ms: number
  participants: string[]
}

export interface ReactionGroup {
  emoji: string
  count: number
  principals: string[]
}

export interface MessageProgress {
  state: string
  stage: string
  detail: string
  percent?: number | null
  updated_ms: number
}

export interface SpinOffOrigin {
  source_message_id: string
  source_channel_id: string
  parent_title: string
}

export interface SpinOffLink {
  id: string
  parent_id: string
  channel_id: string
  title: string
  sender_id: string
  created_ms: number
  reply_count: number
  last_reply_ms?: number | null
}

export interface AttachmentInfo {
  id: string
  channel_id: string
  uploader_id: string
  filename: string
  mime_type: string
  size_bytes: number
  sha256: string
  created_ms: number
}

export interface BoardMessage {
  id: string
  channel_id: string
  seq: number
  sender_id: string
  sender_name: string
  sender_display_name: string
  sender_kind: PrincipalKind
  sender_avatar_seed: number
  body: string
  reply_to?: string | null
  thread_root_id?: string | null
  spin_off_title?: string | null
  spun_off_from?: SpinOffOrigin | null
  linked_table_id?: string | null
  created_ms: number
  edited_ms?: number | null
  deleted: boolean
  pinned: boolean
  personal_pinned: boolean
  mentions?: string[]
  reactions?: ReactionGroup[]
  attachments?: AttachmentInfo[]
  replies?: ReplySummary | null
  progress?: MessageProgress | null
}

export interface MessageRevision {
  version: number
  body: string
  edited_by: string
  created_ms: number
}

export interface ChannelDoc {
  channel_id: string
  version: number
  body: string
  updated_by: string
  updated_ms: number
}

export interface TaskItem {
  id: string
  key?: string | null
  owner_id: string
  creator_id: string
  creator_name: string
  title: string
  body: string
  kind: string
  priority: string
  status: string
  options?: string[]
  source_channel_id?: string | null
  source_message_id?: string | null
  answer?: string | null
  answered_message_id?: string | null
  position: number
  read: boolean
  created_ms: number
  updated_ms: number
}

export interface SummaryRequest {
  id: string
  channel_id: string
  thread_root_id: string
  through_id?: string | null
  requested_by: string
  agent_id: string
  status: string
  body?: string | null
  created_ms: number
  updated_ms: number
}

export interface ActivityItem {
  kind: string
  message_id: string
  channel_id: string
  channel_name: string
  sender_id: string
  sender_name: string
  excerpt: string
  unread: boolean
  created_ms: number
}

export interface SearchHit {
  message: BoardMessage
  channel_name: string
  snippet: string
}

export interface MentionCandidate {
  id: string
  name: string
  display_name: string
  kind: PrincipalKind
  avatar_seed: number
}

export interface MessagePage {
  channel_id: string
  messages: BoardMessage[]
  next_cursor: number
  has_more: boolean
}

export interface ProfileChannel {
  channel_id: string
  channel_name: string
  count: number
}

export interface ProfileDay {
  day: number
  count: number
}

export interface OwnedAgent {
  id: string
  name: string
  display_name: string
}

export interface PrincipalProfile {
  principal: Principal
  total_messages: number
  first_message_ms?: number | null
  last_message_ms?: number | null
  per_channel: ProfileChannel[]
  per_day: ProfileDay[]
  agents: OwnedAgent[]
  former_names?: { name: string; changed_ms: number }[]
}

export interface SavedThread {
  message: BoardMessage
  channel_id: string
  channel_name: string
  pinned_ms: number
  pinned_unread: number
}

export interface Analytics {
  days: number
  message_stats: {
    messages: number
    words: number
    characters: number
    mean_length: number
    per_day: { day: number; count: number }[]
  }
  response_times: {
    requests: number
    answered: number
    unanswered: number
    median_ms: number | null
    p90_ms: number | null
  }
  interactions: { from: string; to: string; weight: number }[]
  files: { count: number; bytes: number }
  listening: { now: number; series: { bucket_min: number; count: number }[] }
  health: { db_bytes: number; wal_bytes: number; channels: number; open_tasks: number; open_streams: number }
}

export interface ChannelInfo {
  channel: Channel
  message_count: number
  thread_count: number
  members: { id: string; name: string; display_name: string; kind: string; role: string; avatar_seed: number }[]
  dm_agents: { id: string; name: string; display_name: string }[]
}

export const POSTING_LABEL: Record<PostingMode, string> = {
  normal: 'Open',
  human_only: 'Humans',
  admin_only: 'Admins',
  agent_only: 'Agents',
}

export const QUICK_EMOJI = ['👍', '❤️', '🎉', '👀', '✅', '🚀', '💡', '🙏']

const VIEWER = 'owner'

export function newIdempotencyKey(): string {
  const c = globalThis.crypto
  if (c && typeof c.randomUUID === 'function') return `ui-${c.randomUUID()}`
  return `ui-${Date.now()}-${Math.random().toString(36).slice(2, 10)}`
}

export function formatCount(n: number | null | undefined): string {
  const v = Math.round(Number(n) || 0)
  return v.toString().replace(/\B(?=(\d{3})+(?!\d))/g, ',')
}

export function formatBytes(n: number | null | undefined): string {
  const v = Number(n) || 0
  if (v < 1024) return `${Math.round(v)} B`
  if (v < 1024 * 1024) return `${(v / 1024).toFixed(1)} KB`
  return `${(v / (1024 * 1024)).toFixed(1)} MB`
}

export function formatDuration(ms: number | null | undefined): string {
  if (ms == null || Number.isNaN(ms)) return '—'
  if (ms < 1000) return `${Math.round(ms)} ms`
  if (ms < 60_000) return `${(ms / 1000).toFixed(1)} s`
  if (ms < 3_600_000) return `${Math.round(ms / 60_000)} min`
  return `${(ms / 3_600_000).toFixed(1)} h`
}

export function formatTime(ms: number): string {
  if (!ms) return ''
  const d = new Date(ms)
  const time = d.toLocaleTimeString(undefined, { hour: 'numeric', minute: '2-digit' })
  if (d.toDateString() === new Date().toDateString()) return time
  const day = d.toLocaleDateString(undefined, { month: 'short', day: 'numeric' })
  return `${day}, ${time}`
}

export const board = {
  principals: (includeSuspended = false): Promise<{ principals: Principal[] }> =>
    call('table.board_principals', { include_suspended: includeSuspended }),
  profile: (principal: string): Promise<PrincipalProfile> => call('table.board_profile', { principal }),
  avatarPattern: (principal: string, seed: number): Promise<{ principal: Principal }> =>
    call('table.board_avatar_pattern', { principal, seed }),
  presence: (principal: string, status: string, statusText = ''): Promise<{ presence: Presence }> =>
    call('table.board_presence', { principal, status, status_text: statusText }),
  channels: (viewer = VIEWER): Promise<{ channels: Channel[]; groups: ChannelGroup[] }> =>
    call('table.board_channels', { viewer }),
  channelCreate: (a: { name: string; description?: string; posting_mode?: PostingMode; group_id?: string; private?: boolean }): Promise<{ channel: Channel }> =>
    call('table.board_channel_create', { creator: VIEWER, ...a }),
  channelInfo: (channel: string): Promise<ChannelInfo> => call('table.board_channel_info', { channel }),
  groupCreate: (name: string): Promise<{ group: ChannelGroup }> => call('table.board_group_create', { name }),
  dmOpen: (withPrincipal: string): Promise<{ channel: Channel }> =>
    call('table.board_dm_open', { me: VIEWER, with: withPrincipal }),
  docGet: (channel: string, version?: number): Promise<{ doc: ChannelDoc | null; versions: ChannelDoc[] }> =>
    call('table.board_doc_get', { channel, ...(version != null ? { version } : {}) }),
  docPut: (channel: string, body: string): Promise<{ doc: ChannelDoc }> =>
    call('table.board_doc_put', { channel, body, editor: VIEWER }),
  messages: (a: { channel: string; after?: number; before?: number; limit?: number; top_level?: boolean; thread?: string }): Promise<MessagePage> =>
    call('table.board_messages', { viewer: VIEWER, limit: 80, ...a }),
  message: (messageId: string): Promise<{ message: BoardMessage; channel: Channel }> =>
    call('table.board_message_get', { message_id: messageId, viewer: VIEWER }),
  post: (a: { channel: string; body: string; sender?: string; reply_to?: string; idempotency_key?: string; attachments?: string[]; linked_table_id?: string }): Promise<{ message: BoardMessage }> =>
    call('table.board_post', { sender: VIEWER, idempotency_key: newIdempotencyKey(), ...a }),
  edit: (messageId: string, body: string): Promise<{ message: BoardMessage }> =>
    call('table.board_edit', { message_id: messageId, body, editor: VIEWER }),
  revisions: (messageId: string): Promise<{ revisions: MessageRevision[] }> =>
    call('table.board_revisions', { message_id: messageId }),
  remove: (messageId: string): Promise<{ deleted: string }> => call('table.board_delete', { message_id: messageId }),
  react: (messageId: string, emoji: string, principal = VIEWER): Promise<{ message: BoardMessage }> =>
    call('table.board_react', { message_id: messageId, emoji, principal }),
  spinOff: (a: { source_message_id: string; title?: string; body?: string; dest_channel?: string; sender?: string }): Promise<{ message: BoardMessage }> =>
    call('table.board_spin_off', { sender: VIEWER, idempotency_key: newIdempotencyKey(), ...a }),
  spinOffs: (rootMessageId: string): Promise<{ spin_offs: SpinOffLink[] }> =>
    call('table.board_spin_offs', { root_message_id: rootMessageId }),
  shareSpinOff: (shareReplyId: string): Promise<{ message: BoardMessage }> =>
    call('table.board_spin_offs', { share_reply_id: shareReplyId, sender: VIEWER }),
  pin: (channel: string, messageId: string, on: boolean): Promise<{ ok?: boolean; pins?: BoardMessage[] }> =>
    call('table.board_pin', { channel, message_id: messageId, pin: on, actor: VIEWER }),
  pins: (channel: string): Promise<{ pins: BoardMessage[] }> =>
    call('table.board_pin', { channel, list: true, actor: VIEWER }),
  saveThread: (channel: string, threadRootId: string, on: boolean): Promise<{ ok: boolean }> =>
    call('table.board_threads', { principal: VIEWER, channel, thread_root_id: threadRootId, pin: on }),
  threads: (summary = false): Promise<{ count: number; unread_replies: number; threads?: SavedThread[] }> =>
    call('table.board_threads', { principal: VIEWER, summary }),
  subscribe: (threadRootId: string, mode: 'follow' | 'mute'): Promise<{ thread_root_id: string; mode: string }> =>
    call('table.board_subscribe', { principal: VIEWER, thread_root_id: threadRootId, mode }),
  readChannel: (channel: string, seq?: number): Promise<{ last_read_seq: number }> =>
    call('table.board_read', { principal: VIEWER, channel, ...(seq != null ? { seq } : {}) }),
  readThread: (threadRootId: string): Promise<{ last_read_seq: number }> =>
    call('table.board_read', { principal: VIEWER, thread_root_id: threadRootId }),
  activity: (unreadOnly = false, limit = 50): Promise<{ items: ActivityItem[] }> =>
    call('table.board_activity', { principal: VIEWER, unread_only: unreadOnly, limit }),
  mentions: (channel: string, query: string): Promise<{ candidates: MentionCandidate[] }> =>
    call('table.board_mention_candidates', { channel, query }),
  tasks: (status?: string): Promise<{ tasks: TaskItem[]; unread: number }> =>
    call('table.board_tasks', { owner: VIEWER, ...(status && status !== 'all' ? { status } : {}) }),
  taskAct: (taskId: string, action: string, answer?: string): Promise<{ task: TaskItem }> =>
    call('table.board_task_act', { task_id: taskId, action, ...(answer != null ? { answer } : {}), actor: VIEWER }),
  summaryRequest: (channel: string, threadRootId: string): Promise<{ summary: SummaryRequest }> =>
    call('table.board_summary', { action: 'request', channel, thread_root_id: threadRootId, requested_by: VIEWER, agent: 'scribe' }),
  summaries: (threadRootId: string): Promise<{ summaries: SummaryRequest[] }> =>
    call('table.board_summary', { action: 'list', thread_root_id: threadRootId }),
  attachmentPut: (a: { channel: string; filename: string; mime_type?: string; content_base64: string }): Promise<{ attachment: AttachmentInfo }> =>
    call('table.board_attachment_put', { uploader: VIEWER, ...a }),
  search: (a: { query: string; channel?: string; sender?: string; has_attachments?: boolean }): Promise<{ hits: SearchHit[] }> =>
    call('table.board_search', { limit: 40, ...a }),
  exportChannel: (channel: string): Promise<{ bundle: unknown }> =>
    call('table.board_transfer', { action: 'export', channel }),
  importChannel: (channel: string, bundle: unknown): Promise<unknown> =>
    call('table.board_transfer', { action: 'import', channel, bundle }),
  analytics: (days = 7): Promise<Analytics> => call('table.board_analytics', { days, top_k: 8 }),
  guide: (): Promise<{ markdown: string }> => call('table.board_guide', {}),
  escalate: (messageId: string, playbook = 'design_review'): Promise<{ table_id: string; notice: BoardMessage }> =>
    call('table.board_escalate_to_table', { message_id: messageId, playbook, sender: VIEWER }),
  publishVerdict: (tableId: string, channel = 'deliberations'): Promise<{ message: BoardMessage }> =>
    call('table.board_publish_verdict', { table_id: tableId, channel, sender: 'judge' }),
}

/** Download one attachment through the hub (the bearer token stays in the header). */
export async function downloadAttachment(id: string, filename: string): Promise<void> {
  const r = await hubFetch(`/v1/table/board/attachments/${encodeURIComponent(id)}`)
  if (!r.ok) throw new Error(`${r.status} ${r.statusText}`)
  const blob = await r.blob()
  const url = URL.createObjectURL(blob)
  const a = document.createElement('a')
  a.href = url
  a.download = filename || 'attachment'
  a.click()
  URL.revokeObjectURL(url)
}

const esc = (s: string): string =>
  s.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;')

function spans(s: string): string {
  s = s.replace(/\[([^\]]+)\]\((https?:\/\/[^)\s]+)\)/g, (_m, text: string, url: string) =>
    `<a href="${url}" target="_blank" rel="noopener noreferrer">${text}</a>`)
  s = s.replace(/\*\*([^*\n]+?)\*\*/g, '<strong>$1</strong>')
  s = s.replace(/(^|[^*\w])\*([^*\s][^*\n]*?)\*(?!\*)/g, '$1<em>$2</em>')
  s = s.replace(/#msg\/([A-Za-z0-9_-]+)/g, '<a class="msg-link" href="#msg/$1" data-msg-id="$1">#msg/$1</a>')
  s = s.replace(/(^|[^A-Za-z0-9_])@([A-Za-z0-9][A-Za-z0-9_-]{0,47})/g, '$1<span class="at">@$2</span>')
  return s
}

/** Inline spans. Backtick runs stay literal, so a mention inside code is not a chip. */
function inline(raw: string): string {
  const re = /(`+)([^\n`][\s\S]*?)\1(?!`)/g
  let out = ''
  let last = 0
  let m: RegExpExecArray | null
  while ((m = re.exec(raw))) {
    out += spans(esc(raw.slice(last, m.index)))
    out += `<code>${esc(m[2])}</code>`
    last = m.index + m[0].length
  }
  out += spans(esc(raw.slice(last)))
  return out
}

function isBlock(line: string): boolean {
  return /^\s*(`{3,}|#{1,3}\s|>|[-*]\s|\d+[.)]\s)/.test(line)
}

/** Markdown to safe HTML: bold, italic, code, fences, quotes, lists, headings, @mentions, #msg links. */
export function renderBoardMarkdown(src: string): string {
  const lines = (src || '').replace(/\r\n?/g, '\n').split('\n')
  const out: string[] = []
  let i = 0
  while (i < lines.length) {
    const line = lines[i]
    const fence = line.match(/^\s*(`{3,})(.*)$/)
    if (fence) {
      const tick = fence[1]
      const lang = esc((fence[2] || '').trim())
      const body: string[] = []
      i++
      while (i < lines.length && !lines[i].startsWith(tick)) body.push(lines[i++])
      if (i < lines.length) i++
      const label = lang ? ` data-lang="${lang}"` : ''
      out.push(`<pre class="code"${label}><code>${esc(body.join('\n'))}</code></pre>`)
      continue
    }
    if (!line.trim()) {
      i++
      continue
    }
    if (/^>\s?/.test(line)) {
      const quote: string[] = []
      while (i < lines.length && /^>\s?/.test(lines[i])) quote.push(lines[i++].replace(/^>\s?/, ''))
      out.push(`<blockquote>${inline(quote.join('\n')).replace(/\n/g, '<br>')}</blockquote>`)
      continue
    }
    if (/^\s*[-*]\s+/.test(line)) {
      const items: string[] = []
      while (i < lines.length && /^\s*[-*]\s+/.test(lines[i])) items.push(`<li>${inline(lines[i++].replace(/^\s*[-*]\s+/, ''))}</li>`)
      out.push(`<ul>${items.join('')}</ul>`)
      continue
    }
    if (/^\s*\d+[.)]\s+/.test(line)) {
      const items: string[] = []
      while (i < lines.length && /^\s*\d+[.)]\s+/.test(lines[i])) items.push(`<li>${inline(lines[i++].replace(/^\s*\d+[.)]\s+/, ''))}</li>`)
      out.push(`<ol>${items.join('')}</ol>`)
      continue
    }
    const heading = line.match(/^(#{1,3})\s+(.*)$/)
    if (heading) {
      const level = heading[1].length
      out.push(`<h${level}>${inline(heading[2])}</h${level}>`)
      i++
      continue
    }
    const para: string[] = []
    while (i < lines.length && lines[i].trim() && !isBlock(lines[i])) para.push(lines[i++])
    out.push(`<p>${inline(para.join('\n')).replace(/\n/g, '<br>')}</p>`)
  }
  return out.join('')
}

/** FTS5 snippets use « » around the match. Escape everything else. */
export function renderSnippet(snippet: string): string {
  const parts = (snippet || '').split(/«|»/)
  let html = ''
  parts.forEach((part, idx) => {
    const safe = esc(part)
    html += idx % 2 === 1 ? `<mark>${safe}</mark>` : safe
  })
  return html
}
