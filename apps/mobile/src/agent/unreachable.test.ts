import assert from 'node:assert/strict';
import { test } from 'node:test';
import { unreachable } from './unreachable.ts';

test('a dropped connection is given the shape the agent core retries', () => {
  const dropped = new Error('The network connection was lost.');
  const shaped = unreachable(dropped);
  // `isTransientModelError` in the desktop's brokerClient: a TypeError whose message says the fetch failed.
  assert.ok(shaped instanceof TypeError);
  assert.match(shaped.message, /fetch failed|network|socket/i);
  assert.match(shaped.message, /connection was lost/);
  assert.equal(shaped.cause, dropped);
});
