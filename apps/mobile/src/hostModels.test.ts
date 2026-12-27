import assert from 'node:assert/strict';
import test from 'node:test';
import type { DownloadJob } from './api.ts';
import {
  transferLabel, transferTitle, bundleBytes, capabilityTags, defaultDiscoverEngine, deleteWarning, discoverEngines, engineLabel, fit, groupQuants,
  chatModelDetail, downloadPending, sameDownloads, heldJobs, isExternalModel, isModelJob, jobIsOpen, jobPercent, jobStatus, jobTitle, libraryDiskBytes, managementNotice, modelEngine,
  modelLibraryKey, modelName, repoCards, resolveBundle, selectLibrary, setupRequest, variantChoices, variantInstalled,
  type Bundle, type HostModel, type RepoRecommendation,
} from './hostModels.ts';

const GB = 1024 ** 3;
const model = (id: string, size = 0, rest: Partial<HostModel> = {}): HostModel => ({ id, size_bytes: size, ...rest });

test('a model is named by its file, without the library prefix or shard number', () => {
  assert.deepEqual(modelName(model('gguf:unsloth/Qwen3-GGUF/Qwen3-Q4_K_M-00001-of-00003.gguf')),
    { name: 'Qwen3-Q4_K_M.gguf', repo: 'unsloth/Qwen3-GGUF' });
  assert.deepEqual(modelName(model('gguf-ext:2:models/tiny.gguf')), { name: 'tiny.gguf', repo: 'models' });
  assert.deepEqual(modelName(model('mlx-vlm:mlx-community/Qwen-VL')), { name: 'Qwen-VL', repo: 'mlx-community' });
  assert.equal(modelLibraryKey('remote:vllm/org/model'), 'org/model');
  assert.equal(modelLibraryKey('sdcpp-video:wan-2.2'), 'wan-2.2');
});

test('model pickers distinguish remote servers even without engine metadata', () => {
  assert.equal(chatModelDetail({ id: 'remote:office/agent' }), 'Remote  ·  office');
  assert.equal(chatModelDetail({ id: 'remote:desk/agent', engine: 'llama.cpp' }), 'Remote  ·  desk');
  assert.equal(chatModelDetail({ id: 'custom', engine: 'remote' }), 'Remote');
  assert.equal(chatModelDetail({ id: 'file', engine: 'llama.cpp', capabilities: { tools: true } }), 'GGUF  ·  Uses tools');
});

test('the engine comes from the host, then the id', () => {
  assert.equal(modelEngine({ id: 'gguf:a/b.gguf', engine: 'llama.cpp' }), 'llama.cpp');
  assert.equal(modelEngine({ id: 'sdcpp-image:flux' }), 'stable-diffusion.cpp');
  assert.equal(modelEngine({ id: 'mlx:a/b', owned_by: 'brazier:mlx-lm' }), 'mlx-lm');
  assert.equal(engineLabel('llama.cpp'), 'GGUF');
  assert.equal(engineLabel('something-new'), 'something-new');
});

test('the library filters by what is typed and sorts by size or name', () => {
  const models = [
    model('gguf:org/a/small.gguf', 1), model('gguf:org/b/large.gguf', 9, { projectors: [{ name: 'mmproj-x.gguf', size_bytes: 1 }] }),
    model('mlx:org/middle', 5, { engine: 'mlx-lm' }),
  ];
  const names = (list: HostModel[]) => list.map((entry) => modelName(entry).name);
  assert.deepEqual(names(selectLibrary(models, '', 'largest')), ['large.gguf', 'middle', 'small.gguf']);
  assert.deepEqual(names(selectLibrary(models, '', 'smallest')), ['small.gguf', 'middle', 'large.gguf']);
  assert.deepEqual(names(selectLibrary(models, '', 'name')), ['large.gguf', 'middle', 'small.gguf']);
  assert.deepEqual(names(selectLibrary(models, ' MMPROJ ', 'name')), ['large.gguf']);
  assert.deepEqual(names(selectLibrary(models, 'mlx-lm', 'name')), ['middle']);
  assert.deepEqual(selectLibrary(models, 'nothing', 'name'), []);
});

test('a projector shared by a folder is counted once', () => {
  const projectors = [{ name: 'mmproj.gguf', size_bytes: 10 }];
  assert.equal(libraryDiskBytes([
    model('gguf:org/repo/q4.gguf', 100, { projectors }), model('gguf:org/repo/q8.gguf', 200, { projectors }),
    model('gguf:org/other/q4.gguf', 50, { projectors }), model('mlx:org/x', 7),
  ]), 100 + 200 + 50 + 7 + 10 + 10);
});

test('a model is tagged with what it can do', () => {
  assert.deepEqual(capabilityTags(model('gguf:a/b.gguf', 0, {
    engine: 'llama.cpp', capabilities: { input_modalities: ['text', 'image'], tools: true, reasoning: true },
  })), ['vision', 'tools', 'reasoning']);
  assert.deepEqual(capabilityTags(model('whisper:base', 0, { capabilities: { input_modalities: ['audio'] } })), ['batch ASR']);
  assert.deepEqual(capabilityTags(model('sdcpp-image:flux')), []);
});

test('deleting says what leaves the disk', () => {
  assert.ok(isExternalModel(model('gguf-ext:0:x.gguf')));
  assert.match(deleteWarning(model('gguf-ext:0:x.gguf'), 'Studio'), /Brazier did not download it/);
  assert.match(deleteWarning(model('gguf:a/b/c.gguf'), 'Studio'), /Studio’s disk, with all its shards/);
  assert.match(deleteWarning(model('sdcpp-video:wan'), 'Studio'), /folder/);
  assert.match(deleteWarning(model('mlx-ext:0:org/model'), 'Studio'), /whole folder.*anything else kept in it.*did not download/);
});

test('a split GGUF is one choice, downloaded first shard first', () => {
  const quants = groupQuants([
    { path: 'm-Q8_0-00002-of-00002.gguf', size: 5 }, { path: 'm-Q4_K_M.gguf', size: 3 },
    { path: 'm-Q8_0-00001-of-00002.gguf', size: 5 }, { path: 'mmproj-m-f16.gguf', size: null },
  ]);
  assert.deepEqual(quants.map(({ name, size, projector }) => [name, size, projector]),
    [['m-Q8_0.gguf', 10, false], ['m-Q4_K_M.gguf', 3, false], ['mmproj-m-f16.gguf', null, true]]);
  assert.deepEqual(quants[0].files.map(({ path }) => path), ['m-Q8_0-00001-of-00002.gguf', 'm-Q8_0-00002-of-00002.gguf']);
});

test('fit is judged against the memory the host would place the model in', () => {
  const gpu = { gpu_offload_memory_bytes: 24 * GB, memory_bytes: 64 * GB, gpu: 'RTX' };
  assert.equal(fit(10 * GB, gpu), 'gpu');
  assert.equal(fit(30 * GB, gpu), 'offload');
  assert.equal(fit(60 * GB, gpu), 'none');
  // A bundle whose denoiser fits the GPU streams its other parts through it.
  assert.equal(fit(60 * GB, gpu, 12 * GB), 'offload');
  assert.equal(fit(10 * GB, { memory_bytes: 32 * GB, os: 'macos', gpu: 'Apple M3' }), 'system');
  assert.equal(fit(30 * GB, { memory_bytes: 32 * GB, os: 'macos' }), 'none');
  assert.equal(fit(10 * GB, { memory_bytes: 32 * GB, os: 'linux', gpu: 'Unknown GPU' }), 'unknown');
  assert.equal(fit(10 * GB, { memory_bytes: 32 * GB, os: 'linux', gpu: 'Radeon 780M', amd_apu: true }), 'system');
  assert.equal(fit(null, gpu), 'unknown');
  assert.equal(fit(10 * GB, null), 'unknown');
});

test('MLX is offered on Apple silicon hosts only', () => {
  const mac = { os: 'macos', architecture: 'aarch64' };
  assert.equal(defaultDiscoverEngine(mac), 'mlx-lm');
  assert.equal(defaultDiscoverEngine({ os: 'linux', architecture: 'x86_64' }), 'llama.cpp');
  assert.equal(defaultDiscoverEngine(null), 'llama.cpp');
  assert.ok(discoverEngines(mac).some(({ id }) => id === 'mlx-vlm'));
  assert.deepEqual(discoverEngines(null).map(({ id }) => id), ['llama.cpp', 'whisper.cpp', 'stable-diffusion.cpp']);
});

const job = (rest: Partial<DownloadJob>): DownloadJob => ({
  id: 'j', kind: 'gguf', repo_id: 'org/repo', filename: 'dir/model-00001-of-00002.gguf', status: 'downloading',
  bytes_downloaded: 500, total_bytes: 2000, error: null, label: null, ...rest,
});
test('queue updates ignore unchanged polls but keep progress, errors, grouping and order', () => {
  const a = job({}), b = job({ id: 'other' });
  assert.equal(sameDownloads([], []), true);
  assert.equal(sameDownloads([a, b], [{ ...a }, { ...b }]), true);
  assert.equal(sameDownloads([a, b], [b, a]), false);
  assert.equal(sameDownloads([a], []), false);
  for (const change of [{ status: 'paused' }, { bytes_downloaded: 501 }, { total_bytes: 2001 },
    { download_group: 'new' }, { label: 'Updated' }, { error: 'Disk full' }]) {
    assert.equal(sameDownloads([a], [job(change)]), false);
  }
});

test('active shards prevent duplicate downloads without blocking other versions', () => {
  const [model, other] = groupQuants([
    { path: 'dir/model-00001-of-00002.gguf', size: 120 },
    { path: 'dir/model-00002-of-00002.gguf', size: 80 },
    { path: 'tiny.gguf', size: 60 },
  ]);
  const jobs = [job({ status: 'paused', filename: model.files[1].path })];
  assert.equal(downloadPending(jobs, 'org/repo'), true);
  assert.equal(downloadPending(jobs, 'org/repo', model), true);
  assert.equal(downloadPending(jobs, 'org/repo', other), false);
  assert.equal(downloadPending(jobs, 'someone/repo', model), false);
  assert.equal(downloadPending([job({ status: 'completed' })], 'org/repo', model), false);
  assert.equal(downloadPending([job({ kind: 'runtime-build' })], 'org/repo'), false);
});

const bytes = (value: number) => `${value} B`;

test('a transfer is named after its model, not its files', () => {
  const weights = job({ repo_id: 'org/Muse-Glimmer-1.5-30B-GGUF', filename: 'Muse-Glimmer-1.5-30B-Q8_0-00001-of-00002.gguf' });
  const projector = job({ repo_id: weights.repo_id, filename: 'mmproj-F16.gguf' });
  assert.equal(transferLabel([projector, weights]), 'Muse Glimmer 1.5 30B · Q8_0 · 2 files · 25%');
  assert.equal(transferLabel([{ ...weights, status: 'completed' }]), 'Muse Glimmer 1.5 30B · Q8_0 · Done');
  assert.equal(transferTitle([{ ...weights, label: weights.filename }]), 'Muse Glimmer 1.5 30B · Q8_0');
  assert.equal(transferTitle([projector]), 'mmproj-F16.gguf');
  assert.equal(transferTitle([job({ kind: 'mlx', filename: '', label: 'Fish S2' })]), 'Fish S2');
});

test('the library filter matches the name on screen', () => {
  const models = [{ id: 'gguf:org/Muse-Glimmer-1.5-30B-GGUF/Muse-Glimmer-1.5-30B-Q8_0.gguf' }, { id: 'gguf:org/Other-GGUF/Other-Q4_0.gguf' }];
  assert.deepEqual(selectLibrary(models, 'muse glimmer', 'name'), [models[0]]);
});

test('the queue shows model downloads, worded by their state', () => {
  assert.ok(isModelJob(job({})) && isModelJob(job({ kind: 'sdcpp-bundle' })));
  assert.ok(!isModelJob(job({ kind: 'wikipedia' })) && !isModelJob(job({ kind: 'knowledge' })) && !isModelJob(job({ kind: 'runtime-build' })));
  assert.equal(jobTitle(job({})), 'model.gguf');
  assert.equal(jobTitle(job({ label: 'Flux schnell' })), 'Flux schnell');
  assert.equal(jobTitle(job({ filename: '' })), 'org/repo');
  assert.equal(jobStatus(job({}), bytes), 'Downloading 500 B of 2000 B');
  assert.equal(jobStatus(job({ total_bytes: null }), bytes), 'Downloading 500 B');
  assert.equal(jobStatus(job({ status: 'pending' }), bytes), 'Waiting in queue');
  assert.equal(jobStatus(job({ status: 'failed', error: 'disk full' }), bytes), 'disk full');
  assert.equal(jobStatus(job({ status: 'failed' }), bytes), 'Failed');
  assert.equal(jobStatus(job({ status: 'completed' }), bytes), 'Done');
  assert.equal(jobPercent(job({})), 25);
  assert.equal(jobPercent(job({ total_bytes: null })), 0);
  assert.equal(jobPercent(job({ bytes_downloaded: 9999 })), 100);
  assert.ok(jobIsOpen(job({ status: 'paused' })) && !jobIsOpen(job({ status: 'cancelled' })));
});

const repo = (id: string, rest: Partial<RepoRecommendation> = {}): RepoRecommendation =>
  ({ id, label: id, repo_id: `org/${id}`, files: [`${id}.gguf`], bytes: 4 * GB, ...rest });

test('chat and agent share a card when they are the same model', () => {
  const shared = repoCards({ memory_bytes: 1, tier_gb: 16, categories: { text: repo('qwen'), agent: repo('qwen'), computer_use: repo('fara') } });
  assert.deepEqual(shared.map(({ categories, entry }) => [categories, entry.id]), [[['text', 'agent'], 'qwen'], [['computer_use'], 'fara']]);
  const split = repoCards({
    memory_bytes: 1, tier_gb: 16, categories: { text: repo('qwen'), agent: repo('coder') }, agent_options: [repo('coder'), repo('devstral')],
  });
  assert.deepEqual(split.map(({ categories, entry }) => [categories, entry.id]),
    [[['text'], 'qwen'], [['agent'], 'coder'], [['agent'], 'devstral']]);
  assert.deepEqual(repoCards({ memory_bytes: null, tier_gb: null, categories: {} }), []);
});

test('a recommended model installs its weights, projector and draft, and builds its runtime', () => {
  const request = setupRequest({ categories: ['text', 'agent'], entry: repo('qwen', {
    files: ['q-1.gguf', 'q-2.gguf'], companion_files: ['mmproj.gguf'], draft_files: ['draft.gguf'],
    runtime_build: { engine: 'llama.cpp', repository: 'r', revision: 'v', target: 'cuda', label: 'fork' },
  }) });
  assert.deepEqual(request.works.map(({ filename }) => filename), ['q-1.gguf', 'q-2.gguf', 'mmproj.gguf', 'draft.gguf']);
  assert.deepEqual(request.works[0], { kind: 'gguf', repo_id: 'org/qwen', filename: 'q-1.gguf', revision: 'main', engine: 'llama.cpp' });
  assert.equal(request.required_bytes, 4 * GB);
  assert.deepEqual(request.build, { engine: 'llama.cpp', repository: 'r', revision: 'v', target: 'cuda', jobs: 0, label: 'fork' });
  const plain = setupRequest({ categories: ['text'], entry: repo('tiny', { files: undefined, bytes: undefined }) });
  assert.deepEqual([plain.works, plain.required_bytes, 'build' in plain], [[], 0, false]);
});

const bundle: Bundle = {
  id: 'flux', key: 'flux', label: 'Flux', modality: 'image', summary: '', model_id: 'sdcpp-image:flux', installed: false,
  gated: false, origin: 'builtin',
  components: [
    { repo_id: 'org/flux', path: 'flux-q8.gguf', role: 'diffusion', gated: false, approx_bytes: 12, flag: 'diffusion-model', variants: [
      { label: 'Q4', path: 'flux-q4.gguf', approx_bytes: 6 }, { label: 'Fast', path: 'flux-fast.gguf', in_place: true, repo_id: 'org/fast' },
    ] },
    { repo_id: 'org/vae', path: 'vae.safetensors', role: 'vae', gated: false, approx_bytes: 1 },
  ],
};

test('a chosen size changes the files, and the model it installs as', () => {
  assert.deepEqual(resolveBundle(bundle, {}), bundle);
  const q4 = resolveBundle(bundle, { 0: 'Q4' });
  assert.deepEqual([q4.id, q4.key, q4.components[0].path, q4.components[0].repo_id, q4.components[0].flag],
    ['flux-q4', 'flux-q4', 'flux-q4.gguf', 'org/flux', 'diffusion-model']);
  assert.equal(bundleBytes(q4), 7);
  assert.equal(bundleBytes(bundle), 13);
  // A size that replaces the file in place keeps the model's name.
  const fast = resolveBundle(bundle, { 0: 'Fast' });
  assert.deepEqual([fast.id, fast.components[0].path, fast.components[0].repo_id, fast.components[0].approx_bytes],
    ['flux', 'flux-fast.gguf', 'org/fast', 12]);
  assert.deepEqual(resolveBundle(bundle, { 0: 'Unknown', 1: 'Q4' }), bundle);
  assert.deepEqual(variantChoices(bundle, 'Q4'), { 0: 'Q4' });
  assert.deepEqual(variantChoices(bundle, null), {});
  assert.deepEqual(variantChoices(bundle, 'Q2'), {});
});

test('a recommended size counts as installed only when that size is', () => {
  const q4 = { ...resolveBundle(bundle, { 0: 'Q4' }), installed: true };
  assert.ok(!variantInstalled([{ ...bundle, installed: true }], [], { ...bundle, installed: true }, { 0: 'Q4' }));
  assert.ok(variantInstalled([bundle, q4], [], bundle, { 0: 'Q4' }));
  assert.ok(variantInstalled([], [], { ...bundle, installed: true }, {}));
  assert.ok(!variantInstalled([q4], [], bundle, {}));
  assert.ok(variantInstalled([bundle], [model(`sdcpp-${bundle.modality}:${q4.key}`)], bundle, { 0: 'Q4' }));
});

test('downloads of an unfinished install are held in the queue', () => {
  assert.deepEqual([...heldJobs([
    { id: 'a', status: 'running', steps: [{ job_id: 'one' }, { job_id: null }, {}] },
    { id: 'b', status: 'paused', steps: [{ job_id: 'two' }] },
    { id: 'c', status: 'completed', steps: [{ job_id: 'three' }] },
    { id: 'd', status: 'failed', steps: [{ job_id: 'four' }] },
  ])], ['one', 'two']);
});

test('a phone without host management is told how to get it', () => {
  const notice = managementNotice('Studio');
  assert.match(notice, /paired with Studio without host management/);
  assert.match(notice, /Manage → Connections/);
  assert.match(notice, /pair this phone again/);
});
