<template>
  <div
    class="workspace"
    :class="{ 'show-drawer': !!drawer }"
    :data-view="view"
    :data-ready="ready ? '1' : '0'"
    @keydown.esc="onEscape"
  >
    <aside class="rail" aria-label="Board">
      <div class="rail-scroll">
        <p class="eyebrow">Message board</p>
        <button type="button" class="search-launch" @click="openView('search')">
          <span>Search</span>
          <kbd>Ctrl K</kbd>
        </button>

        <nav class="nav" aria-label="Board views">
          <button type="button" :class="{ on: view === 'tasks' }" @click="openView('tasks')">
            <span>Tasks</span>
            <em v-if="taskUnread" class="badge">{{ taskUnread }}</em>
          </button>
          <button type="button" :class="{ on: view === 'activity' }" @click="openView('activity')">
            <span>Activity</span>
            <em v-if="activityUnread" class="badge">{{ activityUnread }}</em>
          </button>
          <button type="button" :class="{ on: view === 'saved' }" @click="openView('saved')">
            <span>Saved threads</span>
            <em v-if="savedUnread" class="badge">{{ savedUnread }}</em>
          </button>
          <button type="button" :class="{ on: view === 'analytics' }" @click="openView('analytics')">
            <span>Analytics</span>
          </button>
        </nav>

        <section class="rail-sec">
          <header class="sec-h">
            <span>Channels</span>
            <button type="button" class="texty" @click="showCreate = !showCreate">{{ showCreate ? 'Close' : 'New' }}</button>
          </header>
          <form v-if="showCreate" class="mini" @submit.prevent="createChannel">
            <input v-model="newChannel" type="text" aria-label="new channel" placeholder="channel-name" maxlength="48" />
            <select v-model="newMode" aria-label="posting mode">
              <option value="normal">Open</option>
              <option value="human_only">Humans</option>
              <option value="admin_only">Admins</option>
              <option value="agent_only">Agents</option>
            </select>
            <button class="btn" type="submit" :disabled="!newChannel.trim()">Add</button>
          </form>
          <div v-for="g in visibleGroups" :key="g.id">
            <button type="button" class="group" :aria-expanded="!collapsed[g.id]" @click="toggleGroup(g.id)">
              <span class="caret" :class="{ shut: collapsed[g.id] }" aria-hidden="true"></span>
              {{ g.name }}
            </button>
            <div v-show="!collapsed[g.id]">
              <button
                v-for="c in channelsIn(g.id)"
                :key="c.id"
                type="button"
                class="chan"
                :class="{ on: channel?.id === c.id && view === 'feed' }"
                :aria-label="`channel ${c.name}`"
                @click="selectChannel(c)"
              >
                <span class="hash">#</span>
                <span class="grow clip">{{ c.name }}</span>
                <span v-if="c.posting_mode !== 'normal'" class="mode">{{ POSTING_LABEL[c.posting_mode] }}</span>
                <em v-if="c.unread_count" class="badge">{{ c.unread_count }}</em>
              </button>
            </div>
          </div>
          <button
            v-for="c in channelsIn(null)"
            :key="c.id"
            type="button"
            class="chan"
            :class="{ on: channel?.id === c.id && view === 'feed' }"
            :aria-label="`channel ${c.name}`"
            @click="selectChannel(c)"
          >
            <span class="hash">#</span>
            <span class="grow clip">{{ c.name }}</span>
            <span v-if="c.posting_mode !== 'normal'" class="mode">{{ POSTING_LABEL[c.posting_mode] }}</span>
            <em v-if="c.unread_count" class="badge">{{ c.unread_count }}</em>
          </button>
        </section>

        <section class="rail-sec">
          <header class="sec-h"><span>Direct messages</span></header>
          <form class="mini" @submit.prevent="openDm">
            <select v-model="dmWith" aria-label="direct message with">
              <option value="">Someone…</option>
              <option v-for="p in principals.filter(x => x.name !== 'owner')" :key="p.id" :value="p.name">{{ p.display_name }}</option>
            </select>
            <button class="btn" type="submit" :disabled="!dmWith">Open</button>
          </form>
          <button
            v-for="c in dms"
            :key="c.id"
            type="button"
            class="chan"
            :class="{ on: channel?.id === c.id && view === 'feed' }"
            @click="selectChannel(c)"
          >
            <span class="grow clip">{{ dmTitle(c) }}</span>
            <em v-if="c.unread_count" class="badge">{{ c.unread_count }}</em>
          </button>
          <p v-if="!dms.length" class="quiet">No open conversations.</p>
        </section>
      </div>

      <footer class="roster">
        <header class="sec-h"><span>Present</span><span class="quiet">{{ presentCount }} live</span></header>
        <button v-for="p in roster" :key="p.id" type="button" class="person" @click="showProfile(p)">
          <PatternAvatar :seed="p.avatar_seed" :kind="p.kind" :presence="p.presence?.status || ''" :name="p.display_name" :size="26" />
          <span class="grow clip">{{ p.display_name }}</span>
          <span class="quiet">{{ presenceLabel(p) }}</span>
        </button>
      </footer>
    </aside>

    <main class="stage">
      <header v-if="view === 'feed' && channel" class="stage-h">
        <div class="grow min">
          <h3 class="chan-name">{{ channel.is_dm ? dmTitle(channel) : '#' + channel.name }}</h3>
          <p v-if="channel.description" class="topic">{{ channel.description }}</p>
        </div>
        <span class="pill mode-pill">{{ POSTING_LABEL[channel.posting_mode] }}</span>
        <button type="button" class="btn" :class="{ on: drawer === 'doc' }" @click="showDoc">Doc</button>
        <button type="button" class="btn" :class="{ on: drawer === 'pins' }" @click="showPins">Pins</button>
        <button type="button" class="btn" :class="{ on: drawer === 'info' }" @click="showInfo">Info</button>
        <button type="button" class="btn" @click="markRead">Mark read</button>
      </header>
      <header v-else class="stage-h">
        <div class="grow">
          <h3 class="chan-name">{{ viewTitle }}</h3>
          <p class="topic">{{ viewBlurb }}</p>
        </div>
      </header>

      <p v-if="error" class="board-error" role="alert">
        {{ error }}
        <button type="button" class="texty" @click="error = ''">Dismiss</button>
      </p>
      <p v-if="notice" class="notice">{{ notice }}</p>

      <div v-if="!ready" class="boot empty">Loading the board…</div>

      <template v-else-if="view === 'feed'">
        <div ref="streamEl" class="stream">
          <article v-if="unfurl" class="unfurl">
            <header class="msg-h">
              <PatternAvatar :seed="unfurl.sender_avatar_seed" :kind="unfurl.sender_kind" :name="unfurl.sender_display_name" :size="28" />
              <strong>{{ unfurl.sender_display_name }}</strong>
              <span class="quiet">#{{ channelName(unfurl.channel_id) }} · #{{ unfurl.seq }}</span>
              <span class="grow"></span>
              <button type="button" class="texty" @click="unfurl = null">Close</button>
            </header>
            <div class="body" v-html="render(unfurl.body)"></div>
            <button type="button" class="btn" @click="openThread(unfurl)">Open thread</button>
          </article>

          <p v-if="!messages.length" class="empty">No messages yet. The first note sets the tone of this channel.</p>

          <article v-for="m in messages" :id="'msg-' + m.id" :key="m.id" class="msg" :class="{ mine: m.sender_name === sender, hi: highlight === m.id }">
            <p v-if="m.spun_off_from" class="origin">Spun off from {{ m.spun_off_from.parent_title || 'a thread' }}</p>
            <header class="msg-h">
              <PatternAvatar :seed="m.sender_avatar_seed" :kind="m.sender_kind" :presence="presenceOf(m.sender_name)" :name="m.sender_display_name" :size="36" />
              <strong>{{ m.sender_display_name }}</strong>
              <span class="role" :class="m.sender_kind">{{ m.sender_kind === 'human' ? 'Person' : m.sender_kind === 'system' ? 'System' : 'Agent' }}</span>
              <button v-if="m.linked_table_id" type="button" class="pill link" @click="emit('open-table', m.linked_table_id || '')">Round table</button>
              <span class="grow"></span>
              <time class="quiet" :datetime="new Date(m.created_ms).toISOString()">{{ formatTime(m.created_ms) }}</time>
              <span class="seq">#{{ m.seq }}</span>
            </header>

            <div class="actions">
              <button type="button" :aria-label="`Reply to ${m.seq}`" @click="openThread(m)">Reply</button>
              <button type="button" :aria-label="`React to ${m.seq}`" @click="reactFor = reactFor === m.id ? '' : m.id">React</button>
              <button type="button" :aria-label="`Pin ${m.seq}`" @click="togglePin(m)">{{ m.pinned ? 'Unpin' : 'Pin' }}</button>
              <button type="button" :aria-label="`Save thread ${m.seq}`" @click="toggleSave(m)">{{ m.personal_pinned ? 'Saved' : 'Save' }}</button>
              <button type="button" :aria-label="`Spin off ${m.seq}`" @click="spinFor = spinFor === m.id ? '' : m.id">Spin off</button>
              <button type="button" :aria-label="`Escalate ${m.seq}`" @click="escalate(m)">Escalate</button>
              <button type="button" :aria-label="`Edit ${m.seq}`" @click="beginEdit(m)">Edit</button>
              <button type="button" class="danger" :aria-label="`Delete ${m.seq}`" @click="confirmDelete = confirmDelete === m.id ? '' : m.id">Delete</button>
            </div>

            <div v-if="reactFor === m.id" class="emoji-pop">
              <button v-for="e in QUICK_EMOJI" :key="e" type="button" :aria-label="`react ${e}`" @click="react(m, e)">{{ e }}</button>
            </div>
            <form v-if="spinFor === m.id" class="inline" @submit.prevent="spinOff(m)">
              <input v-model="spinTitle" type="text" aria-label="Spin-off title" placeholder="Title of the spin-off" />
              <button class="btn" type="submit">Create spin-off</button>
            </form>
            <form v-if="editFor === m.id" class="inline" @submit.prevent="saveEdit(m)">
              <textarea v-model="editDraft" rows="3" :aria-label="`Edit body ${m.seq}`"></textarea>
              <button class="btn" type="button" @click="loadRevisions(m)">Revisions</button>
              <button class="btn primary" type="submit">Save edit</button>
            </form>
            <ul v-if="revsFor === m.id" class="revs">
              <li v-for="r in revisions" :key="r.version"><span class="quiet">v{{ r.version }} · {{ r.edited_by }}</span><p>{{ r.body }}</p></li>
              <li v-if="!revisions.length" class="quiet">No earlier revisions.</li>
            </ul>
            <p v-if="confirmDelete === m.id" class="confirm">
              Remove this message?
              <button type="button" class="btn danger" @click="removeMessage(m)">Delete</button>
              <button type="button" class="btn" @click="confirmDelete = ''">Cancel</button>
            </p>

            <p v-if="m.deleted" class="quiet">This message was removed.</p>
            <div v-else class="body" @click="onBodyClick" v-html="render(m.body)"></div>

            <div v-if="m.progress" class="progress">
              <div class="msg-h">
                <span class="prog-name">{{ m.progress.stage || m.progress.state }}</span>
                <span class="grow"></span>
                <span class="mono">{{ m.progress.percent == null ? '' : Math.round(m.progress.percent) + '%' }}</span>
              </div>
              <div class="track" role="progressbar" :aria-valuenow="Math.round(m.progress.percent || 0)" aria-valuemin="0" aria-valuemax="100">
                <div class="fill" :style="{ width: pct(m.progress.percent) }"></div>
              </div>
              <p v-if="m.progress.detail" class="quiet">{{ m.progress.detail }}</p>
            </div>

            <div v-for="a in m.attachments || []" :key="a.id" class="file">
              <span class="file-ico" aria-hidden="true"></span>
              <span class="file-meta grow min">
                <strong>{{ a.filename }}</strong>
                <span class="quiet">{{ a.mime_type }} · {{ formatBytes(a.size_bytes) }}</span>
              </span>
              <button type="button" class="btn" @click="saveFile(a)">Save</button>
            </div>

            <div v-if="m.reactions?.length" class="reacts">
              <button
                v-for="r in m.reactions"
                :key="r.emoji"
                type="button"
                class="react"
                :class="{ on: r.principals.includes(sender) }"
                @click="react(m, r.emoji)"
              >{{ r.emoji }} {{ r.count }}</button>
            </div>

            <button v-if="m.replies && m.replies.count" type="button" class="replybar" @click="openThread(m)">
              <span class="faces">
                <PatternAvatar v-for="name in m.replies.participants.slice(0, 4)" :key="name" :seed="seedOf(name)" :kind="kindOf(name)" :size="18" :name="name" />
              </span>
              <span>{{ m.replies.count }} {{ m.replies.count === 1 ? 'reply' : 'replies' }}</span>
              <span class="quiet">Last {{ formatTime(m.replies.last_at_ms) }}</span>
            </button>
          </article>
        </div>

        <form class="composer" @submit.prevent="send()">
          <ul v-if="candidates.length" class="mentions" role="listbox">
            <li v-for="c in candidates" :key="c.id">
              <button type="button" @click="pickMention(c.name)">
                <PatternAvatar :seed="c.avatar_seed" :kind="c.kind" :size="22" :name="c.display_name" />
                <span>{{ c.display_name }}</span>
                <span class="quiet">@{{ c.name }}</span>
              </button>
            </li>
          </ul>
          <textarea
            v-model="draft"
            rows="1"
            aria-label="Message"
            :placeholder="channel ? `Message ${channel.is_dm ? dmTitle(channel) : '#' + channel.name}. Enter to send.` : 'Pick a channel'"
            :disabled="!channel || !!blocked"
            @keydown="onComposerKey"
          ></textarea>
          <div v-if="emojiOpen" class="emoji-pop flat">
            <button v-for="e in QUICK_EMOJI" :key="e" type="button" @click="insertEmoji(e)">{{ e }}</button>
          </div>
          <div v-if="pending.length" class="pending">
            <span v-for="f in pending" :key="f.id" class="pill">{{ f.filename }}</span>
          </div>
          <div class="compose-bar">
            <button type="button" class="btn" @click="emojiOpen = !emojiOpen">Emoji</button>
            <button type="button" class="btn" @click="fileInput?.click()">Attach</button>
            <input ref="fileInput" class="sr" type="file" multiple aria-label="Attach files" @change="onFiles" />
            <select v-model="sender" aria-label="Sender">
              <option v-for="p in principals" :key="p.id" :value="p.name">{{ p.display_name }}</option>
            </select>
            <span class="grow"></span>
            <span v-if="blocked" class="quiet">{{ blocked }}</span>
            <button class="btn primary" type="submit" :disabled="!canSend">Send</button>
          </div>
        </form>
      </template>

      <div v-else-if="view === 'tasks'" class="stream pad">
        <div class="filters" role="tablist">
          <button type="button" :class="{ on: taskFilter === 'open' }" @click="setTaskFilter('open')">Open</button>
          <button type="button" :class="{ on: taskFilter === 'answered' }" @click="setTaskFilter('answered')">Answered</button>
          <button type="button" :class="{ on: taskFilter === 'all' }" @click="setTaskFilter('all')">All</button>
        </div>
        <p v-if="!tasks.length" class="empty">The queue is clear.</p>
        <article v-for="task in tasks" :key="task.id" class="cardish">
          <header class="msg-h">
            <strong class="grow">{{ task.title }}</strong>
            <span class="pill" :class="task.priority">{{ task.priority }}</span>
            <span class="pill">{{ task.kind }}</span>
            <span class="pill">{{ task.status }}</span>
          </header>
          <p class="quiet">{{ task.creator_name }}</p>
          <p v-if="task.body" class="task-body">{{ task.body }}</p>
          <p v-if="task.answer" class="answer">Answer: {{ task.answer }}</p>
          <div v-if="task.status === 'open'" class="option-row">
            <button v-for="opt in task.options || []" :key="opt" type="button" class="btn" @click="answerTask(task, opt)">{{ opt }}</button>
          </div>
          <form v-if="task.status === 'open'" class="inline" @submit.prevent="answerTask(task, taskDrafts[task.id] || '')">
            <input v-model="taskDrafts[task.id]" type="text" :aria-label="`Answer ${task.title}`" placeholder="Write an answer" />
            <button class="btn primary" type="submit" :disabled="!(taskDrafts[task.id] || '').trim()">Answer</button>
          </form>
        </article>
      </div>

      <div v-else-if="view === 'activity'" class="stream pad">
        <label class="check"><input v-model="unreadOnly" type="checkbox" @change="loadActivity" /> Unread only</label>
        <p v-if="!activity.length" class="empty">Nothing new. Mentions, followed replies, and direct messages land here.</p>
        <button v-for="item in activity" :key="item.kind + item.message_id" type="button" class="cardish hit" @click="jumpTo(item.message_id, item.channel_id)">
          <header class="msg-h">
            <span class="pill">{{ item.kind }}</span>
            <strong>{{ item.sender_name }}</strong>
            <span class="quiet">#{{ item.channel_name }}</span>
            <span class="grow"></span>
            <span v-if="item.unread" class="badge">New</span>
            <time class="quiet">{{ formatTime(item.created_ms) }}</time>
          </header>
          <p>{{ item.excerpt }}</p>
        </button>
      </div>

      <div v-else-if="view === 'saved'" class="stream pad">
        <p v-if="!saved.length" class="empty">No saved threads. Save one from a message to keep it close.</p>
        <button v-for="th in saved" :key="th.message.id" type="button" class="cardish hit" @click="openSaved(th)">
          <header class="msg-h">
            <span class="pill">#{{ th.channel_name }}</span>
            <strong class="grow clip">{{ th.message.sender_display_name }}</strong>
            <span v-if="th.pinned_unread" class="badge">{{ th.pinned_unread }} new</span>
          </header>
          <p class="clip2">{{ th.message.body }}</p>
        </button>
      </div>

      <div v-else-if="view === 'search'" class="stream pad">
        <form class="search-form" @submit.prevent="runSearch">
          <input ref="searchEl" v-model="searchQuery" type="text" aria-label="Search query" placeholder="Search messages" />
          <select v-model="searchChannel" aria-label="Search channel">
            <option value="">All channels</option>
            <option v-for="c in roomChannels" :key="c.id" :value="c.id">#{{ c.name }}</option>
          </select>
          <input v-model="searchSender" type="text" aria-label="Search sender" placeholder="Sender" />
          <label class="check"><input v-model="searchFiles" type="checkbox" /> Has attachments</label>
          <button class="btn primary" type="submit" :disabled="!searchQuery.trim()">Search</button>
        </form>
        <p v-if="searched && !hits.length" class="empty">No matches.</p>
        <p v-if="!searched" class="empty">Search the board. Decisions, names, and file notes.</p>
        <button v-for="hit in hits" :key="hit.message.id" type="button" class="cardish hit" @click="jumpTo(hit.message.id, hit.message.channel_id)">
          <header class="msg-h">
            <strong>{{ hit.message.sender_display_name }}</strong>
            <span class="quiet">#{{ hit.channel_name }} · #{{ hit.message.seq }}</span>
          </header>
          <p class="snippet" v-html="renderSnippet(hit.snippet)"></p>
        </button>
      </div>

      <div v-else-if="view === 'analytics'" class="stream pad">
        <p v-if="!analytics" class="empty">Gathering the last 7 days…</p>
        <template v-else>
          <section class="kpis">
            <article><span>Messages</span><strong>{{ formatCount(analytics.message_stats.messages) }}</strong></article>
            <article><span>Words</span><strong>{{ formatCount(analytics.message_stats.words) }}</strong></article>
            <article><span>Median response</span><strong>{{ formatDuration(analytics.response_times.median_ms) }}</strong></article>
            <article><span>p90 response</span><strong>{{ formatDuration(analytics.response_times.p90_ms) }}</strong></article>
            <article><span>Active agents</span><strong>{{ formatCount(analytics.listening.now) }}</strong></article>
            <article>
              <span>Database</span>
              <strong class="small-kpi">{{ formatBytes(analytics.health.db_bytes) }}</strong>
              <em class="quiet">WAL {{ formatBytes(analytics.health.wal_bytes) }}</em>
            </article>
          </section>
          <div class="charts">
            <section class="chart">
              <h4>Daily volume</h4>
              <svg viewBox="0 0 280 122" class="bars" role="img" aria-label="Messages per day">
                <line x1="8" y1="100" x2="272" y2="100" class="axis" />
                <rect v-for="(b, i) in dayBars" :key="i" :x="b.x" :y="b.y" :width="b.w" :height="b.h" rx="3" class="bar" />
                <text v-for="(b, i) in dayBars" :key="'d' + i" :x="b.x + b.w / 2" y="116" text-anchor="middle" class="tick">{{ b.label }}</text>
              </svg>
              <p v-if="!dayBars.length" class="quiet">No messages in this window.</p>
            </section>
            <section class="chart">
              <h4>Human–agent pairs</h4>
              <p v-if="!analytics.interactions.length" class="quiet">No replies across roles yet.</p>
              <div v-for="pair in analytics.interactions" :key="pair.from + pair.to" class="pair">
                <span class="pair-name">{{ pair.from }} → {{ pair.to }}</span>
                <div class="track"><div class="fill" :style="{ width: pairWidth(pair.weight) }"></div></div>
                <span class="mono">{{ pair.weight }}</span>
              </div>
            </section>
          </div>
          <section class="chart spark-card">
            <h4>Listening agents</h4>
            <svg viewBox="0 0 280 40" class="spark" role="img" aria-label="Listening agents">
              <polyline v-if="spark" :points="spark" />
            </svg>
            <p class="quiet">{{ analytics.listening.now }} listening now · {{ analytics.health.channels }} channels · {{ analytics.health.open_tasks }} open tasks</p>
          </section>
        </template>
      </div>
    </main>

    <aside v-if="drawer" class="drawer" :aria-label="drawerTitle">
      <header class="stage-h tight">
        <h3 class="chan-name grow">{{ drawerTitle }}</h3>
        <button type="button" class="btn" @click="drawer = ''">Close</button>
      </header>
      <div class="drawer-body">
        <template v-if="drawer === 'thread'">
          <div class="thread-tools">
            <button type="button" class="btn" :class="{ on: threadMode === 'follow' }" @click="follow('follow')">Follow</button>
            <button type="button" class="btn" :class="{ on: threadMode === 'mute' }" @click="follow('mute')">Mute</button>
            <button type="button" class="btn" @click="threadRoot && togglePin(threadRoot)">Pin</button>
            <button type="button" class="btn" @click="requestSummary">Scribe summary</button>
            <button type="button" class="btn" @click="threadRoot && escalate(threadRoot)">Escalate</button>
          </div>
          <article v-for="s in summaries" :key="s.id" class="cardish summary">
            <header class="msg-h">
              <span class="pill">Scribe</span>
              <span class="quiet">{{ s.status }}</span>
            </header>
            <p v-if="s.body">{{ s.body }}</p>
            <p v-else class="quiet">Summary requested. Scribe will write it back here.</p>
          </article>
          <section v-if="spinLinks.length" class="spin-list">
            <h4>Spin-offs</h4>
            <p v-for="link in spinLinks" :key="link.id" class="spin-row">
              <span class="grow">{{ link.title }}</span>
              <span class="quiet">{{ link.reply_count }} replies</span>
            </p>
          </section>
          <article v-for="m in threadMessages" :key="m.id" class="thread-msg">
            <header class="msg-h">
              <PatternAvatar :seed="m.sender_avatar_seed" :kind="m.sender_kind" :name="m.sender_display_name" :size="28" />
              <strong>{{ m.sender_display_name }}</strong>
              <span class="role" :class="m.sender_kind">{{ m.sender_kind === 'human' ? 'Person' : 'Agent' }}</span>
              <span class="grow"></span>
              <span class="quiet">#{{ m.seq }}</span>
            </header>
            <div class="body" v-html="render(m.body)"></div>
          </article>
          <form class="reply-composer" @submit.prevent="send(threadRootId)">
            <textarea v-model="replyDraft" rows="3" aria-label="Reply" placeholder="Reply in this thread"></textarea>
            <div class="compose-bar">
              <span class="grow"></span>
              <button class="btn primary" type="submit" :disabled="!replyDraft.trim() || sending">Reply</button>
            </div>
          </form>
        </template>

        <template v-else-if="drawer === 'doc'">
          <div class="thread-tools">
            <button v-for="v in docVersions" :key="v.version" type="button" class="btn" :class="{ on: viewingDoc === v.version }" @click="viewDoc(v.version)">v{{ v.version }}</button>
            <button type="button" class="btn" :aria-label="docEditing ? 'Preview document' : 'Edit document'" @click="docEditing = !docEditing">{{ docEditing ? 'Preview' : 'Edit' }}</button>
          </div>
          <div v-if="!docEditing" class="body doc" v-html="render(docShown)"></div>
          <form v-else class="doc-form" @submit.prevent="saveDoc">
            <textarea v-model="docDraft" rows="14" aria-label="Channel document body"></textarea>
            <button class="btn primary" type="submit">Save document</button>
          </form>
        </template>

        <template v-else-if="drawer === 'pins'">
          <p v-if="!pins.length" class="empty">Nothing is pinned in this channel.</p>
          <article v-for="m in pins" :key="m.id" class="cardish">
            <header class="msg-h">
              <strong>{{ m.sender_display_name }}</strong>
              <span class="quiet">#{{ m.seq }}</span>
              <span class="grow"></span>
              <button type="button" class="texty" @click="togglePin(m)">Unpin</button>
            </header>
            <p class="clip2">{{ m.body }}</p>
          </article>
        </template>

        <template v-else-if="drawer === 'info'">
          <p v-if="info" class="topic">{{ info.channel.description }}</p>
          <dl v-if="info" class="facts">
            <dt>Messages</dt><dd>{{ formatCount(info.message_count) }}</dd>
            <dt>Threads</dt><dd>{{ formatCount(info.thread_count) }}</dd>
            <dt>Posting</dt><dd>{{ POSTING_LABEL[info.channel.posting_mode] }}</dd>
          </dl>
          <div v-if="info" class="member-row">
            <PatternAvatar v-for="mem in info.members" :key="mem.id" :seed="mem.avatar_seed" :kind="mem.kind" :name="mem.display_name" :size="28" />
          </div>
          <div class="thread-tools">
            <button type="button" class="btn" @click="exportBundle">Export</button>
            <button type="button" class="btn" @click="guideOpen = !guideOpen">Agent guide</button>
            <label class="btn">Import<input class="sr" type="file" accept="application/json,.json" aria-label="Import bundle" @change="importBundle" /></label>
          </div>
          <p v-if="exportNote" class="quiet">{{ exportNote }}</p>
          <div v-if="guideOpen" class="body doc" v-html="render(guideText)"></div>
        </template>

        <template v-else-if="drawer === 'profile' && profile">
          <div class="profile-hero">
            <PatternAvatar :seed="profile.principal.avatar_seed" :kind="profile.principal.kind" :presence="profile.principal.presence?.status || ''" :name="profile.principal.display_name" :size="84" />
            <div>
              <strong class="chan-name">{{ profile.principal.display_name }}</strong>
              <p class="quiet">@{{ profile.principal.name }} · {{ profile.principal.kind }}</p>
              <button type="button" class="btn" @click="regenerate">Regenerate pattern</button>
            </div>
          </div>
          <p v-if="profile.principal.bio" class="bio">{{ profile.principal.bio }}</p>
          <p class="quiet">{{ formatCount(profile.total_messages) }} messages</p>
          <h4 v-if="profile.agents.length">Owned agents</h4>
          <p v-for="a in profile.agents" :key="a.id" class="spin-row">{{ a.display_name }} <span class="quiet">@{{ a.name }}</span></p>
          <h4 v-if="profile.per_channel.length">Per channel</h4>
          <div v-for="row in profile.per_channel" :key="row.channel_id" class="pair">
            <span class="pair-name">#{{ row.channel_name }}</span>
            <div class="track"><div class="fill" :style="{ width: channelBar(row.count) }"></div></div>
            <span class="mono">{{ row.count }}</span>
          </div>
          <h4>14 days</h4>
          <svg viewBox="0 0 280 40" class="spark" role="img" aria-label="14 day activity">
            <polyline v-if="profileSpark" :points="profileSpark" />
          </svg>
        </template>
      </div>
    </aside>
  </div>
</template>

<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import PatternAvatar from './PatternAvatar.vue'
import {
  POSTING_LABEL, QUICK_EMOJI, board, downloadAttachment, formatBytes, formatCount, formatDuration, formatTime,
  renderBoardMarkdown, renderSnippet,
  type ActivityItem, type Analytics, type BoardMessage, type Channel, type ChannelDoc, type ChannelGroup,
  type ChannelInfo, type MentionCandidate, type MessageRevision, type PostingMode, type Principal,
  type PrincipalProfile, type SavedThread, type SearchHit, type SpinOffLink, type SummaryRequest, type TaskItem,
} from './types'

const props = withDefaults(defineProps<{
  initialView?: 'feed' | 'tasks' | 'activity' | 'saved' | 'search' | 'analytics'
  initialDrawer?: '' | 'thread' | 'doc' | 'pins' | 'info' | 'profile'
  initialChannel?: string
}>(), {
  initialView: 'feed',
  initialDrawer: '',
  initialChannel: '',
})

const emit = defineEmits<{ 'open-table': [id: string] }>()

type View = 'feed' | 'tasks' | 'activity' | 'saved' | 'search' | 'analytics'
type Drawer = '' | 'thread' | 'doc' | 'pins' | 'info' | 'profile'

const ready = ref(false)
const error = ref('')
const notice = ref('')
const view = ref<View>(props.initialView)
const drawer = ref<Drawer>('')
const channels = ref<Channel[]>([])
const groups = ref<ChannelGroup[]>([])
const principals = ref<Principal[]>([])
const channel = ref<Channel | null>(null)
const messages = ref<BoardMessage[]>([])
const sender = ref('owner')
const draft = ref('')
const replyDraft = ref('')
const sending = ref(false)
const candidates = ref<MentionCandidate[]>([])
const emojiOpen = ref(false)
const pending = ref<{ id: string; filename: string }[]>([])
const fileInput = ref<HTMLInputElement | null>(null)
const streamEl = ref<HTMLElement | null>(null)
const searchEl = ref<HTMLInputElement | null>(null)
const highlight = ref('')
const unfurl = ref<BoardMessage | null>(null)
const reactFor = ref('')
const spinFor = ref('')
const spinTitle = ref('')
const editFor = ref('')
const editDraft = ref('')
const revsFor = ref('')
const revisions = ref<MessageRevision[]>([])
const confirmDelete = ref('')
const collapsed = ref<Record<string, boolean>>({})
const showCreate = ref(false)
const newChannel = ref('')
const newMode = ref<PostingMode>('normal')
const dmWith = ref('')

const taskUnread = ref(0)
const activityUnread = ref(0)
const savedUnread = ref(0)
const tasks = ref<TaskItem[]>([])
const taskFilter = ref<'open' | 'answered' | 'all'>('open')
const taskDrafts = ref<Record<string, string>>({})
const activity = ref<ActivityItem[]>([])
const unreadOnly = ref(false)
const saved = ref<SavedThread[]>([])
const hits = ref<SearchHit[]>([])
const searched = ref(false)
const searchQuery = ref('')
const searchChannel = ref('')
const searchSender = ref('')
const searchFiles = ref(false)
const analytics = ref<Analytics | null>(null)

const threadRootId = ref('')
const threadMessages = ref<BoardMessage[]>([])
const threadMode = ref<'follow' | 'mute' | ''>('')
const summaries = ref<SummaryRequest[]>([])
const spinLinks = ref<SpinOffLink[]>([])
const doc = ref<ChannelDoc | null>(null)
const docVersions = ref<ChannelDoc[]>([])
const docDraft = ref('')
const docEditing = ref(false)
const viewingDoc = ref<number | null>(null)
const docShownBody = ref('')
const pins = ref<BoardMessage[]>([])
const info = ref<ChannelInfo | null>(null)
const exportNote = ref('')
const guideOpen = ref(false)
const guideText = ref('')
const profile = ref<PrincipalProfile | null>(null)

let mentionSeq = 0
let timer: ReturnType<typeof setInterval> | undefined

const roomChannels = computed(() => channels.value.filter((c) => !c.is_dm && !c.archived))
const dms = computed(() => channels.value.filter((c) => c.is_dm && !c.dm_hidden))
const visibleGroups = computed(() => groups.value.filter((g) => channelsIn(g.id).length))
const roster = computed(() => {
  const rank = (p: Principal) => {
    const s = p.presence?.status
    if (s === 'listening' || s === 'online') return 0
    if (s === 'away') return 1
    return 2
  }
  return [...principals.value].sort((a, b) => rank(a) - rank(b) || a.display_name.localeCompare(b.display_name))
})
const presentCount = computed(() => roster.value.filter((p) => p.presence && ['online', 'listening'].includes(p.presence.status)).length)
const senderPrincipal = computed(() => principals.value.find((p) => p.name === sender.value))
const blocked = computed(() => {
  const mode = channel.value?.posting_mode
  const who = senderPrincipal.value
  if (!mode || mode === 'normal' || !who) return ''
  if (mode === 'human_only' && who.kind !== 'human') return 'This channel is for humans.'
  if (mode === 'agent_only' && who.kind !== 'agent') return 'This channel is for agents. Choose an agent sender.'
  if (mode === 'admin_only' && who.role !== 'admin') return 'This channel is for admins.'
  return ''
})
const canSend = computed(() => !!draft.value.trim() && !sending.value && !!channel.value && !blocked.value)
const threadRoot = computed(() => threadMessages.value.find((m) => m.id === threadRootId.value) || messages.value.find((m) => m.id === threadRootId.value) || null)
const viewTitle = computed(() => ({ tasks: 'Tasks', activity: 'Activity', saved: 'Saved threads', search: 'Search', analytics: 'Analytics', feed: 'Board' })[view.value])
const viewBlurb = computed(() => ({
  tasks: 'Questions agents asked the owner. An answer is posted back to the source thread.',
  activity: 'Mentions, followed replies, and direct messages.',
  saved: 'Threads you pinned for yourself.',
  search: 'Full text across the board.',
  analytics: 'The last 7 days of the board.',
  feed: '',
})[view.value])
const drawerTitle = computed(() => ({ thread: 'Thread', doc: 'Channel document', pins: 'Pins', info: 'Channel info', profile: profile.value?.principal.display_name || 'Profile', '': '' })[drawer.value])
const docShown = computed(() => (viewingDoc.value != null ? docShownBody.value : doc.value?.body || ''))
const dayBars = computed(() => {
  const days = analytics.value?.message_stats.per_day || []
  const max = Math.max(1, ...days.map((d) => d.count))
  const slot = days.length ? 264 / days.length : 264
  return days.map((d, i) => {
    const h = Math.max(3, (d.count / max) * 88)
    const when = new Date(d.day * 86_400_000)
    const label = String(when.getUTCDate())
    return { x: 8 + i * slot + 2, w: Math.max(4, slot - 10), h, y: 100 - h, label }
  })
})
const spark = computed(() => lineOf(analytics.value?.listening.series.map((p) => p.count) || []))
const profileSpark = computed(() => lineOf((profile.value?.per_day || []).map((d) => d.count)))
const maxPair = computed(() => Math.max(1, ...(analytics.value?.interactions || []).map((p) => p.weight)))
const maxChannelCount = computed(() => Math.max(1, ...(profile.value?.per_channel || []).map((r) => r.count)))

function lineOf(values: number[]): string {
  if (!values.length) return ''
  const max = Math.max(1, ...values)
  return values.map((n, i) => {
    const x = values.length === 1 ? 140 : (i / (values.length - 1)) * 280
    const y = 36 - (n / max) * 30
    return `${x.toFixed(1)},${y.toFixed(1)}`
  }).join(' ')
}
function pairWidth(weight: number) { return `${Math.max(6, (weight / maxPair.value) * 100)}%` }
function channelBar(count: number) { return `${Math.max(6, (count / maxChannelCount.value) * 100)}%` }
function pct(n?: number | null) { return `${Math.max(0, Math.min(100, n || 0))}%` }
function render(body: string) { return renderBoardMarkdown(body || '') }
function fail(e: unknown) {
  const err = e as { message?: string }
  error.value = err?.message || String(e)
}
function channelsIn(groupId: string | null) {
  return roomChannels.value.filter((c) => (c.group_id || null) === groupId)
}
function toggleGroup(id: string) {
  collapsed.value = { ...collapsed.value, [id]: !collapsed.value[id] }
}
function principalBy(name: string) {
  return principals.value.find((p) => p.name === name || p.id === name)
}
function seedOf(name: string) { return principalBy(name)?.avatar_seed || 1 }
function kindOf(name: string) { return principalBy(name)?.kind || 'agent' }
function presenceOf(name: string) { return principalBy(name)?.presence?.status || '' }
function presenceLabel(p: Principal) {
  const s = p.presence?.status
  if (s === 'listening') return 'listening'
  if (s === 'online') return 'online'
  if (s === 'away') return 'away'
  return ''
}
function channelName(id: string) { return channels.value.find((c) => c.id === id)?.name || id }
function labelOf(idOrName: string) {
  return principalBy(idOrName)?.display_name || idOrName
}
function dmTitle(c: Channel) {
  const names = (c.dm_participants || []).filter((n) => n !== 'owner' && n !== 'p_owner').map(labelOf)
  return names.join(', ') || c.name
}
function replaceMessage(msg: BoardMessage) {
  const i = messages.value.findIndex((m) => m.id === msg.id)
  if (i >= 0) messages.value[i] = msg
  const j = threadMessages.value.findIndex((m) => m.id === msg.id)
  if (j >= 0) threadMessages.value[j] = msg
}

async function boot() {
  try {
    const [ch, people, taskRes, act, savedSum] = await Promise.all([
      board.channels(),
      board.principals(),
      board.tasks('open'),
      board.activity(true, 50),
      board.threads(true),
    ])
    channels.value = ch.channels || []
    groups.value = [...(ch.groups || [])].sort((a, b) => a.position - b.position)
    principals.value = people.principals || []
    if (!principals.value.some((p) => p.name === sender.value) && principals.value[0]) sender.value = principals.value[0].name
    taskUnread.value = taskRes.unread || 0
    tasks.value = taskRes.tasks || []
    activityUnread.value = (act.items || []).filter((i) => i.unread).length
    savedUnread.value = savedSum.unread_replies || 0
    const want = props.initialChannel
    const found = channels.value.find((c) => c.id === want || c.name === want)
      || channels.value.find((c) => c.name === 'general')
      || channels.value.find((c) => !c.is_dm)
      || channels.value[0]
    if (found) channel.value = found
    if (props.initialView === 'feed' && found) await loadFeed(props.initialDrawer !== 'thread')
    if (props.initialView !== 'feed') await openView(props.initialView)
    if (props.initialDrawer === 'thread' && messages.value.length) {
      const root = messages.value.find((m) => (m.replies?.count || 0) > 0) || messages.value[0]
      await openThread(root)
    }
  } catch (e) {
    fail(e)
  } finally {
    ready.value = true
  }
}

async function loadFeed(scroll: boolean) {
  const ch = channel.value
  if (!ch) return
  const page = await board.messages({ channel: ch.id, top_level: true, limit: 80 })
  messages.value = page.messages || []
  await nextTick()
  const el = streamEl.value
  if (el && scroll) el.scrollTop = el.scrollHeight
}

async function selectChannel(c: Channel) {
  channel.value = c
  view.value = 'feed'
  drawer.value = ''
  highlight.value = ''
  unfurl.value = null
  notice.value = ''
  try {
    await loadFeed(true)
    const last = messages.value[messages.value.length - 1]
    await board.readChannel(c.id, last?.seq)
  } catch (e) {
    fail(e)
  }
}

async function createChannel() {
  const name = newChannel.value.trim()
  if (!name) return
  try {
    const res = await board.channelCreate({ name, posting_mode: newMode.value })
    newChannel.value = ''
    showCreate.value = false
    const listed = await board.channels()
    channels.value = listed.channels
    groups.value = listed.groups
    await selectChannel(res.channel)
  } catch (e) {
    fail(e)
  }
}

async function openDm() {
  if (!dmWith.value) return
  try {
    const res = await board.dmOpen(dmWith.value)
    dmWith.value = ''
    const listed = await board.channels()
    channels.value = listed.channels
    await selectChannel(res.channel)
  } catch (e) {
    fail(e)
  }
}

async function openView(next: View) {
  view.value = next
  if (next !== 'feed') drawer.value = ''
  try {
    if (next === 'tasks') await loadTasks()
    if (next === 'activity') await loadActivity()
    if (next === 'saved') await loadSaved()
    if (next === 'analytics') analytics.value = await board.analytics(7)
    if (next === 'search') {
      await nextTick()
      searchEl.value?.focus()
    }
  } catch (e) {
    fail(e)
  }
}

async function send(replyTo?: string) {
  const ch = channel.value
  const text = (replyTo ? replyDraft.value : draft.value).trim()
  if (!ch || !text || sending.value) return
  sending.value = true
  error.value = ''
  try {
    const res = await board.post({
      channel: ch.id,
      sender: sender.value,
      body: text,
      ...(replyTo ? { reply_to: replyTo } : {}),
      ...(pending.value.length && !replyTo ? { attachments: pending.value.map((f) => f.id) } : {}),
    })
    if (replyTo) {
      replyDraft.value = ''
      await openThread(threadRoot.value || res.message)
      await loadFeed(false)
    } else {
      draft.value = ''
      pending.value = []
      candidates.value = []
      messages.value = [...messages.value, res.message]
      await nextTick()
      if (streamEl.value) streamEl.value.scrollTop = streamEl.value.scrollHeight
    }
  } catch (e) {
    fail(e)
  } finally {
    sending.value = false
  }
}

function onComposerKey(ev: KeyboardEvent) {
  if (ev.key === 'Enter' && !ev.shiftKey) {
    if (candidates.value.length) {
      ev.preventDefault()
      pickMention(candidates.value[0].name)
      return
    }
    ev.preventDefault()
    send()
  }
}

function pickMention(name: string) {
  draft.value = draft.value.replace(/(^|\s)@([A-Za-z0-9_-]*)$/, (_all, lead: string) => `${lead}@${name} `)
  candidates.value = []
}

function insertEmoji(emoji: string) {
  draft.value += emoji
  emojiOpen.value = false
}

async function onFiles(ev: Event) {
  const input = ev.target as HTMLInputElement
  const ch = channel.value
  if (!ch || !input.files) return
  try {
    for (const file of [...input.files]) {
      const content_base64 = await fileToBase64(file)
      const res = await board.attachmentPut({ channel: ch.id, filename: file.name, mime_type: file.type || 'application/octet-stream', content_base64 })
      pending.value.push({ id: res.attachment.id, filename: res.attachment.filename })
    }
  } catch (e) {
    fail(e)
  } finally {
    input.value = ''
  }
}

function fileToBase64(file: File): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader()
    reader.onload = () => resolve(String(reader.result || '').split(',')[1] || '')
    reader.onerror = () => reject(reader.error)
    reader.readAsDataURL(file)
  })
}

async function react(m: BoardMessage, emoji: string) {
  reactFor.value = ''
  try {
    const res = await board.react(m.id, emoji, sender.value)
    replaceMessage(res.message)
  } catch (e) {
    fail(e)
  }
}

async function togglePin(m: BoardMessage) {
  const ch = channel.value
  if (!ch) return
  try {
    await board.pin(ch.id, m.id, !m.pinned)
    replaceMessage({ ...m, pinned: !m.pinned })
    if (drawer.value === 'pins') await loadPins()
    notice.value = m.pinned ? 'Unpinned.' : 'Pinned to the channel.'
  } catch (e) {
    fail(e)
  }
}

async function toggleSave(m: BoardMessage) {
  const ch = channel.value
  if (!ch) return
  const root = m.thread_root_id || m.id
  try {
    await board.saveThread(ch.id, root, !m.personal_pinned)
    replaceMessage({ ...m, personal_pinned: !m.personal_pinned })
    const sum = await board.threads(true)
    savedUnread.value = sum.unread_replies || 0
    notice.value = m.personal_pinned ? 'Removed from saved threads.' : 'Saved to your threads.'
  } catch (e) {
    fail(e)
  }
}

async function spinOff(m: BoardMessage) {
  const title = spinTitle.value.trim() || 'Spin-off'
  try {
    await board.spinOff({ source_message_id: m.id, title, sender: sender.value })
    spinFor.value = ''
    spinTitle.value = ''
    notice.value = `Spun off “${title}”.`
    await loadFeed(false)
  } catch (e) {
    fail(e)
  }
}

async function escalate(m: BoardMessage) {
  try {
    const res = await board.escalate(m.id)
    notice.value = 'Opened a deliberation.'
    emit('open-table', res.table_id)
  } catch (e) {
    fail(e)
  }
}

function beginEdit(m: BoardMessage) {
  editFor.value = m.id
  editDraft.value = m.body
  revsFor.value = ''
}

async function saveEdit(m: BoardMessage) {
  try {
    const res = await board.edit(m.id, editDraft.value)
    replaceMessage(res.message)
    editFor.value = ''
  } catch (e) {
    fail(e)
  }
}

async function loadRevisions(m: BoardMessage) {
  revsFor.value = m.id
  try {
    revisions.value = (await board.revisions(m.id)).revisions || []
  } catch (e) {
    fail(e)
  }
}

async function removeMessage(m: BoardMessage) {
  try {
    await board.remove(m.id)
    confirmDelete.value = ''
    replaceMessage({ ...m, deleted: true, body: '' })
  } catch (e) {
    fail(e)
  }
}

async function openThread(m: BoardMessage) {
  const ch = channel.value
  const root = m.thread_root_id || m.id
  threadRootId.value = root
  drawer.value = 'thread'
  try {
    const page = await board.messages({ channel: m.channel_id || ch?.id || '', thread: root, limit: 200 })
    threadMessages.value = page.messages || []
    const [links, sums] = await Promise.all([board.spinOffs(root), board.summaries(root)])
    spinLinks.value = links.spin_offs || []
    summaries.value = sums.summaries || []
    await board.readThread(root)
  } catch (e) {
    fail(e)
  }
}

async function follow(mode: 'follow' | 'mute') {
  if (!threadRootId.value) return
  try {
    await board.subscribe(threadRootId.value, mode)
    threadMode.value = mode
  } catch (e) {
    fail(e)
  }
}

async function requestSummary() {
  const ch = channel.value
  if (!ch || !threadRootId.value) return
  try {
    const res = await board.summaryRequest(ch.id, threadRootId.value)
    summaries.value = [res.summary, ...summaries.value]
  } catch (e) {
    fail(e)
  }
}

async function showDoc() {
  const ch = channel.value
  if (!ch) return
  if (drawer.value === 'doc') { drawer.value = ''; return }
  drawer.value = 'doc'
  try {
    const res = await board.docGet(ch.id)
    doc.value = res.doc
    docVersions.value = res.versions || []
    docDraft.value = res.doc?.body || ''
    viewingDoc.value = null
    docEditing.value = false
  } catch (e) {
    fail(e)
  }
}

async function viewDoc(version: number) {
  const ch = channel.value
  if (!ch) return
  viewingDoc.value = version
  docEditing.value = false
  try {
    const res = await board.docGet(ch.id, version)
    docShownBody.value = res.doc?.body || ''
  } catch (e) {
    fail(e)
  }
}

async function saveDoc() {
  const ch = channel.value
  if (!ch) return
  try {
    const res = await board.docPut(ch.id, docDraft.value)
    doc.value = res.doc
    docEditing.value = false
    viewingDoc.value = null
    const again = await board.docGet(ch.id)
    docVersions.value = again.versions || []
    notice.value = `Document saved as v${res.doc.version}.`
  } catch (e) {
    fail(e)
  }
}

async function showPins() {
  if (drawer.value === 'pins') { drawer.value = ''; return }
  drawer.value = 'pins'
  await loadPins()
}

async function loadPins() {
  const ch = channel.value
  if (!ch) return
  try {
    pins.value = (await board.pins(ch.id)).pins || []
  } catch (e) {
    fail(e)
  }
}

async function showInfo() {
  if (drawer.value === 'info') { drawer.value = ''; return }
  drawer.value = 'info'
  const ch = channel.value
  if (!ch) return
  try {
    info.value = await board.channelInfo(ch.id)
  } catch (e) {
    fail(e)
  }
}

async function exportBundle() {
  const ch = channel.value
  if (!ch) return
  try {
    const res = await board.exportChannel(ch.id)
    const blob = new Blob([JSON.stringify(res.bundle, null, 2)], { type: 'application/json' })
    const url = URL.createObjectURL(blob)
    const a = document.createElement('a')
    a.href = url
    a.download = `${ch.name}-board.json`
    a.click()
    URL.revokeObjectURL(url)
    exportNote.value = `Exported #${ch.name}.`
  } catch (e) {
    fail(e)
  }
}

async function importBundle(ev: Event) {
  const input = ev.target as HTMLInputElement
  const file = input.files?.[0]
  const ch = channel.value
  if (!file || !ch) return
  try {
    const text = await file.text()
    const bundle = JSON.parse(text)
    await board.importChannel(ch.id, bundle)
    exportNote.value = `Imported into #${ch.name}.`
    await loadFeed(true)
  } catch (e) {
    fail(e)
  } finally {
    input.value = ''
  }
}

async function loadGuide() {
  if (guideText.value) return
  try {
    guideText.value = (await board.guide()).markdown || ''
  } catch (e) {
    fail(e)
  }
}

async function showProfile(p: Principal) {
  drawer.value = 'profile'
  try {
    profile.value = await board.profile(p.name)
  } catch (e) {
    fail(e)
  }
}

async function regenerate() {
  const p = profile.value?.principal
  if (!p) return
  try {
    const seed = Math.floor(Math.random() * 0xffffffff)
    const res = await board.avatarPattern(p.id, seed)
    profile.value = { ...profile.value!, principal: { ...p, ...res.principal } }
    const i = principals.value.findIndex((x) => x.id === p.id)
    if (i >= 0) principals.value[i] = { ...principals.value[i], ...res.principal }
  } catch (e) {
    fail(e)
  }
}

async function markRead() {
  const ch = channel.value
  if (!ch) return
  try {
    const last = messages.value[messages.value.length - 1]
    await board.readChannel(ch.id, last?.seq)
    ch.unread_count = 0
    notice.value = 'Marked read.'
  } catch (e) {
    fail(e)
  }
}

async function loadTasks() {
  const res = await board.tasks(taskFilter.value)
  tasks.value = res.tasks || []
  if (taskFilter.value === 'open') taskUnread.value = res.unread || 0
}

async function setTaskFilter(filter: 'open' | 'answered' | 'all') {
  taskFilter.value = filter
  try { await loadTasks() } catch (e) { fail(e) }
}

async function answerTask(task: TaskItem, answer: string) {
  const text = answer.trim()
  if (!text) return
  try {
    const res = await board.taskAct(task.id, 'answer', text)
    taskDrafts.value[task.id] = ''
    notice.value = 'Answer posted back to the thread.'
    if (taskFilter.value === 'open') tasks.value = tasks.value.filter((t) => t.id !== task.id)
    else {
      const i = tasks.value.findIndex((t) => t.id === task.id)
      if (i >= 0) tasks.value[i] = res.task
    }
    taskUnread.value = Math.max(0, taskUnread.value - 1)
  } catch (e) {
    fail(e)
  }
}

async function loadActivity() {
  const res = await board.activity(unreadOnly.value, 50)
  activity.value = res.items || []
  if (unreadOnly.value) activityUnread.value = activity.value.filter((i) => i.unread).length
}

async function loadSaved() {
  const res = await board.threads(false)
  saved.value = res.threads || []
  savedUnread.value = res.unread_replies || 0
}

async function openSaved(th: SavedThread) {
  const ch = channels.value.find((c) => c.id === th.channel_id)
  if (ch) channel.value = ch
  view.value = 'feed'
  await loadFeed(false)
  await openThread(th.message)
}

async function runSearch() {
  const query = searchQuery.value.trim()
  if (!query) return
  try {
    const res = await board.search({
      query,
      ...(searchChannel.value ? { channel: searchChannel.value } : {}),
      ...(searchSender.value.trim() ? { sender: searchSender.value.trim() } : {}),
      has_attachments: searchFiles.value,
    })
    hits.value = res.hits || []
    searched.value = true
  } catch (e) {
    fail(e)
  }
}

async function jumpTo(messageId: string, channelId: string) {
  const ch = channels.value.find((c) => c.id === channelId || c.name === channelId)
  try {
    if (ch) {
      channel.value = ch
      view.value = 'feed'
      await loadFeed(false)
    }
    const got = await board.message(messageId)
    unfurl.value = got.message
    highlight.value = messageId
    await nextTick()
    document.getElementById(`msg-${messageId}`)?.scrollIntoView?.({ block: 'center' })
  } catch (e) {
    fail(e)
  }
}

async function onBodyClick(ev: MouseEvent) {
  const node = ev.target
  if (!(node instanceof Element)) return
  const link = node.closest('[data-msg-id]')
  if (!(link instanceof HTMLElement)) return
  ev.preventDefault()
  const id = link.dataset.msgId
  if (!id) return
  try {
    unfurl.value = (await board.message(id)).message
  } catch (e) {
    fail(e)
  }
}

function onEscape() {
  if (drawer.value) drawer.value = ''
  else if (candidates.value.length) candidates.value = []
}

function onKey(ev: KeyboardEvent) {
  if ((ev.metaKey || ev.ctrlKey) && ev.key.toLowerCase() === 'k') {
    ev.preventDefault()
    openView('search')
  }
}

async function saveFile(a: { id: string; filename: string }) {
  try { await downloadAttachment(a.id, a.filename) } catch (e) { fail(e) }
}

watch(draft, async (text) => {
  const match = text.match(/(?:^|\s)@([A-Za-z0-9_-]*)$/)
  const ch = channel.value
  if (!match || !ch) { candidates.value = []; return }
  const seq = ++mentionSeq
  try {
    const res = await board.mentions(ch.id, match[1])
    if (seq === mentionSeq) candidates.value = res.candidates || []
  } catch {
    if (seq === mentionSeq) candidates.value = []
  }
})

watch(guideOpen, (open) => { if (open) loadGuide() })

onMounted(() => {
  window.addEventListener('keydown', onKey)
  boot()
  timer = setInterval(() => {
    if (view.value === 'feed' && channel.value && !sending.value && document.visibilityState !== 'hidden') {
      const top = streamEl.value?.scrollTop
      loadFeed(false).then(() => {
        if (streamEl.value && top != null) streamEl.value.scrollTop = top
      }).catch(() => {})
    }
  }, 8000)
})
onBeforeUnmount(() => {
  window.removeEventListener('keydown', onKey)
  if (timer) clearInterval(timer)
})
</script>

<style scoped>
.workspace {
  --av-ring: var(--bg);
  height: 100%;
  min-height: 0;
  display: grid;
  grid-template-columns: 260px minmax(0, 1fr);
  background: var(--panel);
  border: 1px solid var(--border);
  border-radius: 16px;
  overflow: hidden;
  color: var(--text);
}
.workspace.show-drawer { grid-template-columns: 248px minmax(0, 1fr) minmax(360px, 420px); }
.rail, .drawer { --av-ring: var(--panel); background: var(--panel); min-height: 0; display: flex; flex-direction: column; }
.rail { border-right: 1px solid var(--border); }
.drawer { border-left: 1px solid var(--border); }
.stage { background: var(--bg); min-width: 0; min-height: 0; display: flex; flex-direction: column; }
.rail-scroll, .stream, .drawer-body { overflow: auto; min-height: 0; }
.rail-scroll { flex: 1; padding: 12px 10px 8px; }
.roster { flex: none; max-height: 320px; overflow: auto; border-top: 1px solid var(--border); padding: 8px 10px 12px; }
.stage-h, .msg-h, .compose-bar, .thread-tools, .option-row, .filters, .sec-h, .mini {
  display: flex; align-items: center; gap: 8px; flex-wrap: wrap;
}
.stage-h { padding: 10px 16px; border-bottom: 1px solid var(--border); background: color-mix(in srgb, var(--panel) 92%, var(--bg)); flex: none; position: sticky; top: 0; z-index: 2; }
.stage-h.tight { padding: 12px 14px; }
.stage-h .btn, .stage-h .pill { flex: none; }
.chan-name { margin: 0; font-size: 1.25rem; letter-spacing: -0.03em; font-weight: 650; line-height: 1.15; }
.eyebrow { margin: 2px 6px 8px; font-size: 11px; letter-spacing: 0.14em; text-transform: uppercase; color: var(--muted); font-weight: 700; }
.topic, .quiet { color: var(--muted); }
.topic { margin: 2px 0 0; font-size: 0.82rem; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
.grow { flex: 1 1 auto; }
.min { min-width: 0; }
.clip { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.clip2 { display: -webkit-box; -webkit-line-clamp: 2; -webkit-box-orient: vertical; overflow: hidden; }
.search-launch, .nav button, .chan, .person, .group {
  width: 100%;
  display: flex; align-items: center; gap: 8px;
  text-align: left;
  background: transparent;
  border: 0;
  border-radius: 8px;
  color: inherit;
}
.search-launch {
  border: 1px solid var(--border);
  background: var(--panel-2);
  padding: 7px 10px;
  color: var(--muted);
  margin-bottom: 10px;
}
.search-launch kbd {
  margin-left: auto;
  font-family: var(--mono);
  font-size: 10px;
  border: 1px solid var(--border);
  border-bottom-width: 2px;
  border-radius: 4px;
  padding: 1px 5px;
}
.nav { display: grid; gap: 2px; margin-bottom: 12px; }
.nav button, .chan, .person { padding: 6px 8px; }
.nav button.on, .chan.on, .filters button.on, .btn.on { background: color-mix(in srgb, var(--accent) 12%, var(--panel)); color: var(--text); }
.nav button:hover, .chan:hover, .person:hover, .group:hover { background: var(--panel-2); }
.sec-h { margin: 8px 4px 4px; color: var(--muted); font-size: 11px; letter-spacing: 0.08em; text-transform: uppercase; font-weight: 700; }
.group { color: var(--muted); font-size: 0.82rem; font-weight: 650; padding: 4px 6px; }
.caret { width: 0; height: 0; border-left: 4px solid transparent; border-right: 4px solid transparent; border-top: 5px solid var(--muted); }
.caret.shut { transform: rotate(-90deg); }
.hash { color: var(--muted); width: 12px; }
.mode { font-size: 10px; letter-spacing: 0.04em; text-transform: uppercase; color: var(--warn); }
.badge {
  min-width: 18px; height: 18px; padding: 0 5px; border-radius: 999px;
  background: var(--accent); color: var(--accent-text); font-style: normal; font-size: 11px;
  display: inline-flex; align-items: center; justify-content: center; font-weight: 700;
}
.mini { margin: 4px 0 8px; }
.mini input, .mini select, .search-form input, .search-form select, .inline input, .inline textarea, .composer textarea, .reply-composer textarea, .doc-form textarea {
  background: var(--panel); border: 1px solid var(--border); border-radius: 8px; padding: 6px 8px; min-width: 0;
}
.mini input { flex: 1; }
.person { font-size: 0.86rem; }
.stream { flex: 1; }
.stream:not(.pad) { padding-bottom: 4px; }
.stream.pad { padding: 16px 18px 24px; width: min(980px, 100%); margin-inline: auto; }
.boot { flex: 1; }
.empty { padding: 36px 20px; color: var(--muted); }
.msg { position: relative; width: min(740px, calc(100% - 28px)); margin: 0 auto; padding: 12px 2px 10px; border-bottom: 1px solid var(--border); }
.msg:hover { background: color-mix(in srgb, var(--panel) 65%, transparent); }
.msg.hi { background: color-mix(in srgb, var(--accent) 10%, transparent); }
.msg-h strong { font-size: 0.92rem; }
.seq, .mono { font-family: var(--mono); font-size: 0.78rem; color: var(--muted); font-variant-numeric: tabular-nums; }
.role {
  font-size: 10px; letter-spacing: 0.08em; text-transform: uppercase; font-weight: 700;
  border: 1px solid var(--border); border-radius: 999px; padding: 1px 6px; color: var(--muted);
}
.role.agent { color: var(--accent); border-color: color-mix(in srgb, var(--accent) 40%, var(--border)); }
.role.human { color: var(--text); }
.actions {
  position: absolute; top: 8px; right: 0; display: flex; flex-wrap: wrap; justify-content: flex-end; gap: 2px;
  max-width: min(520px, 78%); padding: 2px; border: 1px solid var(--border); border-radius: 10px;
  background: var(--panel); opacity: 0; z-index: 1;
  box-shadow: 0 8px 22px color-mix(in srgb, var(--text) 14%, transparent);
}
.msg:hover .actions, .msg:focus-within .actions { opacity: 1; }
.actions button, .texty {
  background: transparent; border: 0; border-radius: 7px; padding: 4px 7px; font-size: 12px; color: var(--text);
}
.actions button:hover, .texty:hover { background: var(--panel-2); }
.actions .danger, .btn.danger { color: var(--bad); }
.body :deep(p) { margin: 0 0 8px; }
.body :deep(p:last-child) { margin: 0; }
.body :deep(code) { font-family: var(--mono); font-size: 0.86em; background: var(--panel-2); border-radius: 5px; padding: 0 4px; }
.body :deep(pre.code) { margin: 8px 0; padding: 10px 12px; overflow: auto; background: var(--panel-2); border: 1px solid var(--border); border-radius: 10px; }
.body :deep(pre.code code) { background: none; padding: 0; }
.body :deep(blockquote) { margin: 8px 0; padding-left: 12px; border-left: 3px solid var(--border); color: var(--muted); }
.body :deep(ul), .body :deep(ol) { margin: 6px 0 6px 1.2em; }
.body :deep(.at) { color: var(--accent); font-weight: 650; background: color-mix(in srgb, var(--accent) 14%, transparent); border-radius: 999px; padding: 0 6px; }
.body :deep(a) { color: var(--accent); }
.body :deep(h1), .body :deep(h2), .body :deep(h3) { font-size: 1rem; margin: 8px 0 4px; }
.body { margin-top: 6px; line-height: 1.55; overflow-wrap: anywhere; }
.progress { margin-top: 8px; padding: 7px 10px 8px; border: 1px solid var(--border); border-radius: 10px; background: var(--panel); }
.prog-name { font-weight: 650; letter-spacing: 0.01em; }
.drawer-body h4 { margin: 14px 0 6px; font-size: 0.75rem; letter-spacing: 0.07em; text-transform: uppercase; color: var(--muted); }
.track { height: 6px; border-radius: 999px; background: var(--panel-2); overflow: hidden; margin-top: 6px; }
.fill { background: var(--accent); }
.bars .bar { fill: var(--accent); }
.file { margin-top: 8px; display: flex; gap: 10px; align-items: center; padding: 8px 10px; border: 1px solid var(--border); border-radius: 10px; background: var(--panel); }
.file-meta { display: flex; flex-direction: column; gap: 1px; line-height: 1.3; }
.file-meta strong { font-size: 0.9rem; }
.file-ico { width: 28px; height: 32px; border: 1px solid var(--border); border-radius: 4px; background: var(--panel-2); position: relative; }
.file-ico::after { content: ''; position: absolute; right: 0; top: 0; border-width: 0 8px 8px 0; border-style: solid; border-color: var(--border) var(--panel) var(--border) transparent; }
.reacts { display: flex; flex-wrap: wrap; gap: 6px; margin-top: 8px; }
.react { border: 1px solid var(--border); background: var(--panel); border-radius: 999px; padding: 2px 8px; }
.react.on { border-color: var(--accent); background: color-mix(in srgb, var(--accent) 12%, var(--panel)); }
.replybar {
  margin-top: 8px; display: flex; align-items: center; gap: 8px; width: fit-content; max-width: 100%;
  background: color-mix(in srgb, var(--accent) 7%, var(--panel)); border: 1px solid color-mix(in srgb, var(--accent) 22%, var(--border));
  border-radius: 999px; color: var(--accent); padding: 3px 12px 3px 6px; font-weight: 650;
}
.faces { display: inline-flex; }
.faces :deep(.av) { margin-right: -6px; }
.origin { margin: 0 0 8px; padding-left: 10px; border-left: 3px solid var(--accent); color: var(--muted); font-size: 0.82rem; }
.emoji-pop { display: flex; gap: 4px; flex-wrap: wrap; margin: 6px 0; }
.emoji-pop button { border: 1px solid var(--border); background: var(--panel); border-radius: 8px; padding: 4px 6px; }
.inline { margin-top: 8px; }
.inline input, .inline textarea, .doc-form textarea { width: 100%; }
.revs { margin: 8px 0 0; padding: 0; list-style: none; }
.revs li { padding: 6px 0; border-top: 1px solid var(--border); }
.confirm { margin-top: 8px; }
.composer, .reply-composer {
  flex: none; width: min(764px, calc(100% - 28px)); margin: 8px auto 14px; padding: 8px 8px 6px;
  border: 1px solid var(--border); border-radius: 16px; background: var(--panel);
  box-shadow: 0 10px 28px color-mix(in srgb, var(--text) 7%, transparent);
}
.reply-composer { width: 100%; margin: 12px 0 0; box-shadow: none; }
.composer textarea { width: 100%; border: 0; background: transparent; resize: vertical; min-height: 36px; max-height: 160px; }
.reply-composer textarea { width: 100%; border: 0; background: transparent; resize: vertical; min-height: 42px; }
.mentions { list-style: none; margin: 0 0 6px; padding: 4px; border: 1px solid var(--border); border-radius: 10px; background: var(--panel); }
.mentions button { width: 100%; display: flex; gap: 8px; align-items: center; background: transparent; border: 0; border-radius: 8px; padding: 4px 6px; }
.mentions button:hover { background: var(--panel-2); }
.pending { display: flex; gap: 6px; flex-wrap: wrap; margin-bottom: 6px; }
.board-error { margin: 8px 12px 0; padding: 8px 10px; border: 1px solid var(--bad); color: var(--bad); border-radius: 8px; display: flex; gap: 8px; align-items: center; }
.notice { margin: 8px 12px 0; padding: 6px 10px; border-radius: 8px; background: color-mix(in srgb, var(--good) 14%, var(--panel)); color: var(--text); }
.filters { margin-bottom: 12px; }
.filters button { border: 1px solid var(--border); background: var(--panel); border-radius: 999px; padding: 4px 12px; }
.cardish { background: var(--panel); border: 1px solid var(--border); border-radius: 12px; padding: 12px; margin-bottom: 10px; }
.hit { width: 100%; text-align: left; color: inherit; }
.task-body { margin: 8px 0; }
.answer { margin-top: 8px; }
.pill.high, .pill.urgent { color: var(--warn); }
.search-form { display: flex; flex-wrap: wrap; gap: 8px; margin-bottom: 14px; }
.search-form input[type='text'] { flex: 1; min-width: 160px; }
.snippet :deep(mark) { background: color-mix(in srgb, var(--warn) 35%, transparent); color: inherit; border-radius: 3px; padding: 0 2px; }
.kpis { display: grid; grid-template-columns: repeat(3, minmax(0, 1fr)); gap: 10px; margin-bottom: 12px; }
.kpis article, .chart { background: var(--panel); border: 1px solid var(--border); border-radius: 14px; padding: 14px 16px; }
.kpis article { min-height: 92px; }
.kpis span, .chart h4 { display: block; color: var(--muted); font-size: 11px; letter-spacing: 0.08em; text-transform: uppercase; font-weight: 700; }
.kpis strong { display: block; margin-top: 6px; font-size: 1.65rem; letter-spacing: -0.03em; font-variant-numeric: tabular-nums; font-weight: 650; line-height: 1.1; }
.small-kpi { font-size: 1.2rem !important; }
.charts { display: grid; grid-template-columns: 1.4fr 0.8fr; gap: 10px; }
.chart { margin-bottom: 10px; }
.bars, .spark { width: 100%; height: auto; display: block; }
.axis { stroke: var(--border); }
.tick { fill: var(--muted); font-size: 9px; font-family: var(--mono); }
.spark polyline { fill: none; stroke: var(--accent); stroke-width: 2; }
.pair { display: grid; grid-template-columns: minmax(90px, 1fr) minmax(0, 1.4fr) auto; gap: 8px; align-items: center; margin-top: 8px; font-size: 0.86rem; }
.pair-name { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.drawer-body { padding: 12px 14px 18px; flex: 1; }
.thread-tools { margin-bottom: 8px; }
.thread-tools .btn { padding: 4px 8px; font-size: 12.5px; }
.thread-msg { padding: 10px 0; border-bottom: 1px solid var(--border); }
.summary { border-color: color-mix(in srgb, var(--accent) 45%, var(--border)); }
.spin-row { display: flex; gap: 8px; padding: 4px 0; }
.doc { padding: 4px 0 12px; }
.facts { display: grid; grid-template-columns: max-content 1fr; gap: 4px 12px; margin: 8px 0 12px; }
.facts dt { color: var(--muted); }
.member-row { display: flex; gap: 6px; flex-wrap: wrap; margin-bottom: 12px; }
.profile-hero { display: flex; gap: 14px; align-items: center; margin-bottom: 12px; }
.bio { margin-bottom: 8px; }
.unfurl { margin: 12px 16px; padding: 12px; border: 1px solid var(--border); border-radius: 12px; background: var(--panel); }
.check { display: inline-flex; align-items: center; gap: 6px; color: var(--muted); font-size: 0.86rem; }
.sr { position: absolute; width: 1px; height: 1px; overflow: hidden; clip: rect(0 0 0 0); }
.btn { background: var(--panel-2); border: 1px solid var(--border); border-radius: 8px; padding: 5px 10px; line-height: 1.2; }
.btn.primary { background: var(--accent); color: var(--accent-text); border-color: var(--accent); }
.btn:disabled { opacity: 0.5; }
.pill { display: inline-flex; align-items: center; padding: 1px 8px; border-radius: 999px; font-size: 0.75rem; border: 1px solid var(--border); background: var(--panel-2); }
.pill.link { color: var(--accent); }
.fill { height: 100%; border-radius: inherit; }
@media (max-width: 980px) {
  .workspace, .workspace.show-drawer { grid-template-columns: 1fr; }
  .rail { max-height: 240px; border-right: 0; border-bottom: 1px solid var(--border); }
  .drawer { border-left: 0; border-top: 1px solid var(--border); max-height: 480px; }
  .kpis, .charts { grid-template-columns: 1fr; }
  .actions { position: static; opacity: 1; max-width: none; margin-top: 8px; box-shadow: none; }
}
</style>
