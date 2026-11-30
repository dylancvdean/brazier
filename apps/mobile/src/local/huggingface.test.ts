import assert from 'node:assert/strict';
import { test } from 'node:test';
import { fileUrl, formatBytes, isImageRepo, listRepoFiles, modelChoices, parseLicense, parseSlug, parseTree, readRepoInfo, repoInfo } from './huggingface.ts';

test('a slug is owner/name, typed or pasted as a link', () => {
  assert.equal(parseSlug(' unsloth/Qwen3-0.6B-GGUF '), 'unsloth/Qwen3-0.6B-GGUF');
  assert.equal(parseSlug('https://huggingface.co/unsloth/Qwen3-0.6B-GGUF/tree/main?x=1'), 'unsloth/Qwen3-0.6B-GGUF');
  assert.equal(parseSlug('hf.co/mlx-community/SmolLM-135M-Instruct-4bit'), 'mlx-community/SmolLM-135M-Instruct-4bit');
  for (const bad of ['', 'model', 'a/b/c', '../x/y', 'a/..', 'a b/c', 'https://example.com/a/b']) {
    assert.throws(() => parseSlug(bad), /owner\/name/, bad);
  }
});

test('file links escape each path segment', () => {
  assert.equal(fileUrl('a/b', 'dir/my file#1.gguf'), 'https://huggingface.co/a/b/resolve/main/dir/my%20file%231.gguf');
});

test('the tree keeps files, with the real size of large files', () => {
  assert.deepEqual(parseTree([
    { type: 'directory', path: 'onnx', size: 0 },
    { type: 'file', path: 'config.json', size: 700 },
    { type: 'file', path: 'model.gguf', size: 135, lfs: { size: 4_000_000_000 } },
    { type: 'file', path: '../escape.gguf', size: 1 },
    { type: 'file', path: 'no-size.txt' },
  ]), [
    { path: 'config.json', size: 700 }, { path: 'model.gguf', size: 4_000_000_000 }, { path: 'no-size.txt', size: 0 },
  ]);
  assert.throws(() => parseTree({ error: 'x' }), /unexpected/);
});

const page = (status: number, body: unknown, link: string | null = null) => ({
  ok: status >= 200 && status < 300, status, json: async () => body, headers: { get: () => link },
});

test('listing follows pages on Hugging Face only', async () => {
  const seen: string[] = [];
  const files = await listRepoFiles(async (url) => {
    seen.push(url);
    return seen.length === 1
      ? page(200, [{ type: 'file', path: 'a.gguf', size: 1 }], '<https://huggingface.co/api/models/o/n/tree/main?cursor=2>; rel="next"')
      : page(200, [{ type: 'file', path: 'b.gguf', size: 2 }], '<https://elsewhere.example/next>; rel="next"');
  }, 'o/n');
  assert.deepEqual(files.map(({ path }) => path), ['a.gguf', 'b.gguf']);
  assert.deepEqual(seen, [
    'https://huggingface.co/api/models/o/n/tree/main?recursive=true',
    'https://huggingface.co/api/models/o/n/tree/main?cursor=2',
  ]);
});

test('listing explains a missing, gated or unreachable repository', async () => {
  await assert.rejects(listRepoFiles(async () => page(404, {}), 'o/n'), /No model named o\/n/);
  await assert.rejects(listRepoFiles(async () => page(401, {}), 'o/n'), /private or gated/);
  await assert.rejects(listRepoFiles(async () => page(500, {}), 'o/n'), /HTTP 500/);
  await assert.rejects(listRepoFiles(async () => { throw new Error('offline'); }, 'o/n'), /Could not reach Hugging Face/);
});

const gguf = [
  { path: 'README.md', size: 10 },
  { path: 'model-Q8_0.gguf', size: 800 },
  { path: 'model-Q4_K_M.gguf', size: 400 },
  { path: 'mmproj-model-f16.gguf', size: 50 },
  { path: 'MTP/mtp-model-Q8_0.gguf', size: 40 },
  { path: 'mtp-model.gguf', size: 40 },
  { path: 'model-Q4_0-MTP.gguf', size: 30 },
  { path: 'big/model-F16-00001-of-00002.gguf', size: 900 },
  { path: 'big/model-F16-00002-of-00002.gguf', size: 300 },
  { path: 'partial-00001-of-00003.gguf', size: 5 },
];

test('GGUF files are choices for llama.cpp, smallest first, with split files as one', () => {
  const choices = modelChoices(gguf, ['llama.cpp', 'mlx']);
  assert.deepEqual(choices.map(({ name, size, runtime }) => [name, size, runtime]), [
    ['model-Q4_K_M.gguf', 400, 'llama.cpp'], ['model-Q8_0.gguf', 800, 'llama.cpp'], ['model-F16.gguf', 1200, 'llama.cpp'],
  ]);
  assert.equal(choices[2].entry, 'big/model-F16-00001-of-00002.gguf');
  assert.equal(choices[2].files.length, 2);
});

const mlx = [
  { path: 'config.json', size: 1 }, { path: 'model.safetensors', size: 100 }, { path: 'tokenizer.json', size: 5 },
  { path: 'chat_template.jinja', size: 2 }, { path: 'README.md', size: 9 }, { path: 'onnx/model.onnx', size: 500 },
];

test('an MLX repository is one choice, only where MLX can run', () => {
  const [choice] = modelChoices(mlx, ['llama.cpp', 'mlx']);
  assert.equal(choice.runtime, 'mlx');
  assert.equal(choice.size, 108);
  assert.deepEqual(choice.files.map(({ path }) => path), ['config.json', 'model.safetensors', 'tokenizer.json', 'chat_template.jinja']);
  assert.deepEqual(modelChoices(mlx, ['llama.cpp']), []);
  assert.deepEqual(modelChoices(gguf, ['mlx']), []);
});

test('sizes read in decimal units', () => {
  assert.deepEqual([0, 999, 1500, 484_000_000, 4_920_000_000].map(formatBytes), ['0 B', '999 B', '1.5 KB', '484 MB', '4.9 GB']);
});

test('a repository is an image repository by its Hugging Face tags', async () => {
  const info = (body: unknown, status = 200) => async (url: string) => {
    assert.equal(url, 'https://huggingface.co/api/models/o/n');
    return { ok: status === 200, status, json: async () => body, headers: { get: () => null } };
  };
  assert.equal(await isImageRepo(info({ pipeline_tag: 'text-to-image', tags: ['gguf'] }), 'o/n'), true);
  assert.equal(await isImageRepo(info({ tags: ['gguf', 'sd.cpp'] }), 'o/n'), true);
  assert.equal(await isImageRepo(info({ pipeline_tag: 'text-generation', tags: ['gguf', 'llama'] }), 'o/n'), false);
  assert.equal(await isImageRepo(info({}), 'o/n'), false);
  assert.equal(await isImageRepo(info({}, 500), 'o/n'), false);
  assert.equal(await isImageRepo(async () => { throw new Error('offline'); }, 'o/n'), false);
});

test('a model card licence is named, linked and marked when it restricts use', async () => {
  assert.deepEqual(parseLicense('o/n', { license: 'apache-2.0' }),
    { id: 'apache-2.0', name: 'Apache 2.0', url: 'https://huggingface.co/o/n', restricted: false });
  assert.deepEqual(parseLicense('o/n', { license: 'other', license_name: 'lfm1.0', license_link: 'LICENSE' }),
    { id: 'lfm1.0', name: 'LFM Open License 1.0', url: 'https://huggingface.co/o/n/blob/main/LICENSE', restricted: true });
  assert.deepEqual(parseLicense('o/n', { license: 'other', license_name: 'stability-ai-community-license-agreement',
    license_link: 'https://huggingface.co/stabilityai/sd-turbo/blob/main/LICENSE.md' }), {
    id: 'stability-ai-community-license-agreement', name: 'Stability AI Community License',
    url: 'https://huggingface.co/stabilityai/sd-turbo/blob/main/LICENSE.md', restricted: true,
  });
  assert.equal(parseLicense('o/n', { license: 'other', license_link: 'javascript:alert(1)' })?.url, 'https://huggingface.co/o/n');
  assert.equal(parseLicense('o/n', { license: 'some-new-terms' })?.restricted, true);
  assert.equal(parseLicense('o/n', {}), null);
  assert.equal(parseLicense('o/n', undefined), null);
  const fetch = async () => ({ ok: true, status: 200, headers: { get: () => null },
    json: async () => ({ tags: ['gguf'], cardData: { license: 'mit' } }) });
  assert.deepEqual(await repoInfo(fetch, 'o/n'),
    { image: false, license: { id: 'mit', name: 'MIT', url: 'https://huggingface.co/o/n', restricted: false } });
});

test('an image repository offers its single-file checkpoints to stable-diffusion.cpp only', () => {
  const files = [
    { path: 'sd_turbo-f16.gguf', size: 2_500 },
    { path: 'old/sd_turbo-q8_0.gguf', size: 2_000 },
    { path: 'v1-5-pruned-emaonly.safetensors', size: 4_000 },
    { path: 'unet/diffusion_pytorch_model.safetensors', size: 3_000 },
    { path: 'vae-ft-mse.safetensors', size: 300 },
    { path: 'big-00001-of-00002.gguf', size: 10 },
    { path: 'model_index.json', size: 1 },
  ];
  const all = ['llama.cpp', 'mlx', 'sd.cpp'] as const;
  assert.deepEqual(modelChoices(files, all, true).map(({ runtime, name, entry, size }) => [runtime, name, entry, size]), [
    ['sd.cpp', 'sd_turbo-q8_0.gguf', 'old/sd_turbo-q8_0.gguf', 2_000],
    ['sd.cpp', 'sd_turbo-f16.gguf', 'sd_turbo-f16.gguf', 2_500],
    ['sd.cpp', 'v1-5-pruned-emaonly.safetensors', 'v1-5-pruned-emaonly.safetensors', 4_000],
  ]);
  // A build without the image runtime offers nothing from it, and never loads its GGUFs as chat models.
  assert.deepEqual(modelChoices(files, ['llama.cpp', 'mlx'], true), []);
  // Without the tags the same GGUFs are chat models, as before.
  assert.deepEqual(modelChoices(files, all).map(({ runtime }) => runtime), ['llama.cpp', 'llama.cpp']);
});

test('a full model that embeds a prediction head is still a chat model', () => {
  const names = (files: { path: string; size: number }[]) => modelChoices(files, ['llama.cpp']).map(({ name }) => name);
  assert.deepEqual(names([{ path: 'model-MTP-Q4_K_M.gguf', size: 5e9 }, { path: 'model-Q4_K_M-mtp.gguf', size: 3e8 }]), ['model-MTP-Q4_K_M.gguf']);
  assert.deepEqual(names([{ path: 'model-MTP-Q4_K_M.gguf', size: 0 }, { path: 'mtp-model.gguf', size: 0 }]), ['model-MTP-Q4_K_M.gguf']);
});

test('ControlNet, UNet-only and adapter files are not image models', () => {
  const files = ['sdxl_lightning_2step.safetensors', 'sdxl_lightning_2step_unet.safetensors', 'sdxl_lightning_2step_lora.safetensors',
    'diffusion_pytorch_model.fp16.safetensors', 'control-lora-openposeXL2-rank256.safetensors', 'ip-adapter_sd15.safetensors']
    .map((path) => ({ path, size: 1 }));
  assert.deepEqual(modelChoices(files, ['sd.cpp'], true).map(({ name }) => name), ['sdxl_lightning_2step.safetensors']);
});

test('a licence file the repository lacks links to the model card, and copyleft licences are open', () => {
  const card = { license: 'other', license_name: 'lfm1.0', license_link: 'LICENSE' };
  assert.equal(parseLicense('o/n', card, ['README.md'])?.url, 'https://huggingface.co/o/n');
  assert.equal(parseLicense('o/n', card, ['LICENSE'])?.url, 'https://huggingface.co/o/n/blob/main/LICENSE');
  assert.equal(parseLicense('o/n', { license: 'gpl-3.0' })?.restricted, false);
});

test('readRepoInfo fails when the page cannot be read; repoInfo reports nothing', async () => {
  const fetch = (async () => new Response('', { status: 503 })) as typeof globalThis.fetch;
  await assert.rejects(readRepoInfo(fetch, 'o/n'));
  assert.deepEqual(await repoInfo(fetch, 'o/n'), { image: false, license: null });
});
