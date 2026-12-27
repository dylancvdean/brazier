/** The model library of a paired host: what the phone lists, sorts and words the way the desktop app does. */
import type { DownloadJob } from './api.ts';
import { friendlyName } from './modelNames.ts';
import type { ModelKind, ModelProfile } from './modelSettings.ts';

export type HostModel = {
  id: string; engine?: string; owned_by?: string; size_bytes?: number | null; read_only?: boolean;
  library_label?: string | null; repo_id?: string | null;
  projectors?: { name: string; size_bytes: number }[];
  capabilities?: {
    input_modalities?: string[]; output_modalities?: string[]; tools?: boolean; reasoning?: boolean; audio_input?: string | null;
  };
};
export type ModelSettings = { models: Record<string, ModelProfile>; kinds: Record<string, ModelKind> };
export type HubModel = {
  id: string; author: string; downloads: number; likes: number; last_modified: string | null; gated: boolean;
  preferred_quantizer: boolean;
};
export type HubFile = { path: string; size: number | null };
export type HubFiles = { repo_id: string; data: HubFile[]; preferred_filename: string | null };
export type ModelTrust = {
  repo_id: string; gated: boolean; license: string | null; remote_code: boolean; requires_acknowledgement: boolean;
};
export type TokenStatus = { configured: boolean; source: 'environment' | 'stored' | 'none' };
export type HostHardware = {
  os?: string; architecture?: string; memory_bytes?: number | null; vram_bytes?: number | null;
  gpu_offload_memory_bytes?: number | null; gpu?: string | null; amd_apu?: boolean; intel_igpu?: boolean;
  recommended_target?: string;
};
export type DraftOption = { value: string; label: string; kind: 'companion' | 'family'; loadable: boolean };
export type DraftOptions = { auto?: DraftOption | null; options: DraftOption[] };
export type ChatTemplate = { chat_template: string | null; source: 'gguf' | 'missing' | 'unsupported' };

export type RepoRecommendation = {
  id: string; label: string; repo_id: string; summary?: string | null; quant?: string | null; files?: string[];
  bytes?: number; tight?: boolean; unresolved?: string; substituted?: string; companion_files?: string[];
  draft_files?: string[];
  runtime_build?: { engine: string; repository: string; revision: string; target: string; label: string };
  context_tokens?: number; gated?: boolean;
};
export type BundleRecommendation = {
  id: string; label: string; bundle_id?: string | null; variant?: string | null;
  parts?: { bundle_id: string; role: string; label: string; variant?: string | null }[];
  summary?: string | null; unresolved?: string; gated?: boolean; gated_repos?: string[];
};
export type RecommendationCategory = 'text' | 'agent' | 'image' | 'video' | 'computer_use';
export type VoiceStack = {
  label: string; summary?: string;
  license?: { id: string; version: string; name: string; summary: string; urls?: string[]; requires_acceptance: boolean; accepted: boolean };
  models?: { kind: 'fish-mlx' | 'vllm-omni' | 'streaming-asr'; label: string; summary: string; repo_id: string }[];
  alternatives?: VoiceStack[];
};
export type Recommendations = {
  voice?: VoiceStack;
  memory_bytes: number | null; memory_source?: 'vram' | 'system'; tier_gb: number | null; reason?: string;
  categories: {
    text?: RepoRecommendation; agent?: RepoRecommendation; image?: BundleRecommendation; video?: BundleRecommendation;
    computer_use?: RepoRecommendation;
  };
  agent_options?: RepoRecommendation[];
};
export type SetupRequest = {
  recommendation_id: string; categories: RecommendationCategory[]; required_bytes: number;
  build?: { engine: string; repository: string; revision: string; target: string; jobs: number };
  works: { kind: 'gguf'; repo_id: string; filename: string; revision: string; engine: 'llama.cpp' }[];
};

/** A recommended install the host is carrying out: its downloads, then a runtime build when it needs one. */
export type Setup = { id: string; status: string; error?: string | null; steps: { job_id?: string | null }[] };
export const setupIsOpen = (setup: Setup) => ['pending', 'running', 'paused'].includes(setup.status);

/**
 * The downloads an unfinished install still counts on. The host reads a step's progress from its queue row, so
 * removing the row would leave the install waiting for ever.
 */
export function heldJobs(setups: readonly Setup[]): Set<string> {
  return new Set(setups.filter(setupIsOpen).flatMap((setup) => setup.steps.flatMap(({ job_id }) => job_id ? [job_id] : [])));
}

export type BundleVariant = {
  label: string; path: string; repo_id?: string | null; flag?: string | null; in_place?: boolean;
  approx_bytes?: number | null; note?: string | null;
};
export type BundleComponent = {
  repo_id: string; path: string; flag?: string | null; role: string; gated: boolean; approx_bytes?: number | null;
  variants?: BundleVariant[];
};
export type Bundle = {
  id: string; label: string; modality: 'image' | 'video'; key: string; summary: string; license?: string | null;
  requires_license_acceptance?: boolean;
  consent?: { id: string; version: string; url: string; summary: string; accepted?: boolean } | null;
  model_id: string; installed: boolean; gated: boolean; origin: 'builtin' | 'custom'; featured?: boolean;
  conditioning?: string | null; supports_init_image?: boolean;
  components: BundleComponent[];
};

/** What can be searched for on Hugging Face, in the desktop app's words. */
export const DISCOVER_ENGINES = [
  { id: 'llama.cpp', label: 'GGUF', blurb: 'GGUF chat models for llama.cpp' },
  { id: 'mlx-lm', label: 'MLX · text', blurb: 'MLX chat models for Apple silicon' },
  { id: 'mlx-vlm', label: 'MLX · vision', blurb: 'MLX vision models for Apple silicon' },
  { id: 'vllm-omni', label: 'Voice · vLLM-Omni', blurb: 'Full-duplex voice checkpoints' },
  { id: 'fish-mlx', label: 'Voice · Fish MLX', blurb: 'Experimental voice on Apple silicon' },
  { id: 'streaming-asr', label: 'Streaming ASR', blurb: 'Streaming speech recognition' },
  { id: 'whisper.cpp', label: 'Speech to text', blurb: 'Whisper speech-to-text weights for whisper.cpp' },
  { id: 'stable-diffusion.cpp', label: 'Images and video', blurb: 'Image and video models for stable-diffusion.cpp' },
] as const;
export type DiscoverEngine = typeof DISCOVER_ENGINES[number]['id'];

/** MLX runs on Apple silicon only, so other hosts are not offered it. */
export function discoverEngines(hardware: HostHardware | null, voice = false) {
  const apple = hardware?.os === 'macos' && hardware.architecture === 'aarch64';
  return DISCOVER_ENGINES.filter(({ id }) => {
    if (id === 'fish-mlx') return voice && apple;
    if (id === 'vllm-omni' || id === 'streaming-asr') return voice;
    return apple || !id.startsWith('mlx');
  });
}

export const defaultDiscoverEngine = (hardware: HostHardware | null): DiscoverEngine =>
  hardware?.os === 'macos' && hardware.architecture === 'aarch64' ? 'mlx-lm' : 'llama.cpp';

export function modelEngine(model: Pick<HostModel, 'id' | 'engine' | 'owned_by'>): string {
  if (model.engine) return model.engine;
  if (model.id.startsWith('sdcpp-image:') || model.id.startsWith('sdcpp-video:')) return 'stable-diffusion.cpp';
  if (model.id.startsWith('vllm-omni:')) return 'vllm-omni';
  if (model.id.startsWith('fish-mlx:')) return 'fish-mlx';
  if (model.id.startsWith('whisper:')) return 'whisper.cpp';
  if (model.id.startsWith('streaming-asr:')) return 'streaming-asr';
  if (model.id.startsWith('remote:')) return 'remote';
  return (model.owned_by ?? '').replace(/^brazier:/, '');
}

const ENGINE_LABELS: Record<string, string> = {
  'mlx-lm': 'MLX · text', 'mlx-vlm': 'MLX · vision', 'llama.cpp': 'GGUF', 'whisper.cpp': 'ASR · whisper',
  'streaming-asr': 'ASR · streaming', 'stable-diffusion.cpp': 'Gen · sd.cpp', 'vllm-omni': 'Voice · vLLM-Omni', 'fish-mlx': 'Voice · Fish MLX', remote: 'Remote', apple: 'Built in',
};
export const engineLabel = (engine: string) => ENGINE_LABELS[engine] ?? engine;

/** A model id without the prefix that says which library it sits in. */
export function modelLibraryKey(id: string): string {
  if (id.startsWith('remote:')) {
    const rest = id.slice('remote:'.length);
    return rest.includes('/') ? rest.slice(rest.indexOf('/') + 1) : rest;
  }
  return id.replace(/^(?:gguf-ext|mlx-vlm-ext|mlx-ext):\d+:/, '')
    .replace(/^(?:gguf|mlx-vlm|mlx|sdcpp-image|sdcpp-video|vllm-omni|fish-mlx|whisper|streaming-asr):/, '');
}

const withoutShard = (name: string) => name.replace(/-\d{1,5}-of-\d{1,5}(?=\.gguf$)/i, '');

/** The name and the folder or repository a library entry is shown under. */
export function modelName(model: Pick<HostModel, 'id'>): { name: string; repo: string } {
  const parts = modelLibraryKey(model.id).split('/');
  return { name: withoutShard(parts.at(-1) ?? model.id), repo: parts.slice(0, -1).join('/') };
}

export const isRemoteModel = (model: HostModel) => model.id.startsWith('remote:') || model.engine === 'remote';

/** What sets a model apart in the list, in a few words. */
export const chatModelDetail = (entry: HostModel) => [
  isRemoteModel(entry) ? 'Remote' : engineLabel(modelEngine(entry)),
  /^remote:([^/]+)\//.exec(entry.id)?.[1],
  entry.capabilities?.input_modalities?.includes('image') ? 'Sees images' : '', entry.capabilities?.tools ? 'Uses tools' : '',
].filter(Boolean).join('  ·  ') || undefined;
/** In a folder the host was pointed at, rather than downloaded by Brazier. */
export const isExternalModel = (model: HostModel) => /^(?:gguf|mlx|mlx-vlm)-ext:/.test(model.id);

function folderKey(model: HostModel): string | null {
  const match = /^(gguf-ext:\d+|gguf):(.*)$/.exec(model.id);
  if (!match) return null;
  return `${match[1]}:${match[2].includes('/') ? match[2].slice(0, match[2].lastIndexOf('/')) : ''}`;
}

const footprint = (model: HostModel) =>
  (model.size_bytes ?? 0) + (model.projectors ?? []).reduce((total, projector) => total + projector.size_bytes, 0);

/** Bytes on disk, counting a projector shared by a folder's models once. */
export function libraryDiskBytes(models: readonly HostModel[]): number {
  const seen = new Set<string>();
  let total = 0;
  for (const model of models) {
    total += model.size_bytes ?? 0;
    const folder = folderKey(model);
    for (const projector of folder ? model.projectors ?? [] : []) {
      const key = `${folder}/${projector.name}`;
      if (seen.has(key)) continue;
      seen.add(key);
      total += projector.size_bytes;
    }
  }
  return total;
}

export type LibrarySort = 'largest' | 'smallest' | 'name';
export const LIBRARY_SORTS: readonly (readonly [LibrarySort, string])[] =
  [['largest', 'Largest'], ['smallest', 'Smallest'], ['name', 'Name']];

/** The models matching what was typed, in the chosen order. */
export function selectLibrary(models: readonly HostModel[], query: string, sort: LibrarySort): HostModel[] {
  const needle = query.trim().toLowerCase();
  const byName = (left: HostModel, right: HostModel) => friendlyName(left.id).localeCompare(friendlyName(right.id));
  return models.filter((model) => !needle || [
    model.id, friendlyName(model.id), model.library_label, model.engine, model.repo_id, ...(model.projectors ?? []).map(({ name }) => name),
  ].filter(Boolean).join(' ').toLowerCase().includes(needle)).sort((left, right) => sort === 'name' ? byName(left, right)
    : ((sort === 'largest' ? footprint(right) - footprint(left) : footprint(left) - footprint(right)) || byName(left, right)));
}

/** What a model can do, as the desktop library tags it. */
export function capabilityTags(model: HostModel): string[] {
  const engine = modelEngine(model);
  const caps = model.capabilities;
  const inputs = caps?.input_modalities ?? [];
  const speech = engine === 'whisper.cpp' || engine === 'streaming-asr';
  return [
    engine === 'whisper.cpp' ? 'batch ASR' : '', engine === 'streaming-asr' ? 'streaming ASR' : '',
    caps?.audio_input === 'native' ? 'native audio' : '', inputs.includes('image') ? 'vision' : '',
    inputs.includes('audio') && !speech && caps?.audio_input !== 'native' ? 'audio' : '',
    caps?.tools ? 'tools' : '', caps?.reasoning ? 'reasoning' : '',
  ].filter(Boolean);
}

/** What deleting a model takes from the host's disk. */
export function deleteWarning(model: HostModel, hostName: string): string {
  // An MLX model is a folder, and everything in it goes.
  if (/^mlx(?:-vlm)?-ext:/.test(model.id)) {
    return `This deletes the model\u2019s whole folder from ${hostName}\u2019s disk, with anything else kept in it. Brazier did not download it.`;
  }
  if (isExternalModel(model)) return `This deletes the file from ${hostName}\u2019s disk. Brazier did not download it.`;
  if (model.id.startsWith('gguf:')) return `This deletes the model from ${hostName}\u2019s disk, with all its shards and an orphaned projector.`;
  if (/^(?:mlx|mlx-vlm|streaming-asr|sdcpp-image|sdcpp-video|vllm-omni|fish-mlx):/.test(model.id)) {
    return `This deletes the model\u2019s folder from ${hostName}\u2019s disk.`;
  }
  return `This deletes the model from ${hostName}\u2019s disk.`;
}

/** One downloadable quantisation of a repository. A split GGUF is several files and one choice. */
export type Quant = { key: string; name: string; files: HubFile[]; size: number | null; projector: boolean };

export function groupQuants(files: readonly HubFile[]): Quant[] {
  const groups = new Map<string, HubFile[]>();
  for (const file of files) {
    const key = withoutShard(file.path);
    groups.set(key, [...groups.get(key) ?? [], file]);
  }
  return [...groups].map(([key, group]) => {
    // llama.cpp finds a split model's other files from the first one's name, so that one is fetched first.
    const sorted = [...group].sort((left, right) => left.path.localeCompare(right.path));
    const name = key.split('/').at(-1) ?? key;
    return {
      key, name, files: sorted, projector: /mmproj/i.test(name),
      size: sorted.some((file) => file.size == null) ? null : sorted.reduce((total, file) => total + (file.size ?? 0), 0),
    };
  });
}

export type Fit = 'gpu' | 'offload' | 'system' | 'none' | 'unknown';
export const FIT_LABELS: Record<Fit, string> = {
  gpu: 'Fits in GPU memory', offload: 'Fits with staged offload', system: 'Fits in system memory',
  none: 'Likely too large for the host', unknown: '',
};

/** Whether a weight file fits the host, leaving room for the context cache and the rest of the machine. */
export function fit(bytes: number | null | undefined, hardware: HostHardware | null, residentBytes = bytes): Fit {
  if (bytes == null || !hardware) return 'unknown';
  const gpu = hardware.gpu_offload_memory_bytes ?? hardware.vram_bytes;
  const system = hardware.memory_bytes;
  if (gpu != null) {
    if (bytes <= gpu * 0.7) return 'gpu';
    if (system != null && ((residentBytes != null && residentBytes <= gpu * 0.7) || bytes <= system * 0.6)) return 'offload';
    return 'none';
  }
  // A separate GPU whose memory cannot be read is not judged against system memory.
  if (hardware.os !== 'macos' && hardware.gpu && !hardware.amd_apu && !hardware.intel_igpu) return 'unknown';
  if (system == null) return 'unknown';
  return bytes <= system * 0.6 ? 'system' : 'none';
}

/** Model downloads only: knowledge archives and runtime builds have their own screens. */
export const isModelJob = (job: DownloadJob) => !['wikipedia', 'knowledge', 'runtime-build'].includes(job.kind);
export const jobIsOpen = (job: DownloadJob) => ['pending', 'downloading', 'paused'].includes(job.status);

/** An idle poll shouldn't rebuild the library and every visible download card. */
export function sameDownloads(current: readonly DownloadJob[], next: readonly DownloadJob[]) {
  return current.length === next.length && current.every((job, index) => {
    const other = next[index];
    return job.id === other.id && job.kind === other.kind && job.repo_id === other.repo_id &&
      job.filename === other.filename && job.download_group === other.download_group &&
      job.status === other.status && job.error === other.error && job.label === other.label &&
      job.bytes_downloaded === other.bytes_downloaded && job.total_bytes === other.total_bytes;
  });
}

/** Prevent queuing a second copy of a snapshot or any part of a split model. */
export function downloadPending(jobs: readonly DownloadJob[], repo: string, quant?: Quant) {
  return jobs.some(job => job.repo_id === repo && isModelJob(job) && jobIsOpen(job) &&
    (!quant || quant.files.some(file => file.path === job.filename)));
}

export function jobTitle(job: DownloadJob): string {
  return job.label || withoutShard(job.filename.split('/').at(-1) ?? '') || job.repo_id;
}

export function jobStatus(job: DownloadJob, format: (bytes: number) => string): string {
  switch (job.status) {
    case 'paused': return 'Paused. It resumes where it left off.';
    case 'pending': return 'Waiting in queue';
    case 'failed': return job.error || 'Failed';
    case 'cancelled': return 'Cancelled';
    case 'completed': return 'Done';
    default: return `Downloading ${format(job.bytes_downloaded ?? 0)}${job.total_bytes ? ` of ${format(job.total_bytes)}` : ''}`;
  }
}

export function jobPercent(job: DownloadJob): number {
  return job.total_bytes ? Math.max(0, Math.min(100, Math.round(((job.bytes_downloaded ?? 0) / job.total_bytes) * 100))) : 0;
}

export const CATEGORY_LABELS: Record<RecommendationCategory, string> = {
  text: 'Chat', agent: 'Agent', image: 'Image generation', video: 'Video generation', computer_use: 'Computer use',
};
export const CATEGORY_BLURBS: Record<RecommendationCategory, string> = {
  text: 'Conversation, writing, and questions.', agent: 'Edits files and runs commands in a folder you choose.',
  image: 'Makes images from a prompt.', video: 'Makes short clips from a prompt.',
  computer_use: 'Operates a browser or desktop from screenshots.',
};

export type RepoCard = { categories: RecommendationCategory[]; entry: RepoRecommendation };

/** The chat, agent and computer-use recommendations, with one card when chat and agent share a model. */
export function repoCards(recommendations: Recommendations): RepoCard[] {
  const { text, agent, computer_use: computer } = recommendations.categories;
  const agents = recommendations.agent_options?.length ? recommendations.agent_options : agent ? [agent] : [];
  const shared = !!text && !!agents[0] && text.id === agents[0].id && text.repo_id === agents[0].repo_id;
  return [
    ...(shared ? [{ categories: ['text', 'agent'] as RecommendationCategory[], entry: text }] : [
      ...(text ? [{ categories: ['text'] as RecommendationCategory[], entry: text }] : []),
      ...agents.map((entry) => ({ categories: ['agent'] as RecommendationCategory[], entry })),
    ]),
    ...(computer ? [{ categories: ['computer_use'] as RecommendationCategory[], entry: computer }] : []),
  ];
}

/** What the host is asked to install for a recommended chat or agent model. */
export function setupRequest({ categories, entry }: RepoCard): SetupRequest {
  return {
    recommendation_id: entry.id, categories, required_bytes: entry.bytes ?? 0,
    ...(entry.runtime_build ? { build: { ...entry.runtime_build, jobs: 0 } } : {}),
    works: [...entry.files ?? [], ...entry.companion_files ?? [], ...entry.draft_files ?? []].map((filename) => ({
      kind: 'gguf' as const, repo_id: entry.repo_id, filename, revision: 'main', engine: 'llama.cpp' as const,
    })),
  };
}

/** The bundle with the chosen size of each component, renamed when that makes it a different model. */
export function resolveBundle(bundle: Bundle, choices: Readonly<Record<number, string>>): Bundle {
  const picked: string[] = [];
  const components = bundle.components.map((component, index) => {
    const variant = component.variants?.find(({ label }) => label === choices[index]);
    if (!variant) return component;
    if (!variant.in_place) picked.push(variant.label);
    return {
      ...component, repo_id: variant.repo_id || component.repo_id, flag: variant.flag ?? component.flag,
      path: variant.path, approx_bytes: variant.approx_bytes ?? component.approx_bytes,
    };
  });
  if (!picked.length) return { ...bundle, components };
  const slug = picked.join('-').toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-|-$/g, '');
  return { ...bundle, id: `${bundle.id}-${slug}`, key: `${bundle.key}-${slug}`, components };
}

/** The sizes a recommendation names, as choices for `resolveBundle`. */
export function variantChoices(bundle: Bundle, variant: string | null | undefined): Record<number, string> {
  if (!variant) return {};
  return Object.fromEntries(bundle.components.flatMap((component, index) =>
    component.variants?.some(({ label }) => label === variant) ? [[index, variant]] : []));
}

/** Whether the size a recommendation names is already on the host. Another size installed is a different model. */
export function variantInstalled(
  bundles: readonly Bundle[], models: readonly HostModel[], bundle: Bundle, choices: Readonly<Record<number, string>>,
): boolean {
  const wanted = resolveBundle(bundle, choices);
  if (wanted.id === bundle.id) return bundle.installed;
  // A size of a built-in bundle is not a catalog entry of its own, so the library is asked for the model it installs as.
  const modelId = `sdcpp-${bundle.modality}:${wanted.key}`;
  return bundles.some((entry) => entry.id === wanted.id && entry.installed) || models.some(({ id }) => id === modelId);
}

export const bundleBytes = (bundle: Bundle) =>
  bundle.components.reduce((total, component) => total + (component.approx_bytes ?? 0), 0);

/** Why a phone cannot manage the host's models, and what to do about it. */
export function managementNotice(hostName: string): string {
  return `This phone is paired with ${hostName} without host management, so it can use the models there but not download, ` +
    'remove or configure them. In the desktop app on the host, open Manage → Connections, create a pairing with the ' +
    'management scope ticked, then pair this phone again.';
}

/** Only group files explicitly queued together. Preserve per-file recovery controls. */
export function downloadGroups(jobs: DownloadJob[]) {
  const groups = new Map<string, DownloadJob[]>();
  for (const job of jobs) {
    const key = job.download_group ? 'group:' + job.download_group : 'job:' + job.id;
    const list = groups.get(key) ?? [];
    list.push(job);
    groups.set(key, list);
  }
  return [...groups.values()];
}

/** The model a transfer brings, named by its weights rather than a projector queued with them. */
export function transferTitle(jobs: DownloadJob[]): string {
  const job = jobs.find(({ filename }) => !/mmproj/i.test(filename)) ?? jobs[0];
  // The host labels a plain file download with its file name.
  if (job.label && !/\.gguf$/i.test(job.label)) return job.label;
  return /\.gguf$/i.test(job.filename) && !/mmproj/i.test(job.filename)
    ? friendlyName(`gguf:${job.repo_id}/${job.filename}`) : jobTitle(job);
}

export function transferLabel(jobs: DownloadJob[]) {
  const total = jobs.reduce((sum, job) => sum + (job.total_bytes ?? 0), 0);
  const bytes = jobs.reduce((sum, job) => sum + (job.bytes_downloaded || 0), 0);
  const progress = jobs.every(({ status }) => status === 'completed') ? ' · Done' : total && jobs.every(j => j.total_bytes) ? ' · ' + Math.min(100, Math.floor(bytes * 100 / total)) + '%' : '';
  return transferTitle(jobs) + (jobs.length > 1 ? ' · ' + jobs.length + ' files' : '') + progress;
}

// This ID correlates independent queue requests. It grants no access.
export function downloadGroupId() {
  return 'xxxxxxxx-xxxx-4xxx-yxxx-xxxxxxxxxxxx'.replace(/[xy]/g, ch => {
    const n = Math.floor(Math.random() * 16);
    return (ch === 'x' ? n : (n & 3) | 8).toString(16);
  });
}
