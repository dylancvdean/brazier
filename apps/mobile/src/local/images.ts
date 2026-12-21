import type { Model } from '../api.ts';
import type { ActiveGeneration, GenerateBody, GenerateResult } from '../media.ts';
import type { RuntimeId, VideoFamily } from './huggingface.ts';
import { installedName } from './catalogue.ts';
import type { InstalledModel } from './models.ts';

export type ImageRequest = {
  prompt: string; negative: string; width: number; height: number; steps: number; cfg: number; seed: number;
  /** Where the PNG, or the MP4 of a video, is written. */
  output: string;
  /** Set to make a video with the loaded video model. */
  video?: { frames: number; fps: number };
};
/** `stage` is the runtime's name for what it is doing; `total` is 0 when it cannot say how much there is. */
export type ImageProgress = { stage: string; completed: number; total: number };
export type ImageFile = { sha256: string; size: number; width: number; height: number; frames?: number; fps?: number };

/** One way of making images on this device. */
export type ImageRuntime = {
  id: RuntimeId;
  /** False when this build cannot run it; its models are then not offered. */
  available(): Promise<boolean>;
  /** Whether this build can also make videos. */
  video(): Promise<boolean>;
  load(model: InstalledModel): Promise<void>;
  /** Aborting `signal` stops the job, which then rejects with `ImageCancelled`. */
  generate(request: ImageRequest, signal: AbortSignal, onProgress: (progress: ImageProgress) => void): Promise<ImageFile>;
  unload(): Promise<void>;
};

export class ImageCancelled extends Error {
  // The wording the Generate screen recognises as a stop rather than a failure.
  /** True when the stop arrived with a native failure, so the model cannot be assumed still loaded. */
  readonly modelFailed: boolean;
  constructor(modelFailed = false) {
    super('Generation stopped by the user.');
    this.modelFailed = modelFailed;
  }
}

const prefixes = { image: 'sdcpp-image:', video: 'sdcpp-video:' } as const;
const modality = (model: Pick<InstalledModel, 'video'>) => model.video ? 'video' : 'image';
export const imageModelId = (model: Pick<InstalledModel, 'id' | 'video'>) => `${prefixes[modality(model)]}${model.id}`;

/**
 * Steps and guidance when the form leaves them blank. Distilled models (Turbo, LCM, Lightning, Hyper) are made
 * for a few steps without guidance; the name is the only sign of one.
 */
export function imageDefaults(name: string): { steps: number; cfg: number } {
  return /turbo|lcm|lightning|hyper/i.test(name) ? { steps: 4, cfg: 1 } : { steps: 20, cfg: 7 };
}

/** Sizes offered on a phone: memory and time grow with the area. */
export const imageSizes: readonly (readonly [number, number])[] = [[512, 512], [384, 384], [512, 768], [768, 512]];
/**
 * For video they grow with the frames as well. Every side is a multiple of 64, which suits both models.
 * Nothing smaller: AnimateDiff's motion module makes stripes and noise at 256×256.
 */
export const videoSizes: readonly (readonly [number, number])[] = [[384, 384], [512, 512]];

// What Wan's authors recommend leaving out of every clip; used when the form's negative prompt is blank.
const wanNegative = '色调艳丽，过曝，静态，细节模糊不清，字幕，风格，作品，画作，画面，静止，整体发灰，最差质量，低质量，JPEG压缩残留，丑陋的，残缺的，' +
  '多余的手指，画得不好的手部，画得不好的脸部，畸形的，毁容的，形态畸形的肢体，手指融合，静止不动的画面，杂乱的背景，三条腿，背景人很多，倒着走';

/**
 * A video model's settings when the form leaves them blank. AnimateDiff was trained on 16-frame clips and
 * loses its motion on other lengths; Wan takes 4n+1 frames at 16 a second.
 */
export function videoDefaults(family: VideoFamily): { steps: number; cfg: number; frames: number; fps: number; negative: string } {
  return family === 'wan' ? { steps: 20, cfg: 6, frames: 17, fps: 16, negative: wanNegative }
    : { steps: 20, cfg: 7.5, frames: 16, fps: 8, negative: '' };
}

/** The most frames a phone is asked for: memory and time grow with each. AnimateDiff's motion module knows 32 positions. */
const maxFrames = (family: VideoFamily) => family === 'wan' ? 33 : 32;

/** The nearest frame count the model can make. */
export function videoFrames(family: VideoFamily, asked: number | undefined): number {
  const frames = Math.min(Math.max(Math.round(asked ?? videoDefaults(family).frames), family === 'wan' ? 5 : 2), maxFrames(family));
  return family === 'wan' ? Math.round((frames - 1) / 4) * 4 + 1 : frames;
}

export type ImageEngine = {
  models(): Promise<Model[]>;
  generate(body: GenerateBody): Promise<GenerateResult>;
  active(): ActiveGeneration | null;
  /** True when a job was running and has been told to stop. */
  cancel(): boolean;
  /** Frees the loaded model; with an id, only if that model is the one loaded. Waits for a running job. */
  unload(modelId?: string): Promise<void>;
};

/**
 * Image and video generation on this device: one model loaded, one job at a time. `output` names the file for
 * a new image or video, `keep` files it under its hash, and `beforeLoad` makes room (the chat model is unloaded).
 */
export function imageEngine(runtime: ImageRuntime, deps: {
  installed(): Promise<InstalledModel[]>;
  output(): string;
  keep(output: string, file: ImageFile, mimeType: string): void;
  beforeLoad(): Promise<void>;
  now(): number;
  random(): number;
}): ImageEngine {
  let loaded: string | null = null;
  type Job = { state: Omit<ActiveGeneration, 'elapsed_secs'>; started: number; abort: AbortController };
  let job: Job | null = null;
  let last: Promise<unknown> = Promise.resolve();
  const settled = () => last.catch(() => undefined);

  async function run(body: GenerateBody, current: Job): Promise<GenerateResult> {
    const kind = body.model_id.startsWith(prefixes.video) ? 'video' : 'image';
    const id = body.model_id.startsWith(prefixes[kind]) ? body.model_id.slice(prefixes[kind].length) : '';
    const model = (await deps.installed())
      .find((candidate) => candidate.id === id && candidate.runtime === runtime.id && modality(candidate) === kind);
    if (!model) throw new Error(`This ${kind} model is not on this device. Add it in Models.`);
    if (!await runtime.available() || (model.video && !await runtime.video())) {
      throw new Error(`This build of the app cannot generate ${kind}s on this device.`);
    }
    if (loaded !== model.id) {
      await deps.beforeLoad();
      loaded = null;
      await runtime.unload().catch(() => undefined);
      if (current.abort.signal.aborted) throw new ImageCancelled();
      await runtime.load(model);
      loaded = model.id;
    }
    if (current.abort.signal.aborted) throw new ImageCancelled();
    const video = model.video ? videoDefaults(model.video) : null;
    const defaults = video ?? imageDefaults(model.name);
    const steps = body.steps ?? defaults.steps;
    const frames = model.video ? videoFrames(model.video, body.video_frames) : undefined;
    const seed = body.seed ?? Math.floor(deps.random() * 2_147_483_647);
    const output = deps.output();
    current.state = { ...current.state, total_steps: steps };
    const file = await runtime.generate({
      prompt: body.prompt, negative: body.negative_prompt || video?.negative || '', width: body.width, height: body.height,
      steps, cfg: defaults.cfg, seed, output, ...(video && frames ? { video: { frames, fps: video.fps } } : {}),
    }, current.abort.signal, ({ stage, completed, total }) => {
      if (stage !== 'sampling' || total <= 0) return;
      current.state = { ...current.state, current_step: Math.min(completed, total), total_steps: total };
        }).catch(async (error: unknown) => {
      // A model that failed mid-run may be in a bad state: drop it and load it again next time.
      if (!(error instanceof ImageCancelled) || error.modelFailed) {
        loaded = null;
        await runtime.unload().catch(() => undefined);
      }
      throw error;
    });
    const mimeType = video ? 'video/mp4' : 'image/png';
    deps.keep(output, file, mimeType);
    return {
      blob: { sha256: file.sha256, mime_type: mimeType, size_bytes: file.size },
      metadata: {
        width: file.width, height: file.height, steps, seed,
        ...(video ? { frames: file.frames ?? frames, fps: file.fps ?? video.fps } : {}),
      },
      engine: runtime.id,
    };
  }

  return {
    async models() {
      if (!await runtime.available()) return [];
      const videos = await runtime.video();
      return (await deps.installed()).filter((model) => model.runtime === runtime.id && (!model.video || videos))
        .map((model): Model => ({ id: imageModelId(model), name: installedName(model), engine: runtime.id }));
    },
    generate(body) {
      if (job) return Promise.reject(new Error('Another image or video is still being generated.'));
      const current: Job = {
        started: deps.now(), abort: new AbortController(),
        state: {
          id: String(deps.now()), modality: body.model_id.startsWith(prefixes.video) ? 'video' : 'image', model_id: body.model_id, prompt: body.prompt, origin: 'user',
          timeout_secs: 0, current_step: 0, total_steps: 0,
        },
      };
      job = current;
      const result = settled().then(() => run(body, current)).finally(() => { if (job === current) job = null; });
      last = result;
      return result;
    },
    active: () => job ? { ...job.state, elapsed_secs: Math.max(0, (deps.now() - job.started) / 1000) } : null,
    cancel() {
      if (!job) return false;
      job.abort.abort();
      return true;
    },
    unload(modelId) {
      const next = settled().then(async () => {
        if (!loaded || (modelId && loaded !== modelId)) return;
        loaded = null;
        await runtime.unload();
      });
      last = next;
      return next;
    },
  };
}
