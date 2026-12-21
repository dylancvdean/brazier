import assert from 'node:assert/strict';
import { test } from 'node:test';
import { friendlyName, modelTitle } from './modelNames.ts';

test('names match the desktop app', () => {
  // The same table as picker_names_keep_versions_distinct in apps/gpui/src/domains/models/names.rs.
  for (const [id, expected] of [
    ['gguf:bartowski/Inkling-2-Mini-GGUF/Inkling-2-Mini-Q4_K_M.gguf', 'Inkling 2 Mini · Q4_K_M'],
    ['gguf:unsloth/Laguna-S-2.1-GGUF/MXFP4_MOE/Laguna-S-2.1-MXFP4_MOE-00001-of-00003.gguf', 'Laguna S 2.1 · MXFP4_MOE'],
    ['gguf:org/Example-GGUF/Q4.gguf', 'Example · Q4'],
    ['gguf-ext:0:My-Model.mxfp4.gguf', 'My Model · MXFP4'],
    ['gguf-ext:0:My-Model-UD-IQ2_XS.gguf', 'My Model · UD-IQ2_XS'],
    ['gguf:local/Example-GGUF/Q4/example.gguf', 'example · Q4'],
    ['mlx:org/Example-4bit', 'Example · 4-bit'],
    ['gguf:org/Qwen3.8-27B-GGUF/Qwen3.8-27B.gguf', 'Qwen 3.8 27B'],
    ['remote:provider/custom-model', 'custom-model'],
    ['', ''],
  ]) assert.equal(friendlyName(id), expected, id);
});

test('a name the host gives wins, with the quantisation added once', () => {
  assert.equal(friendlyName('gguf:owner/repo/test-Q4_K_M-00001-of-00002.gguf', 'Test'), 'Test · Q4_K_M');
  assert.equal(friendlyName('gguf:owner/repo/test-Q4_K_M.gguf', 'Test Q4_K_M'), 'Test Q4_K_M');
  assert.equal(modelTitle('someone/My_Model-7B-GGUF'), 'My Model 7B');
});
