import assert from 'node:assert/strict';
import { test } from 'node:test';
import { DaemonError } from './api.ts';
import { defaultMemoryPreference, memoryContext, recallMemories, type Memory, type MemorySource } from './memories.ts';

const today = new Date('2026-03-04T12:00:00Z');
const memory = (text: string, updated_at = '2026-01-02 10:00:00'): Memory => ({ id: text, text, updated_at });

function source(stored: Memory[], preference: Partial<typeof defaultMemoryPreference> | Error = {}): MemorySource & { asked: (string | undefined)[] } {
  const asked: (string | undefined)[] = [];
  return {
    asked,
    async memories(query, limit) {
      asked.push(query);
      return stored.filter(({ text }) => !query || text.includes(query)).slice(0, limit);
    },
    async memoryPreference() {
      if (preference instanceof Error) throw preference;
      return { ...defaultMemoryPreference, ...preference };
    },
  };
}

test('recalled memories are listed with their dates and kept within the budget', () => {
  assert.equal(memoryContext([], 100, today), null);
  const context = memoryContext([memory('Lives in Lisbon'), { id: 'dog', text: 'Has a dog' }], 2400, today)!;
  assert.match(context, /today is 2026-03-04/);
  assert.match(context, /Use them when they are relevant, and update them when the user corrects one\./);
  assert.match(context, /- Lives in Lisbon \(updated 2026-01-02\)\n- Has a dog \(updated unknown\)$/);
  const readOnly = memoryContext([memory('Lives in Lisbon')], 2400, today, false)!;
  assert.match(readOnly, /\nUse them when they are relevant\.\n/);
  assert.doesNotMatch(readOnly, /update them when the user corrects one/);
  assert.doesNotMatch(memoryContext([memory('Lives in Lisbon'), memory('Has a dog')], 45, today)!, /dog/);
  assert.equal(memoryContext([memory('Lives in Lisbon')], 10, today), null);
});

test('a turn recalls matching memories, or the most recent when none match', async () => {
  const stored = [memory('Lives in Lisbon'), memory('Has a dog')];
  const matching = source(stored);
  const withTools = (await recallMemories(matching, 'dog', today))!;
  assert.match(withTools, /Has a dog/);
  assert.match(withTools, /update them when the user corrects one/);
  assert.deepEqual(matching.asked, ['dog']);
  const withoutTools = (await recallMemories(source(stored), 'dog', today, false))!;
  assert.doesNotMatch(withoutTools, /update them when the user corrects one/);
  const recent = source(stored, { recall_count: 1 });
  const context = (await recallMemories(recent, 'What should I cook tonight?', today))!;
  assert.match(context, /Lisbon/);
  assert.doesNotMatch(context, /dog/);
  assert.deepEqual(recent.asked, ['What should I cook tonight?', undefined]);
});

test('memory switched off on the host recalls nothing', async () => {
  const off = source([memory('Lives in Lisbon')], { enabled: false });
  assert.equal(await recallMemories(off, 'Lisbon', today), null);
  assert.deepEqual(off.asked, []);
  assert.equal(await recallMemories(source([memory('x')], { recall_count: 0 }), 'x', today), null);
});

test('a phone refused the setting by a host before users recalls with the default settings', async () => {
  const refused = source([memory('Lives in Lisbon')], new DaemonError('Forbidden', 403));
  assert.match((await recallMemories(refused, 'Lisbon', today))!, /Lisbon/);
});

test('a host that cannot answer does not stop the chat', async () => {
  assert.equal(await recallMemories(source([memory('x')], new DaemonError('Not found', 404)), 'x', today), null);
  const broken: MemorySource = {
    memories: async () => { throw new Error('offline'); },
    memoryPreference: async () => defaultMemoryPreference,
  };
  assert.equal(await recallMemories(broken, 'x', today), null);
});
