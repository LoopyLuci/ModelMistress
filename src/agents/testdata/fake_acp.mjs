// A stand-in for `hermes acp` and `opencode acp` in the tests of src/agents/tests.rs: Agent Client Protocol v1 over
// stdio, one JSON line per message. The prompt's words pick what it does:
//   (plain)  streams "Echo: <prompt> [<model>] [effort <effort>]" and ends the turn
//   ask      asks permission to edit a file, then says allowed or refused
//   tool     reports a tool call before it answers
//   slow     streams one chunk and then waits until it is cancelled
//   crash    exits in the middle of the turn
//   stream   sends 200 small chunks of text, as a model does, then ends the turn
//   (env FAKE_ACP_HANG=1) never answers initialize, as an agent that is still installing itself does
// Its options: a model (fake/alpha, fake/beta) and reasoning_effort (default, none, low), as Hermes names them.
// It is not part of the product: it exists so the driver can be tested without a model or a network.
import readline from 'node:readline';

const out = (m) => process.stdout.write(JSON.stringify(m) + '\n');
const models = ['fake/alpha', 'fake/beta'];
const efforts = ['default', 'none', 'low'];
let current = 'fake/alpha';
let effort = 'default';
let cancelled = false;
let nextId = 1000;
const waiting = new Map();

const configOptions = () => [
  {
    id: 'model',
    name: 'Model',
    category: 'model',
    type: 'select',
    currentValue: current,
    options: models.map((m) => ({ value: m, name: m })),
  },
  {
    id: 'reasoning_effort',
    name: 'Reasoning',
    category: 'thought_level',
    type: 'select',
    currentValue: effort,
    options: efforts.map((e) => ({ value: e, name: e })),
  },
];

function ask(method, params) {
  const id = nextId++;
  out({ jsonrpc: '2.0', id, method, params });
  return new Promise((resolve) => waiting.set(id, resolve));
}

async function turn(id, params) {
  const sessionId = params.sessionId;
  const text = params.prompt.map((b) => b.text).join('');
  const chunk = (t) =>
    out({
      jsonrpc: '2.0',
      method: 'session/update',
      params: { sessionId, update: { sessionUpdate: 'agent_message_chunk', content: { type: 'text', text: t } } },
    });
  if (text.includes('crash')) {
    chunk('starting');
    process.exit(3);
  }
  if (text.includes('stream')) {
    for (let i = 0; i < 200; i++) chunk('ab');
    out({ jsonrpc: '2.0', id, result: { stopReason: 'end_turn' } });
    return;
  }
  if (text.includes('slow')) {
    chunk('working');
    while (!cancelled) await new Promise((r) => setTimeout(r, 25));
    out({ jsonrpc: '2.0', id, result: { stopReason: 'cancelled' } });
    return;
  }
  if (text.includes('tool')) {
    out({
      jsonrpc: '2.0',
      method: 'session/update',
      params: { sessionId, update: { sessionUpdate: 'tool_call', toolCallId: 't0', title: 'Run: echo hi', kind: 'execute', status: 'pending' } },
    });
  }
  if (text.includes('ask')) {
    const reply = await ask('session/request_permission', {
      sessionId,
      toolCall: { toolCallId: 't1', title: 'Write notes.txt', kind: 'edit', status: 'pending' },
      options: [
        { optionId: 'allow_once', name: 'Allow', kind: 'allow_once' },
        { optionId: 'reject_once', name: 'Refuse', kind: 'reject_once' },
      ],
    });
    const picked = reply && reply.outcome && reply.outcome.outcome === 'selected' ? reply.outcome.optionId : null;
    chunk(picked === 'allow_once' ? 'allowed' : 'refused');
  } else {
    chunk(`Echo: ${text} [${current}] [effort ${effort}]`);
  }
  out({ jsonrpc: '2.0', id, result: { stopReason: 'end_turn' } });
}

out({ jsonrpc: '2.0', method: 'session/update', params: { sessionId: 'log', update: { sessionUpdate: 'fake_ready' } } });
process.stdout.write('fake agent ready (this line is not JSON)\n');

const rl = readline.createInterface({ input: process.stdin });
rl.on('line', (line) => {
  if (!line.trim()) return;
  const msg = JSON.parse(line);
  if (msg.method === undefined) {
    const resolve = waiting.get(msg.id);
    if (resolve) {
      waiting.delete(msg.id);
      resolve(msg.result || {});
    }
    return;
  }
  switch (msg.method) {
    case 'initialize':
      if (process.env.FAKE_ACP_HANG) break;
      out({
        jsonrpc: '2.0',
        id: msg.id,
        result: { protocolVersion: 1, agentCapabilities: {}, agentInfo: { name: 'fake-acp', version: '0.0.1' }, authMethods: [] },
      });
      break;
    case 'session/new':
      out({ jsonrpc: '2.0', id: msg.id, result: { sessionId: 'sess_fake', configOptions: configOptions() } });
      break;
    case 'session/set_config_option': {
      const value = msg.params.value;
      const offered = msg.params.configId === 'reasoning_effort' ? efforts : models;
      if (!offered.includes(value)) {
        out({ jsonrpc: '2.0', id: msg.id, error: { code: -32602, message: `unknown ${msg.params.configId} ${value}` } });
        break;
      }
      if (msg.params.configId === 'reasoning_effort') effort = value;
      else current = value;
      out({ jsonrpc: '2.0', id: msg.id, result: { configOptions: configOptions() } });
      break;
    }
    case 'session/prompt':
      cancelled = false;
      turn(msg.id, msg.params);
      break;
    case 'session/cancel':
      cancelled = true;
      break;
    default:
      if (msg.id !== undefined) out({ jsonrpc: '2.0', id: msg.id, error: { code: -32601, message: 'not in the fake' } });
  }
});
rl.on('close', () => process.exit(0));
