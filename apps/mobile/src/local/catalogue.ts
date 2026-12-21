import { modelChoices, type ModelChoice, type RepoFile, type RuntimeId, type VideoFamily } from './huggingface.ts';
import { IMAGE_WORKING, memoryBudget, memoryNeeded, VIDEO_WORKING, type DeviceMemory } from './memory.ts';
import { modelId, type InstalledModel } from './models.ts';
import { friendlyName } from '../modelNames.ts';

/**
 * A model the app suggests. `entry` is the file to download, or '' for a whole MLX repository. `size` is the
 * download in bytes. `rank` orders models of one kind by how good their answers or images are; it is a
 * judgement, higher is better. `scripts/verify-catalogue.ts` checks every entry against Hugging Face.
 *
 * A video model is several files, some from other repositories (`parts`, each with its size): `size` is then
 * the whole download, and `peak` the bytes of the weights in memory together, since its stages load in turn.
 */
export type CatalogueEntry = {
  id: string; kind: 'chat' | 'image' | 'video'; runtime: Exclude<RuntimeId, 'apple'>; slug: string; entry: string;
  name: string; detail: string; description: string; size: number; rank: number;
  /** The licence's name when it is not an open one; `scripts/verify-catalogue.ts` checks it against the model card. */
  terms?: string;
  video?: VideoFamily; parts?: readonly Required<RepoFile>[]; peak?: number;
};

// Families published under terms that limit use. Everything else in the catalogue is Apache 2.0 or MIT.
const restrictedTerms: [RegExp, string][] = [
  [/(^|\/)LFM/i, 'LFM Open License 1.0'], [/SD-Turbo/i, 'Stability AI Community License'],
  [/stable-diffusion-v1-5/i, 'CreativeML OpenRAIL-M'], [/gemma-3/i, 'Gemma Terms of Use'],
  // Google publishes Gemma 4 under Apache 2.0, but these conversions' cards state the Gemma terms, which is what a download shows.
  [/mlx-community\/gemma-4/i, 'Gemma Terms of Use'],
];
const terms = (slug: string) => restrictedTerms.find(([pattern]) => pattern.test(slug))?.[1];

const gguf = (id: string, slug: string, entry: string, name: string, parameters: string, size: number, rank: number,
  description: string): CatalogueEntry => ({
  id, kind: 'chat', runtime: 'llama.cpp', slug, entry, name, size, rank, description, terms: terms(slug),
  detail: `${parameters}  ·  ${/-(Q\d\w*)\.gguf$/.exec(entry)?.[1] ?? 'GGUF'}`,
});
// An MLX build ranks just under the GGUF of the same model, which is the path this app exercises most.
const mlx = (id: string, slug: string, name: string, parameters: string, size: number, rank: number,
  description: string): CatalogueEntry => ({
  id, kind: 'chat', runtime: 'mlx', slug, entry: '', name, size, rank: rank - 0.5, description, terms: terms(slug),
  detail: `${parameters}  ·  4-bit`,
});
const image = (id: string, slug: string, entry: string, name: string, detail: string, size: number, rank: number,
  description: string): CatalogueEntry => ({ id, kind: 'image', runtime: 'sd.cpp', slug, entry, name, detail, size, rank, description, terms: terms(slug) });
const part = (slug: string, path: string, size: number): Required<RepoFile> => ({ slug, path, size });
// `terms` is the most limiting licence among the files.
const video = (id: string, family: VideoFamily, slug: string, entry: string, own: number, parts: Required<RepoFile>[], peak: number,
  name: string, detail: string, rank: number, licence: string | undefined, description: string): CatalogueEntry => ({
  id, kind: 'video', runtime: 'sd.cpp', video: family, slug, entry, parts, peak, name, detail, rank, description, terms: licence,
  size: parts.reduce((total, file) => total + file.size, own),
});

/** To add a model: add a line here, then run `pnpm --filter @brazier/mobile catalogue:verify`. */
export const catalogue: readonly CatalogueEntry[] = [
  gguf('qwen3.5-9b', 'unsloth/Qwen3.5-9B-GGUF', 'Qwen3.5-9B-Q4_K_M.gguf', 'Qwen3.5 9B', '9B', 5_680_522_464, 90,
    'The strongest pick: better reasoning and writing, for devices with plenty of memory. Slower to reply.'),
  gguf('ornith-1.5-9b', 'ornith-ai/Ornith-1.5-9B-GGUF', 'Ornith-1.5-9B-Q4_K_M.gguf', 'Ornith 1.5 9B', '9B', 5_780_090_816, 88,
    'Qwen3.5 9B trained further for multi-step problem solving and tool use. For devices with plenty of memory.'),
  gguf('gemma-4-e4b', 'unsloth/gemma-4-E4B-it-GGUF', 'gemma-4-E4B-it-Q4_K_M.gguf', 'Gemma 4 E4B', 'E4B', 4_977_171_584, 86,
    'Google\'s current on-device model: natural writing and solid reasoning. A large download for its speed.'),
  gguf('lfm2.5-8b-a1b', 'LiquidAI/LFM2.5-8B-A1B-GGUF', 'LFM2.5-8B-A1B-Q4_K_M.gguf', 'LFM2.5 8B A1B', '8B', 5_155_564_768, 82,
    'Liquid AI\'s mixture-of-experts model: the knowledge of a large model at the speed of a small one.'),
  gguf('qwen3.5-4b', 'unsloth/Qwen3.5-4B-GGUF', 'Qwen3.5-4B-Q4_K_M.gguf', 'Qwen3.5 4B', '4B', 2_740_937_888, 80,
    'Capable all-rounder with step-by-step thinking, in about 200 languages.'),
  gguf('gemma-4-e2b', 'unsloth/gemma-4-E2B-it-GGUF', 'gemma-4-E2B-it-Q4_K_M.gguf', 'Gemma 4 E2B', 'E2B', 3_106_738_272, 76,
    'The smaller Gemma 4: friendly, direct answers at the speed of a 2B model.'),
  gguf('ternary-bonsai-2-9b', 'prism-ml/Ternary-Bonsai-2-9B-gguf', 'Ternary-Bonsai-2-9B-Q2_0.gguf', 'Ternary Bonsai 2 9B', '9B', 2_556_640_128, 74,
    'Ternary weights: a 9B model in the space of a 4B one. Slower to reply than models of the same download size.'),
  gguf('phi-4-mini', 'unsloth/Phi-4-mini-instruct-GGUF', 'Phi-4-mini-instruct-Q4_K_M.gguf', 'Phi-4 mini', '3.8B', 2_491_874_272, 68,
    'Microsoft\'s compact model: strong at maths, logic and structured answers.'),
  gguf('granite-4.2-3b', 'ibm-granite/granite-4.2-3b-GGUF', 'granite-4.2-3b-Q4_K_M.gguf', 'Granite 4.2 3B', '3B', 2_244_011_552, 66,
    'IBM\'s model: dependable summaries, extraction and tool calls.'),
  gguf('ternary-bonsai-2-4b', 'prism-ml/Ternary-Bonsai-2-4B-gguf', 'Ternary-Bonsai-2-4B-Q2_0.gguf', 'Ternary Bonsai 2 4B', '4B', 1_212_103_520, 62,
    'Ternary weights: a 4B model in 1.2 GB, for phones that cannot fit Qwen3.5 4B.'),
  gguf('lfm2.5-2.6b', 'LiquidAI/LFM2.5-2.6B-GGUF', 'LFM2.5-2.6B-Q4_K_M.gguf', 'LFM2.5 2.6B', '2.6B', 1_674_455_040, 60,
    'Liquid AI\'s mid-size phone model: quick replies with better answers than the 1.2B.'),
  gguf('qwen3.5-2b', 'unsloth/Qwen3.5-2B-GGUF', 'Qwen3.5-2B-Q4_K_M.gguf', 'Qwen3.5 2B', '2B', 1_280_835_840, 56,
    'Small thinking model that stays quick; a good fit for most phones.'),
  gguf('ternary-bonsai-2-2b', 'prism-ml/Ternary-Bonsai-2-2B-gguf', 'Ternary-Bonsai-2-2B-Q2_0.gguf', 'Ternary Bonsai 2 2B', '2B', 546_689_504, 48,
    'Ternary weights: a 2B model in about half a gigabyte, for phones short on memory.'),
  gguf('lfm2.5-1.2b', 'LiquidAI/LFM2.5-1.2B-Instruct-GGUF', 'LFM2.5-1.2B-Instruct-Q4_K_M.gguf', 'LFM2.5 1.2B', '1.2B', 730_895_168, 46,
    'Liquid AI\'s model built for phones: very fast replies for its quality.'),
  gguf('gemma-3-1b', 'unsloth/gemma-3-1b-it-GGUF', 'gemma-3-1b-it-Q4_K_M.gguf', 'Gemma 3 1B', '1B', 806_058_272, 42,
    'Tiny Google model for short questions and simple rewriting.'),
  gguf('qwen3.5-0.8b', 'unsloth/Qwen3.5-0.8B-GGUF', 'Qwen3.5-0.8B-Q4_K_M.gguf', 'Qwen3.5 0.8B', '0.8B', 532_517_120, 36,
    'Very small thinking model for phones short on memory or storage.'),
  gguf('lfm2.5-350m', 'LiquidAI/LFM2.5-350M-GGUF', 'LFM2.5-350M-Q4_K_M.gguf', 'LFM2.5 350M', '350M', 229_312_224, 20,
    'The smallest download; runs anywhere, for the simplest tasks.'),

  mlx('mlx-gemma-4-e4b', 'mlx-community/gemma-4-E4B-it-4bit', 'Gemma 4 E4B (MLX)', 'E4B', 5_179_239_349, 86,
    'Google\'s current on-device model on Apple\'s MLX: natural writing and solid reasoning.'),
  mlx('mlx-qwen3.5-4b', 'mlx-community/Qwen3.5-4B-4bit', 'Qwen3.5 4B (MLX)', '4B', 3_061_129_077, 80,
    'Capable all-rounder with step-by-step thinking on Apple\'s MLX.'),
  mlx('mlx-gemma-4-e2b', 'mlx-community/gemma-4-E2B-it-4bit', 'Gemma 4 E2B (MLX)', 'E2B', 3_583_086_498, 76,
    'The smaller Gemma 4 on Apple\'s MLX: friendly, direct answers.'),
  mlx('mlx-qwen3.5-2b', 'mlx-community/Qwen3.5-2B-4bit', 'Qwen3.5 2B (MLX)', '2B', 1_749_079_691, 56,
    'Small thinking model on Apple\'s MLX that stays quick.'),
  mlx('mlx-lfm2.5-1.2b', 'mlx-community/LFM2.5-1.2B-Instruct-4bit', 'LFM2.5 1.2B (MLX)', '1.2B', 663_393_252, 46,
    'Liquid AI\'s phone model on Apple\'s MLX: very fast replies for its quality.'),
  mlx('mlx-gemma-3-1b', 'mlx-community/gemma-3-1b-it-qat-4bit', 'Gemma 3 1B (MLX)', '1B', 771_860_249, 42,
    'Tiny Google model on Apple\'s MLX for short questions and simple rewriting.'),
  mlx('mlx-qwen3.5-0.8b', 'mlx-community/Qwen3.5-0.8B-4bit', 'Qwen3.5 0.8B (MLX)', '0.8B', 652_027_143, 36,
    'Very small thinking model on Apple\'s MLX for phones short on memory or storage.'),

  image('sd-turbo', 'Green-Sky/SD-Turbo-GGUF', 'sd_turbo-f16-q8_0.gguf', 'SD-Turbo', '512×512  ·  4 steps', 2_023_745_376, 60,
    'Fastest: a usable image in a few steps. Best first choice on a phone.'),
  image('sd-1.5', 'second-state/stable-diffusion-v1-5-GGUF', 'stable-diffusion-v1-5-pruned-emaonly-Q8_0.gguf', 'Stable Diffusion 1.5',
    '512×512  ·  20 steps', 1_763_578_176, 40, 'The classic general-purpose model and the smaller download; follows negative prompts, but takes several times longer.'),

  // `peak`: the denoiser with the motion module (1398.81 + 800.63 MiB as stable-diffusion.cpp loads them).
  video('animatediff-sd15', 'animatediff', 'conrevo/AnimateDiff-A1111', 'motion_module/mm_sd15_v3.safetensors', 836_618_008,
    [part('second-state/stable-diffusion-v1-5-GGUF', 'stable-diffusion-v1-5-pruned-emaonly-Q8_0.gguf', 1_763_578_176)], 2_306_281_000,
    'AnimateDiff (SD 1.5)', '384×384  ·  16 frames  ·  20 steps', 60, 'CreativeML OpenRAIL-M',
    'Stable Diffusion 1.5 with a motion module: a two-second looping clip. The quicker of the two video models.'),
  // `peak`: the text encoder, the largest of the three stages (2720 MiB loaded).
  video('wan2.1-t2v-1.3b', 'wan', 'samuelchristlie/Wan2.1-T2V-1.3B-GGUF', 'Wan2.1-T2V-1.3B-Q4_0.gguf', 865_581_280,
    [part('city96/umt5-xxl-encoder-gguf', 'umt5-xxl-encoder-Q3_K_S.gguf', 2_858_489_696),
      part('Comfy-Org/Wan-2.1', 'split_files/vae/wan_2.1_vae.safetensors', 253_815_318)], 2_852_127_000,
    'Wan 2.1 T2V 1.3B', '384×384  ·  17 frames  ·  20 steps', 40, undefined,
    'A model made for video: better motion and prompt following, but a larger download and much slower.'),
];

/** `tight` loads but leaves little room; `unknown` when the device does not say how much memory it has. */
export type Fit = 'fits' | 'tight' | 'too-large' | 'unknown';

// A model that needs more than this share of the budget is offered, but not as the best pick.
const HEADROOM = 0.85;
// Without a memory figure the best pick stays small enough for a phone with 4 GB.
const UNKNOWN_BEST = 1.0e9;

/** How a model of `size` bytes on disk sits in this device's memory, by the same estimate as the load warning. */
export function memoryFit(size: number, memory: DeviceMemory, context?: number | null): Fit {
  const budget = memoryBudget(memory);
  if (budget === null) return 'unknown';
  const needed = memoryNeeded(size, context);
  return needed > budget ? 'too-large' : needed > budget * HEADROOM ? 'tight' : 'fits';
}

/** The working memory to assume for a download that is not on the device yet. */
export const choiceContext = (runtime: RuntimeId, video = false): number | undefined =>
  runtime !== 'sd.cpp' ? undefined : video ? VIDEO_WORKING : IMAGE_WORKING;

/** How a download sits in this device's memory: by its largest stage when its stages load in turn. */
export const choiceFit = (choice: Pick<ModelChoice, 'runtime' | 'size' | 'video' | 'peak'>, memory: DeviceMemory): Fit =>
  memoryFit(choice.peak ?? choice.size, memory, choiceContext(choice.runtime, !!choice.video));

/** `video`: whether this build can make videos; without it video models are not offered. */
export type DeviceFacts = {
  runtimes: readonly RuntimeId[]; memory: DeviceMemory; free: number; installed?: readonly string[]; video?: boolean;
};
export type Recommendation = { entry: CatalogueEntry; modelId: string; fit: Fit; space: boolean; installed: boolean; best: boolean };

/**
 * The catalogue for this device: only models a usable runtime can load, the ones that fit first and the
 * better ones before the smaller ones, then the ones that are too large, smallest first. One model of each
 * kind is the best pick: the highest ranked that fits with room to spare and that there is storage for.
 */
export function recommend(entries: readonly CatalogueEntry[], device: DeviceFacts): Recommendation[] {
  const all = entries.filter(({ runtime, kind }) => device.runtimes.includes(runtime) && (kind !== 'video' || device.video)).map((entry): Recommendation => {
    const id = modelId(entry.slug, entry);
    const installed = device.installed?.includes(id) ?? false;
    return {
      entry, modelId: id, installed, best: false,
      fit: choiceFit(entry, device.memory), space: installed || entry.size <= device.free,
    };
  });
  const usable = (item: Recommendation) => item.fit !== 'too-large';
  const order = (a: Recommendation, b: Recommendation) => Number(usable(b)) - Number(usable(a)) ||
    (usable(a) ? b.entry.rank - a.entry.rank : a.entry.size - b.entry.size);
  for (const kind of ['chat', 'image', 'video'] as const) {
    const candidates = all.filter((item) => item.entry.kind === kind && usable(item) && item.space).sort(order);
    const best = candidates.find((item) => item.fit === 'fits') ??
      candidates.find((item) => item.fit === 'unknown' && item.entry.size <= UNKNOWN_BEST) ??
      candidates.find((item) => item.fit === 'tight') ?? candidates.at(-1);
    if (best) best.best = true;
  }
  return all.sort((a, b) => Number(b.best) - Number(a.best) || order(a, b));
}

/** The catalogue entry among a repository's files, with the sizes Hugging Face reports now. */
export function catalogueChoice(entry: CatalogueEntry, files: readonly RepoFile[]): ModelChoice | null {
  if (entry.video) {
    const own = files.find(({ path }) => path === entry.entry);
    if (!own) return null;
    const all = [own, ...entry.parts ?? []];
    return {
      runtime: entry.runtime, entry: entry.entry, name: entry.name, files: all, video: entry.video, peak: entry.peak,
      size: all.reduce((total, file) => total + file.size, 0),
    };
  }
  return modelChoices(files, [entry.runtime], entry.kind === 'image')
    .find((choice) => choice.runtime === entry.runtime && choice.entry === entry.entry) ?? null;
}

const quantisationPattern = /(?:^|[-._])((?:i?q\d(?:_[a-z0-9]+)*)|f16|f32|bf16|fp16|fp32|\d(?:\.\d+)?bpw|\dbit)(?=[-._]|$)/gi;

/** The quantisation a file name states, such as Q4_K_M, or null. */
export function quantisation(name: string): string | null {
  const found = [...name.replace(/\.(gguf|safetensors)$/i, '').matchAll(quantisationPattern)].at(-1)?.[1];
  return found ? found.toUpperCase().replace('BPW', ' bpw').replace('BIT', '-bit') : null;
}

/**
 * The file to suggest in a repository: Q4_K_M, the usual balance of size and quality, when it fits; otherwise
 * the largest smaller file that does. Null when nothing fits or the repository has no Q4_K_M to measure against.
 */
export function suggestedChoice(choices: readonly ModelChoice[], memory: DeviceMemory, free: number): ModelChoice | null {
  const fits = (choice: ModelChoice) => choice.size <= free && choiceFit(choice, memory) !== 'too-large';
  const sized = choices.filter((choice) => choice.size > 0);
  if (sized.length === 1) return fits(sized[0]) ? sized[0] : null;
  const usual = sized.filter((choice) => quantisation(choice.name) === 'Q4_K_M').sort((a, b) => a.size - b.size)[0];
  if (!usual) return null;
  if (fits(usual)) return usual;
  return sized.filter((choice) => choice.size < usual.size && fits(choice)).sort((a, b) => b.size - a.size)[0] ?? null;
}

/** What to say about a download's fit, and whether it is a reason not to download: storage first, then memory. */
export function fitNote(fit: Fit, space: boolean): { text: string; problem: boolean } | null {
  if (!space) return { text: 'Not enough free space', problem: true };
  if (fit === 'too-large') return { text: 'Too large for this device\'s memory', problem: true };
  if (fit === 'tight') return { text: 'Fits, with little memory to spare', problem: false };
  return fit === 'fits' ? { text: 'Fits this device', problem: false } : null;
}

/** The name to show for a model on this device: its Recommended name, or one read from its file. */
export function installedName({ slug, entry, runtime }: Pick<InstalledModel, 'slug' | 'entry' | 'runtime'>): string {
  const label = catalogue.find((item) => item.slug === slug && item.entry === entry && item.runtime === runtime)?.name;
  // Image and video files keep their own names, as on the desktop: a dash there is often part of a version.
  if (runtime === 'sd.cpp') return label ?? (entry.split('/').at(-1) ?? entry).replace(/\.(gguf|safetensors)$/i, '');
  return friendlyName(runtime === 'mlx' ? `mlx:${slug}` : `gguf:${slug}/${entry}`, label);
}
