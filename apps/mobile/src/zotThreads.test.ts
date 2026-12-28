import assert from 'node:assert/strict';
import { test } from 'node:test';
import type { ZotMessage } from './api.ts';
import { formatCadence, promptWasSaved, type ZotThreads, updateZotThread } from './zotThreads.ts';

test('Zot review intervals keep partial hours and days exact', () => {
  assert.deepEqual([0, 30, 60, 90, 1440, 2160, 2880].map(formatCadence),
    ['Manual', 'Every 30m', 'Every 1h', 'Every 90m', 'Every 1d', 'Every 36h', 'Every 2d']);
});

const message = (agent_id: string, id: string): ZotMessage => ({
  agent_id, id, role: 'assistant', content: id, kind: 'chat', tool_events: [], user_id: 'u',
  goal_id: null, activity_id: null, model: null, read_at_ms: null, created_at_ms: 0, created_at: '',
});

test('switching Zots isolates messages, drafts and failed reads even when a reply arrives late', () => {
  const first = message('a', 'First');
  const other = message('b', 'Other');
  let threads: ZotThreads = new Map();
  threads = updateZotThread(threads, { id: 'a', type: 'loaded', page: { data: [first, other] } });
  threads = updateZotThread(threads, { id: 'a', type: 'edit', text: 'Alpha' });
  threads = updateZotThread(threads, { id: 'b', type: 'edit', text: 'Beta' });
  threads = updateZotThread(threads, { id: 'b', type: 'historyError', error: 'Offline' });
  const last = message('a', 'Last');
  threads = updateZotThread(threads, { id: 'a', type: 'committed', message: last });
  assert.equal(updateZotThread(threads, { id: 'a', type: 'committed', message: last }), threads);
  assert.equal(updateZotThread(threads, { id: 'b', type: 'committed', message: last }), threads);
  assert.deepEqual(threads.get('a')?.messages, [first, last]);
  assert.equal(threads.get('a')?.draft, 'Alpha');
  assert.equal(threads.get('a')?.historyError, '');
  assert.equal(threads.get('b')?.draft, 'Beta');
  assert.equal(threads.get('b')?.messages, null);
  threads = updateZotThread(threads, { id: 'b', type: 'loaded', page: { data: [other] } });
  assert.equal(threads.get('b')?.historyError, '');
  assert.deepEqual(threads.get('b')?.messages, [other]);
});

test('failed Zot sends restore only unsaved input, ahead of the next draft', () => {
  const id = 'a';
  let threads: ZotThreads = new Map();
  threads = updateZotThread(threads, { id, type: 'edit', text: 'Question' });
  threads = updateZotThread(threads, { id, type: 'sending', keepDraft: false });
  assert.equal(threads.get(id)?.draft, '');
  threads = updateZotThread(threads, { id, type: 'edit', text: 'Next' });
  threads = updateZotThread(threads, { id, type: 'failed', error: 'Lost connection', unsent: 'Question' });
  assert.equal(threads.get(id)?.draft, 'Question\n\nNext');
  threads = updateZotThread(threads, { id, type: 'dismissSendError' });
  assert.equal(threads.get(id)?.sendError, '');
  assert.equal(threads.get(id)?.draft, 'Question\n\nNext');
  threads = updateZotThread(threads, { id, type: 'sending', keepDraft: true });
  assert.equal(threads.get(id)?.draft, 'Question\n\nNext');
  assert.equal(threads.get(id)?.sendError, '');
  threads = updateZotThread(threads, { id, type: 'failed', error: 'Reply failed' });
  assert.equal(threads.get(id)?.draft, 'Question\n\nNext');
});

test('older Zot pages stay visible after refresh and do not repeat the overlapping message', () => {
  const id = 'a';
  let threads: ZotThreads = new Map();
  const load = (ids: string[], total: number, older = false) => {
    const data = ids.map(key => message(id, key));
    threads = updateZotThread(threads, { id, type: 'loaded', page: { data, total, has_more: total > data.length }, older });
    return threads.get(id)?.messages?.map(message => message.id);
  };
  assert.deepEqual(load(['c', 'd'], 4), ['c', 'd']);
  assert.equal(threads.get(id)?.hasMore, true);
  assert.deepEqual(load(['a', 'b', 'c'], 4, true), ['a', 'b', 'c', 'd']);
  assert.deepEqual(load(['d', 'e'], 5), ['a', 'b', 'c', 'd', 'e']);
  assert.equal(threads.get(id)?.hasMore, false);
  assert.deepEqual(load(['d', 'e'], 3), ['c', 'd', 'e']);
  assert.deepEqual(load([], 0), []);
});

test('a resumed Zot send requires a new matching user message from the same agent', () => {
  const before = new Set(['old']);
  const saved = { ...message('a', 'new'), content: 'Hi', role: 'user' as const };
  assert.equal(promptWasSaved('a', 'Hi', before, [{ ...saved, id: 'old' }]), false);
  assert.equal(promptWasSaved('a', 'Hi', before, [{ ...saved, role: 'assistant' }]), false);
  assert.equal(promptWasSaved('a', 'Hi', before, [{ ...saved, agent_id: 'b' }]), false);
  assert.equal(promptWasSaved('a', 'Hi', before, undefined), false);
  assert.equal(promptWasSaved('a', ' Hi ', before, [saved]), true);
});
