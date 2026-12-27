import assert from 'node:assert/strict';
import { test } from 'node:test';
import { createChatDrafts, hasDraft, INCOGNITO, type Outgoing } from './chatDrafts.ts';

const empty: Outgoing = { text: '', attachments: [] };
const file = { id: 'file', name: 'notes.txt', sha256: 'a'.repeat(64), type: 'text/plain' };
const withFile = { text: 'draft', attachments: [file] };

test('switching conversations keeps new and saved drafts with their own files and queued text', () => {
  const drafts = createChatDrafts();
  assert.deepEqual(drafts.switchTo(null, 'a', withFile, []), empty);
  const a = { text: 'later', attachments: [] };
  assert.deepEqual(drafts.switchTo('a', 'b', a, [withFile, { text: 'second', attachments: [] }]), empty);
  assert.deepEqual(drafts.switchTo('b', null, { text: 'b', attachments: [] }, []), withFile);
  assert.deepEqual(drafts.switchTo(null, 'a', empty, []), { text: 'draft\n\nsecond\n\nlater', attachments: [file] });
  assert.deepEqual(drafts.switchTo('a', 'b', empty, []), { text: 'b', attachments: [] });
  assert.deepEqual(drafts.switchTo('b', null, empty, []), empty);
});

test('a private draft never reappears on a public chat or in another private session', () => {
  const drafts = createChatDrafts();
  assert.deepEqual(drafts.switchTo(null, INCOGNITO.id, withFile, []), withFile);
  assert.deepEqual(drafts.switchTo(INCOGNITO.id, 'saved', withFile, [withFile]), empty);
  assert.deepEqual(drafts.switchTo('saved', null, empty, []), empty);
  assert.deepEqual(drafts.switchTo(null, INCOGNITO.id, empty, []), empty);
  assert.ok(hasDraft({ text: '', attachments: [file] }));
  assert.ok(!hasDraft({ text: '   ', attachments: [] }));
});

test('deletion clears active and inactive drafts and another screen has an independent store', () => {
  const drafts = createChatDrafts();
  drafts.switchTo('a', 'b', withFile, []);
  assert.deepEqual(createChatDrafts().switchTo(null, 'a', empty, []), empty);
  drafts.remove('a');
  assert.deepEqual(drafts.switchTo('b', 'a', withFile, [withFile], true), empty);
  assert.deepEqual(drafts.switchTo('a', 'b', empty, []), empty);
});
