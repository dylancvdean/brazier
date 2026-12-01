import assert from 'node:assert/strict';
import test from 'node:test';
import { errorText, runStatusLabel } from './errors.ts';

test('error text is a plain sentence', () => {
  assert.equal(errorText(new Error('This invite expired. Ask the host for a fresh invite.')),
    'This invite expired. Ask the host for a fresh invite.');
  assert.equal(errorText(new Error('stop the agent before applying its worktree changes')),
    'Stop the agent before applying its worktree changes.');
  assert.equal(errorText(new Error('sample_rate must be between 8000 and 96000')),
    'sample_rate must be between 8000 and 96000.');
});

test('error text never shows an object dump or nothing', () => {
  assert.equal(errorText({ code: 7 }), 'Something went wrong. Try again.');
  assert.equal(errorText(new Error('')), 'Something went wrong. Try again.');
  assert.equal(errorText('Choose a model first.'), 'Choose a model first.');
  assert.match(errorText(new TypeError('Network request failed')), /Could not reach the host/);
});

test('run status reads as a word, not a host identifier', () => {
  assert.equal(runStatusLabel('idle'), 'Not started');
  assert.equal(runStatusLabel('cancelled'), 'Stopped');
  assert.equal(runStatusLabel('completed'), 'Completed');
  assert.equal(runStatusLabel('waiting_for_approval'), 'Waiting for approval');
  assert.equal(runStatusLabel(undefined), 'Not started');
});
