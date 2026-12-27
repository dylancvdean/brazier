import assert from 'node:assert/strict';
import { test } from 'node:test';
import { daemonClient } from './api.ts';
import { conversationMatches, scheduleConversationSearch } from './search.ts';

test('search shows titles immediately and merges message hits with the latest list', () => {
  const chats = [{ id: 'a', title: 'Résumé review' }, { id: 'b', title: 'Renamed today' }];
  assert.equal(conversationMatches(chats, ' ', new Set()), chats);
  assert.deepEqual(conversationMatches(chats, '  RÉSUMÉ '), [chats[0]]);
  assert.deepEqual(conversationMatches(chats, 'Budget', new Set(['gone', 'b'])), [chats[1]]);
  assert.deepEqual(conversationMatches(chats, 'Budget', new Set()), []);
  assert.deepEqual(conversationMatches(chats, 'renamed', new Set(['a', 'gone'])), chats);
});

test('keyboard submit runs the pending request once and cancel stops an unsent query', async () => {
  const calls: string[] = [];
  const received: string[][] = [];
  const api = { conversations: async (query = '') => {
    calls.push(query);
    return [{ id: 'a', title: 'Matches' }];
  } };
  const receive = (ids: Set<string>) => received.push([...ids]);
  const dropped = scheduleConversationSearch(api, 'ear', receive, (error) => assert.fail(String(error)));
  dropped.cancel();
  await dropped.submit();
  const next = scheduleConversationSearch(api, 'earth', receive, (error) => assert.fail(String(error)));
  assert.deepEqual(calls, []);
  await Promise.all([next.submit(), next.submit()]);
  assert.deepEqual(calls, ['earth']);
  assert.deepEqual(received, [['a']]);
});

test('cancel reaches the host and ignores late results and authorization errors', async () => {
  for (const status of [200, 401]) {
    const signals: (AbortSignal | undefined)[] = [];
    const api = daemonClient(async (_url, init) => {
      signals.push(init.signal);
      return Response.json({ data: [{ id: 'a', title: 'Old result' }] }, { status });
    }, { origin: 'http://host:1', instanceId: 'i', apiKey: 'key' });
    const callbacks: unknown[] = [];
    const search = scheduleConversationSearch(api, 'old', (ids) => callbacks.push(ids), (err) => callbacks.push(err));
    const running = search.submit();
    search.cancel();
    await running;
    assert.equal(signals[0]?.aborted, true);
    assert.deepEqual(callbacks, []);
  }
});

test('a failed active search reports an error without returning an empty success', async () => {
  const offline = new Error('Offline');
  const errors: unknown[] = [];
  const api = { conversations: async () => { throw offline; } };
  const search = scheduleConversationSearch(api, 'test', () => assert.fail(), (error) => errors.push(error));
  await search.submit();
  assert.deepEqual(errors, [offline]);
});
