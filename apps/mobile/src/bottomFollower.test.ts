import assert from 'node:assert/strict';
import test from 'node:test';

import { createBottomFollower } from './bottomFollower.ts';

test('a transcript follows new content until the reader scrolls up, and again at the end', () => {
  const follower = createBottomFollower();
  follower.scrolled({ top: 400, contentHeight: 1000, viewHeight: 600 });
  // Content grew below the view: far from the end, but the reader did not move.
  follower.scrolled({ top: 450, contentHeight: 2000, viewHeight: 600 });
  assert.equal(follower.following(), true);
  follower.scrolled({ top: 300, contentHeight: 2000, viewHeight: 600 });
  assert.equal(follower.following(), false);
  follower.scrolled({ top: 500, contentHeight: 2600, viewHeight: 600 });
  assert.equal(follower.following(), false);
  follower.scrolled({ top: 1950, contentHeight: 2600, viewHeight: 600 });
  assert.equal(follower.following(), true);
  follower.scrolled({ top: 100, contentHeight: 2600, viewHeight: 600 });
  follower.follow();
  assert.equal(follower.following(), true);
});

test('opening tool details preserves the reading position and collapsing them can follow again', () => {
  const follower = createBottomFollower();
  follower.scrolled({ top: 300, contentHeight: 900, viewHeight: 600 });
  assert.equal(follower.resized(1000, 600), true);
  follower.keepPosition();
  assert.equal(follower.resized(1700, 600), false);
  assert.equal(follower.following(), false);
  assert.equal(follower.resized(1750, 600), false);
  follower.keepPosition();
  assert.equal(follower.resized(935, 600), false);
  assert.equal(follower.following(), true);
  follower.keepPosition();
  follower.follow();
  assert.equal(follower.resized(800, 600), true);
});
