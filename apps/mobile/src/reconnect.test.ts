import assert from 'node:assert/strict';
import test from 'node:test';
import { withReconnect } from './reconnect.ts';

const noSleep = async () => undefined;

test('a host that answers on a later attempt is reached without reporting a failure', async () => {
  let calls = 0;
  const result = await withReconnect({
    attempt: async () => { calls += 1; if (calls < 3) throw new Error('offline'); return 'host'; },
    transient: () => true, wanted: () => true, sleep: noSleep,
  });
  assert.equal(result, 'host');
  assert.equal(calls, 3);
});

test('a host that never answers fails after the last wait', async () => {
  let calls = 0;
  const waits: number[] = [];
  await assert.rejects(withReconnect({
    attempt: async () => { calls += 1; throw new Error('offline'); },
    transient: () => true, wanted: () => true, delays: [1, 2], sleep: async (ms) => { waits.push(ms); },
  }), /offline/);
  assert.equal(calls, 3);
  assert.deepEqual(waits, [1, 2]);
});

test('a refusal such as a revoked device is not retried', async () => {
  let calls = 0;
  await assert.rejects(withReconnect({
    attempt: async () => { calls += 1; throw new Error('401'); },
    transient: () => false, wanted: () => true, sleep: noSleep,
  }), /401/);
  assert.equal(calls, 1);
});

test('retries stop once the result is no longer wanted', async () => {
  let calls = 0;
  await assert.rejects(withReconnect({
    attempt: async () => { calls += 1; throw new Error('offline'); },
    transient: () => true, wanted: () => calls < 2, sleep: noSleep,
  }), /offline/);
  assert.equal(calls, 2);
});
