import assert from 'node:assert/strict';
import test from 'node:test';
import { loadReport, takeInterruptedLoad, traceLoad, type TraceStore } from './loadTrace.ts';

function memory(): TraceStore & { text: string | null } {
  const store = {
    text: null as string | null,
    read: () => store.text,
    write: (text: string) => { store.text = text; },
    remove: () => { store.text = null; },
  };
  return store;
}

const about = { model: 'LFM2.5 1.2B', runtime: 'llama.cpp', size: 2 * 1024 ** 3, startedAt: 0 };

test('a load that ends, well or badly, leaves no note', async () => {
  const store = memory();
  await traceLoad(store, about, async () => { assert.ok(store.text); });
  assert.equal(store.text, null);
  await assert.rejects(traceLoad(store, about, async () => { throw new Error('no'); }));
  assert.equal(takeInterruptedLoad(store), null);
});

test('a load the app did not survive is reported once, with its last log lines', async () => {
  const store = memory();
  // The app dies mid-load: the promise never settles.
  void traceLoad(store, about, (log) => {
    for (let line = 0; line < 50; line += 1) log(`line ${line}\n`);
    return new Promise(() => undefined);
  });
  await Promise.resolve();
  const trace = takeInterruptedLoad(store);
  assert.equal(trace?.log.length, 40);
  assert.equal(trace?.log.at(-1), 'line 49');
  assert.equal(takeInterruptedLoad(store), null);
  const report = loadReport(trace!, { model: 'iPhone 17', system: 'iOS 27.3', totalMemory: 8 * 1024 ** 3, memoryLimit: null });
  assert.match(report, /^Brazier closed while loading LFM2\.5 1\.2B\.\nRuntime: llama\.cpp\nModel size: 2\.00 GB/);
  assert.match(report, /Memory: 8\.00 GB total, unknown app limit\nLast log lines:\nline 10\n/);
});

test('an unreadable note is dropped, and a store that cannot write does not stop the load', async () => {
  const store = memory();
  store.text = 'not json';
  assert.equal(takeInterruptedLoad(store), null);
  assert.equal(store.text, null);
  let loaded = false;
  await traceLoad({ read: () => null, write: () => { throw new Error('disk full'); }, remove: () => undefined }, about,
    async () => { loaded = true; });
  assert.ok(loaded);
});
