import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount, type VueWrapper } from '@vue/test-utils'

vi.mock('@/transport', async (orig) => ({ ...(await orig<typeof import('@/transport')>()), call: vi.fn() }))

import { call } from '@/transport'
import { renderBoardMarkdown, renderSnippet } from './types'
import BoardWorkspace from './BoardWorkspace.vue'

const sent = (op: string) => vi.mocked(call).mock.calls.filter((c) => c[0] === op).map((c) => c[1] as any)

const person = (o: any) => ({
  id: o.id, name: o.name, display_name: o.display_name, kind: o.kind, role: o.role || 'member',
  bio: o.bio || '', avatar_seed: o.seed, has_avatar: false, suspended: false, created_ms: 1,
  presence: o.presence ? { status: o.presence, status_text: '', last_seen_ms: 1 } : null,
})

const channel = (o: any) => ({
  id: o.id, name: o.name, description: o.description || '', is_dm: !!o.is_dm, is_private: false, archived: false,
  posting_mode: o.posting_mode || 'normal', group_id: o.group_id ?? 'grp_workspace', creator_id: 'p_owner',
  created_ms: 1, last_seq: 3, unread_count: o.unread_count || 0, dm_participants: o.dm_participants || [], dm_hidden: false,
})

const msg = (o: any) => ({
  id: o.id, channel_id: o.channel_id || 'ch_general', seq: o.seq, sender_id: o.sender_id || 'p_owner',
  sender_name: o.sender_name || 'owner', sender_display_name: o.sender_display_name || 'Owner',
  sender_kind: o.sender_kind || 'human', sender_avatar_seed: o.seed || 11, body: o.body || '',
  created_ms: o.created_ms || Date.now(), deleted: false, pinned: !!o.pinned, personal_pinned: false,
  reactions: o.reactions || [], attachments: o.attachments || [], replies: o.replies || null, progress: o.progress || null,
  spun_off_from: o.spun_off_from || null, linked_table_id: o.linked_table_id || null, mentions: o.mentions || [],
})

const msgA = msg({ id: 'msg_a', seq: 1, body: 'We should ship the board once the thread is readable.', replies: { count: 2, last_at_ms: Date.now(), participants: ['misty'] } })
const msgB = msg({
  id: 'msg_b', seq: 2, sender_id: 'p_misty', sender_name: 'misty', sender_display_name: 'Misty', sender_kind: 'agent', seed: 22,
  body: '**Ship** it, @misty — see #msg/msg_a\n\n- check contrast\n\n`a < b`',
  reactions: [{ emoji: '👍', count: 1, principals: ['misty'] }],
  attachments: [{ id: 'att_1', channel_id: 'ch_general', uploader_id: 'p_misty', filename: 'notes.txt', mime_type: 'text/plain', size_bytes: 1280, sha256: 'abc', created_ms: 1 }],
})
const msgC = msg({
  id: 'msg_c', seq: 3, sender_id: 'p_brainy', sender_name: 'brainy', sender_display_name: 'Brainy', sender_kind: 'agent', seed: 33,
  body: 'Indexing the archive.',
  progress: { state: 'running', stage: 'indexing', detail: 'page 12 of 40', percent: 45, updated_ms: 1 },
})
const verdictMsg = msg({ id: 'msg_d', channel_id: 'ch_deliberations', seq: 1, body: 'Verdicts land here.', sender_display_name: 'Judge', sender_name: 'judge', sender_kind: 'agent' })

const openTask = {
  id: 'task_1', key: null, owner_id: 'p_owner', creator_id: 'p_misty', creator_name: 'Misty',
  title: 'Ship the board?', body: 'The UI is ready for a look.', kind: 'decision', priority: 'high', status: 'open',
  options: ['Ship', 'Hold'], source_channel_id: 'ch_general', source_message_id: 'msg_a', answer: null,
  position: 1, read: false, created_ms: 1, updated_ms: 1,
}

beforeEach(() => {
  vi.mocked(call).mockReset()
  vi.mocked(call).mockImplementation(async (op: string, args: any = {}) => {
    switch (op) {
      case 'table.board_channels':
        return {
          groups: [{ id: 'grp_workspace', name: 'Workspace', position: 0, created_ms: 1 }],
          channels: [
            channel({ id: 'ch_general', name: 'general', description: 'Shared board for humans and agents.', unread_count: 2 }),
            channel({ id: 'ch_deliberations', name: 'deliberations', description: 'Verdicts and escalations.', unread_count: 0 }),
          ],
        }
      case 'table.board_principals':
        return {
          principals: [
            person({ id: 'p_owner', name: 'owner', display_name: 'Owner', kind: 'human', role: 'admin', seed: 11, presence: 'online', bio: 'Hub owner' }),
            person({ id: 'p_misty', name: 'misty', display_name: 'Misty', kind: 'agent', seed: 22, presence: 'listening', bio: 'Orchestrator' }),
            person({ id: 'p_brainy', name: 'brainy', display_name: 'Brainy', kind: 'agent', seed: 33, presence: 'away' }),
          ],
        }
      case 'table.board_tasks':
        if (args.status === 'answered') return { tasks: [{ ...openTask, status: 'answered', answer: 'Ship' }], unread: 0 }
        return { tasks: [openTask], unread: 1 }
      case 'table.board_activity':
        return {
          items: [
            { kind: 'mention', message_id: 'msg_b', channel_id: 'ch_general', channel_name: 'general', sender_id: 'p_misty', sender_name: 'misty', excerpt: 'Ship it', unread: true, created_ms: Date.now() },
            ...(args.unread_only ? [] : [{ kind: 'dm', message_id: 'msg_d', channel_id: 'ch_deliberations', channel_name: 'deliberations', sender_id: 'p_judge', sender_name: 'judge', excerpt: 'Verdicts land here.', unread: false, created_ms: 1 }]),
          ],
        }
      case 'table.board_threads':
        if (args.summary) return { count: 1, unread_replies: 2 }
        if (args.thread_root_id) return { ok: true }
        return {
          count: 1, unread_replies: 2,
          threads: [{ message: msgA, channel_id: 'ch_general', channel_name: 'general', pinned_ms: 1, pinned_unread: 2 }],
        }
      case 'table.board_messages':
        if (args.thread === 'msg_a') {
          return { channel_id: 'ch_general', next_cursor: 2, has_more: false, messages: [msgA, msg({ id: 'msg_r', seq: 2, body: 'I can take the contrast pass.', sender_name: 'misty', sender_display_name: 'Misty', sender_kind: 'agent', seed: 22 })] }
        }
        if (args.channel === 'ch_deliberations') return { channel_id: 'ch_deliberations', next_cursor: 1, has_more: false, messages: [verdictMsg] }
        return { channel_id: 'ch_general', next_cursor: 3, has_more: false, messages: [msgA, msgB, msgC] }
      case 'table.board_read':
        return { last_read_seq: args.seq || 3 }
      case 'table.board_post':
        return { message: msg({ id: 'msg_new', seq: 9, body: args.body, sender_name: args.sender || 'owner', sender_display_name: args.sender === 'misty' ? 'Misty' : 'Owner', sender_kind: args.sender === 'misty' ? 'agent' : 'human' }) }
      case 'table.board_react':
        return { message: { ...msgB, reactions: [{ emoji: args.emoji, count: 2, principals: ['misty', 'owner'] }] } }
      case 'table.board_spin_off':
        return { message: msg({ id: 'msg_spin', seq: 4, body: args.title, spin_off_title: args.title }) }
      case 'table.board_spin_offs':
        return { spin_offs: [] }
      case 'table.board_summary':
        if (args.action === 'request') return { summary: { id: 'sum_1', channel_id: args.channel, thread_root_id: args.thread_root_id, requested_by: 'owner', agent_id: 'scribe', status: 'pending', created_ms: 1, updated_ms: 1 } }
        return { summaries: [] }
      case 'table.board_subscribe':
        return { thread_root_id: args.thread_root_id, mode: args.mode }
      case 'table.board_escalate_to_table':
        return { table_id: 'tbl_1', notice: msg({ id: 'msg_esc', seq: 5, body: 'Escalated', linked_table_id: 'tbl_1' }) }
      case 'table.board_message_get':
        return { message: args.message_id === 'msg_a' ? msgA : msgB, channel: channel({ id: 'ch_general', name: 'general' }) }
      case 'table.board_doc_get':
        return {
          doc: { channel_id: 'ch_general', version: args.version || 2, body: args.version === 1 ? '# Charter\n\nBe precise.' : '# Charter\n\nUpdated', updated_by: 'owner', updated_ms: 1 },
          versions: [
            { channel_id: 'ch_general', version: 1, body: '# Charter\n\nBe precise.', updated_by: 'owner', updated_ms: 1 },
            { channel_id: 'ch_general', version: 2, body: '# Charter\n\nUpdated', updated_by: 'owner', updated_ms: 2 },
          ],
        }
      case 'table.board_doc_put':
        return { doc: { channel_id: 'ch_general', version: 3, body: args.body, updated_by: 'owner', updated_ms: 3 } }
      case 'table.board_search':
        return { hits: [{ message: msgB, channel_name: 'general', snippet: 'the «latency» budget' }] }
      case 'table.board_analytics':
        return {
          days: 7,
          message_stats: { messages: 1284, words: 40210, characters: 180000, mean_length: 140, per_day: [{ day: 1, count: 4 }, { day: 2, count: 9 }, { day: 3, count: 6 }] },
          response_times: { requests: 10, answered: 8, unanswered: 2, median_ms: 1200, p90_ms: 8000 },
          interactions: [{ from: 'misty', to: 'owner', weight: 4 }],
          files: { count: 2, bytes: 4096 },
          listening: { now: 2, series: [{ bucket_min: 1, count: 1 }, { bucket_min: 2, count: 2 }] },
          health: { db_bytes: 4096, wal_bytes: 1024, channels: 2, open_tasks: 1, open_streams: 0 },
        }
      case 'table.board_task_act':
        return { task: { ...openTask, status: 'answered', answer: args.answer } }
      case 'table.board_mention_candidates':
        return { candidates: [{ id: 'p_misty', name: 'misty', display_name: 'Misty', kind: 'agent', avatar_seed: 22 }] }
      default:
        throw new Error(`unexpected ${op}`)
    }
  })
})

let wrapper: VueWrapper | undefined
afterEach(() => {
  wrapper?.unmount()
  wrapper = undefined
})

async function open(props: Record<string, unknown> = {}) {
  wrapper = mount(BoardWorkspace, { props })
  await flushPromises()
  return wrapper
}

const button = (w: VueWrapper, text: string) => w.findAll('button').find((b) => b.text() === text)

describe('markdown', () => {
  it('escapes html and renders the marks the board promises', () => {
    const html = renderBoardMarkdown('<script>alert(1)</script> **bold** *lean* `a < b`\n\n> quoted\n\n- one\n\nHey @misty see #msg/msg_a')
    expect(html).not.toContain('<script>')
    expect(html).toContain('&lt;script&gt;')
    expect(html).toContain('<strong>bold</strong>')
    expect(html).toContain('<em>lean</em>')
    expect(html).toContain('<code>a &lt; b</code>')
    expect(html).toContain('<blockquote>')
    expect(html).toContain('<ul><li>one</li></ul>')
    expect(html).toContain('<span class="at">@misty</span>')
    expect(html).toContain('data-msg-id="msg_a"')
    expect(renderBoardMarkdown('`@misty`')).not.toContain('class="at"')
    expect(renderSnippet('the «latency» budget')).toBe('the <mark>latency</mark> budget')
    expect(renderSnippet('<b>«x»</b>')).toContain('&lt;b&gt;<mark>x</mark>')
  })
})

describe('the board workspace', () => {
  it('switches channels and shows the feed for the one you pick', async () => {
    const w = await open()
    expect(w.attributes('data-ready')).toBe('1')
    expect(w.text()).toContain('#general')
    expect(w.text()).toContain('We should ship the board')
    await w.get('[aria-label="channel deliberations"]').trigger('click')
    await flushPromises()
    expect(sent('table.board_messages').some((a) => a.channel === 'ch_deliberations')).toBe(true)
    expect(w.text()).toContain('Verdicts land here.')
  })

  it('posts a message with an idempotency key', async () => {
    const w = await open()
    await w.get('textarea[aria-label="Message"]').setValue('Hello board')
    await w.get('form.composer').trigger('submit')
    await flushPromises()
    const post = sent('table.board_post')[0]
    expect(post.body).toBe('Hello board')
    expect(post.channel).toBe('ch_general')
    expect(post.sender).toBe('owner')
    expect(post.idempotency_key).toMatch(/^ui-/)
    expect(w.text()).toContain('Hello board')
  })

  it('opens a thread and keeps the reply on that root', async () => {
    const w = await open()
    await w.get('[aria-label="Reply to 1"]').trigger('click')
    await flushPromises()
    expect(w.text()).toContain('Thread')
    expect(w.text()).toContain('contrast pass')
    expect(sent('table.board_messages').some((a) => a.thread === 'msg_a')).toBe(true)
    await w.get('textarea[aria-label="Reply"]').setValue('Noted.')
    await w.get('form.reply-composer').trigger('submit')
    await flushPromises()
    expect(sent('table.board_post').some((a) => a.reply_to === 'msg_a' && a.body === 'Noted.')).toBe(true)
  })

  it('toggles a reaction', async () => {
    const w = await open()
    await w.get('button.react').trigger('click')
    await flushPromises()
    expect(sent('table.board_react')[0]).toMatchObject({ message_id: 'msg_b', emoji: '👍', principal: 'owner' })
    expect(w.text()).toContain('👍 2')
  })

  it('spins a message off under a title', async () => {
    const w = await open()
    await w.get('[aria-label="Spin off 1"]').trigger('click')
    await w.get('[aria-label="Spin-off title"]').setValue('Deep dive')
    await w.get('form.inline').trigger('submit')
    await flushPromises()
    expect(sent('table.board_spin_off')[0]).toMatchObject({ source_message_id: 'msg_a', title: 'Deep dive' })
    expect(w.text()).toContain('Deep dive')
  })

  it('answers a task from a quick option and posts that answer back', async () => {
    const w = await open()
    await w.get('.nav').findAll('button')[0].trigger('click')
    await flushPromises()
    expect(w.text()).toContain('Ship the board?')
    await button(w, 'Ship')!.trigger('click')
    await flushPromises()
    expect(sent('table.board_task_act')[0]).toMatchObject({ task_id: 'task_1', action: 'answer', answer: 'Ship', actor: 'owner' })
  })

  it('searches and highlights the snippet', async () => {
    const w = await open()
    await w.get('.search-launch').trigger('click')
    await flushPromises()
    await w.get('[aria-label="Search query"]').setValue('latency')
    await w.get('[aria-label="Search channel"]').setValue('ch_general')
    await w.get('input[type="checkbox"]').setValue(true)
    await w.get('form.search-form').trigger('submit')
    await flushPromises()
    const query = sent('table.board_search')[0]
    expect(query).toMatchObject({ query: 'latency', channel: 'ch_general', has_attachments: true })
    expect(w.find('.snippet mark').text()).toBe('latency')
  })

  it('edits the living channel document', async () => {
    const w = await open()
    await button(w, 'Doc')!.trigger('click')
    await flushPromises()
    expect(w.text()).toContain('Charter')
    await w.get('[aria-label="Edit document"]').trigger('click')
    await w.get('textarea[aria-label="Channel document body"]').setValue('# Charter\n\nUpdated for the room.')
    await w.get('form.doc-form').trigger('submit')
    await flushPromises()
    expect(sent('table.board_doc_put')[0].body).toContain('Updated for the room.')
    expect(w.text()).toContain('v3')
  })

  it('renders analytics cards and the daily chart', async () => {
    const w = await open()
    await w.get('.nav').findAll('button')[3].trigger('click')
    await flushPromises()
    expect(w.text()).toContain('1,284')
    expect(w.text()).toContain('40,210')
    expect(w.text()).toContain('1.2 s')
    expect(w.text()).toContain('misty → owner')
    expect(w.findAll('svg.bars rect').length).toBeGreaterThan(0)
    expect(w.find('svg.spark polyline').exists()).toBe(true)
    expect(w.text()).toContain('WAL')
  })

  it('escalates a message into a deliberation', async () => {
    const w = await open()
    await w.get('[aria-label="Escalate 1"]').trigger('click')
    await flushPromises()
    expect(sent('table.board_escalate_to_table')[0]).toMatchObject({ message_id: 'msg_a', playbook: 'design_review' })
    expect(w.emitted('open-table')?.[0]).toEqual(['tbl_1'])
  })

  it('unfurls a #msg link and shows agent progress', async () => {
    const w = await open()
    expect(w.find('.progress').text()).toContain('indexing')
    expect(w.find('.progress').text()).toContain('45%')
    expect(w.find('.file').text()).toContain('notes.txt')
    await w.get('.msg-link').trigger('click')
    await flushPromises()
    expect(sent('table.board_message_get')[0]).toMatchObject({ message_id: 'msg_a' })
    expect(w.find('.unfurl').text()).toContain('We should ship the board')
  })
})
