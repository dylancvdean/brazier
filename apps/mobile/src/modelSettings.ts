/**
 * The fields of a model's saved settings on a host, as the desktop app's Configure dialog lays them out.
 * Kept as data so the screen, its validation and its tests read one description.
 */

export type ModelKind = 'text' | 'image' | 'video' | 'transcription' | 'voice';
export type LoraBinding = { adapter_id: string; path?: string | null; scale: number; enabled: boolean };
export type ControlNetBinding = {
  adapter_id: string; path?: string | null; strength: number; image_path?: string | null; cpu: boolean; enabled: boolean;
};
/** One model's overrides. A field left out follows the host's global setting. */
export type ModelProfile = { kind: ModelKind } & Record<string, unknown>;
export type Adapter = { id: string; kind: 'lora' | 'controlnet'; name: string; engines: string[] };

/** The host's global settings and hardware facts that say what an unset field resolves to. */
export type HostDefaults = {
  settings: {
    target?: string; context_size?: number; batch_size?: number; temperature?: number; top_p?: number;
    flash_attention?: boolean; kv_cache_type_k?: string; kv_cache_type_v?: string; max_tokens?: number | null;
  } | null;
  hardware: { amd_apu?: boolean; intel_igpu?: boolean; recommended_target?: string } | null;
};
export type FieldContext = { modelId: string; kind: ModelKind; engine: string; defaults: HostDefaults };

type Common = { key: string; label: string; hint?: string };
export type NumberField = Common & {
  type: 'number'; min?: number; max?: number; decimal?: boolean; inherited?: string | number;
};
export type TextField = Common & { type: 'text'; placeholder?: string; multiline?: boolean };
/** A list typed on one line: stop sequences by comma, engine arguments by space. */
export type ListField = Common & { type: 'list'; separator: 'comma' | 'space'; placeholder?: string; note?: string };
export type SelectField = Common & { type: 'select'; options: readonly string[]; numeric?: boolean; defaultLabel?: string };
/** Three answers, because "off" overrides the host's setting and "not set" follows it. */
export type ToggleField = Common & { type: 'toggle'; inherited?: boolean };
/** Fields whose choices come from the host. */
export type HostField = Common & { type: 'draft' | 'template' | 'subagent' | 'loras' | 'control_nets'; single?: boolean };
export type Field = NumberField | TextField | ListField | SelectField | ToggleField | HostField;
export type FieldGroup = { title: string; summary?: string; open?: boolean; fields: Field[]; note?: string };

export const KIND_BLURB: Record<ModelKind, string> = {
  text: 'Sampling applies to the next message. Loading settings restart the model.',
  image: 'Defaults for every image this model renders, here and from tool calls.',
  video: 'Defaults for every clip this model renders, here and from tool calls.',
  transcription: 'Applied whenever this model transcribes speech.',
  voice: 'Applied when a realtime voice session starts with this model.',
};

const KV_CACHE_TYPES = ['f32', 'f16', 'bf16', 'q8_0', 'q4_0', 'q4_1', 'iq4_nl', 'q5_0', 'q5_1'];
const SAMPLING_METHODS = [
  'euler', 'euler_a', 'heun', 'dpm2', 'dpm++2s_a', 'dpm++2m', 'dpm++2mv2', 'ipndm', 'ipndm_v', 'lcm', 'ddim_trailing', 'tcd',
];
const SCHEDULES = ['default', 'discrete', 'karras', 'exponential', 'ays', 'gits', 'smoothstep', 'sgm_uniform', 'simple'];
const INTEGRATED_GPU_VIDEO = { width: 512, height: 320, frames: 17, maxVram: 2 };

const number = (key: string, label: string, rest: Omit<NumberField, 'type' | 'key' | 'label'> = {}): NumberField =>
  ({ type: 'number', key, label, ...rest });
const toggle = (key: string, label: string, hint?: string, inherited?: boolean): ToggleField =>
  ({ type: 'toggle', key, label, ...(hint ? { hint } : {}), ...(inherited === undefined ? {} : { inherited }) });
const select = (key: string, label: string, options: readonly string[], rest: Partial<SelectField> = {}): SelectField =>
  ({ type: 'select', key, label, options, ...rest });
const text = (key: string, label: string, rest: Partial<TextField> = {}): TextField => ({ type: 'text', key, label, ...rest });

function engineArguments(engine: string): FieldGroup {
  return {
    title: 'Engine arguments', summary: 'Escape hatch',
    fields: [{
      type: 'list', separator: 'space', key: 'extra_args', label: `Extra ${engine} arguments`, placeholder: '--some-flag value',
      note: `Passed to ${engine} as written, after everything above. Brazier does not check them: an argument this build ` +
        'does not know stops the engine from starting, and the error appears where it is launched.',
    }],
  };
}

/** Whether stable-diffusion.cpp uses its unified-memory Vulkan safety defaults on the host. */
export function usesIntegratedGpuDefaults({ settings, hardware }: HostDefaults): boolean {
  if (!hardware || !settings || !(hardware.amd_apu || hardware.intel_igpu)) return false;
  const target = settings.target === 'auto' ? hardware.recommended_target : settings.target;
  return target === 'vulkan' || target === 'sycl';
}

function textGroups({ engine, defaults }: FieldContext): FieldGroup[] {
  const settings = defaults.settings;
  const llama = engine === 'llama.cpp';
  const mlx = engine.startsWith('mlx');
  const repetition: Field[] = [
    number('repeat_penalty', 'Repetition penalty', { min: 0, max: 4, decimal: true }),
    number('repeat_last_n', 'Repetition window',
      llama ? { hint: 'How many recent tokens the penalty looks back over.' } : {}),
  ];
  const groups: FieldGroup[] = [{
    title: 'Sampling', summary: 'Applied per request', open: true,
    fields: [
      number('temperature', 'Temperature', { min: 0, max: 2, decimal: true, inherited: settings?.temperature }),
      number('top_p', 'Top P', { min: 0, max: 1, decimal: true, inherited: settings?.top_p }),
      number('top_k', 'Top K', { min: 0, max: 100_000, hint: 'Keep only the K most likely tokens. 0 disables it.' }),
      number('min_p', 'Min P', { min: 0, max: 1, decimal: true, hint: 'Drop tokens below this share of the most likely one.' }),
      number('max_tokens', 'Max tokens', { min: 1, inherited: settings?.max_tokens ?? 'Model default' }),
      number('seed', 'Seed', { hint: 'Fix the seed to make a generation repeatable.' }),
      ...(llama ? [number('typical_p', 'Typical P', { min: 0, max: 1, decimal: true }), ...repetition] : mlx ? repetition : []),
      number('presence_penalty', 'Presence penalty', { min: -2, max: 2, decimal: true }),
      number('frequency_penalty', 'Frequency penalty', { min: -2, max: 2, decimal: true }),
      { type: 'list', separator: 'comma', key: 'stop', label: 'Stop sequences', placeholder: 'Comma separated',
        hint: 'Generation stops when the model produces one of these.' },
      text('system_prompt', 'System prompt', { multiline: true, hint: 'Prepended to every conversation with this model.' }),
    ],
  }];
  if (llama) {
    groups.push({
      title: 'Repetition control', summary: 'DRY and Mirostat',
      fields: [
        number('dry_multiplier', 'DRY multiplier', { min: 0, max: 100, decimal: true,
          hint: '0 disables DRY, which suppresses repeated phrases rather than repeated tokens.' }),
        number('dry_base', 'DRY base', { min: 0, max: 100, decimal: true }),
        number('dry_allowed_length', 'DRY allowed length', { min: 0 }),
        select('mirostat', 'Mirostat', ['0', '1', '2'], { numeric: true, defaultLabel: 'Default · off',
          hint: 'Targets a perplexity instead of truncating the distribution.' }),
        number('mirostat_tau', 'Mirostat tau', { decimal: true }),
        number('mirostat_eta', 'Mirostat eta', { decimal: true }),
      ],
    });
  }
  groups.push({
    title: 'Reasoning',
    fields: [
      toggle('enable_reasoning', 'Thinking', 'Let this model deliberate before answering, when it can.'),
      number('reasoning_budget_tokens', 'Thinking budget', { min: 1, hint: 'Token cap on deliberation.' }),
    ],
  }, {
    title: 'Agent', summary: 'Subagents spawned from Agent mode',
    fields: [
      { type: 'subagent', key: 'subagent_model', label: 'Subagent model',
        hint: 'Model used when this agent spawns a subagent. Leave on This model to reuse the parent.' },
      number('max_subagents', 'Max subagents', { min: 1, max: 8, inherited: 2, hint: 'How many child agents may run at once. Default 2.' }),
      ...(llama ? [toggle('parallel_subagents', 'Parallel subagents',
        'Off keeps one llama.cpp slot (safest on memory). On starts the server with one slot per subagent plus one, so ' +
        'concurrent children can continuous-batch. Every slot gets the model\u2019s context size, so KV memory grows with ' +
        'the slot count and a reload is required. Turn this off or lower the context size if launch runs out of memory.',
        false)] : []),
    ],
  });
  if (llama) {
    groups.push({
      title: 'Loading', summary: 'Restarts the model when changed',
      fields: [
        number('context_size', 'Context length', { min: 512, inherited: settings?.context_size }),
        number('batch_size', 'Batch size', { min: 32, max: 8192, inherited: settings?.batch_size }),
        number('ubatch_size', 'Physical batch', { min: 1, max: 8192, hint: '--ubatch-size: how much of a batch is computed at once.' }),
        number('gpu_layers', 'GPU layers', { min: -1, max: 999, hint: '-1 offloads every layer it can.' }),
        number('threads', 'Threads', { min: 1 }),
        toggle('flash_attention', 'Flash attention', undefined, settings?.flash_attention),
        toggle('mtp', 'MTP speculative decoding',
          'Auto-detected for MTP GGUFs. It uses one llama.cpp slot and cannot combine with image projectors.'),
        number('mtp_draft_tokens', 'MTP draft tokens', { min: 1, max: 6,
          hint: 'How many tokens the model predicts ahead. Default 2; higher is not always faster.' }),
        { type: 'draft', key: 'speculative_draft_model', label: 'Draft model',
          hint: 'Speculative decoding drafts tokens with a small model that shares this one\u2019s tokenizer. Auto picks a ' +
            'compatible dspark/dflash beside this model; None turns drafts off.' },
        select('speculative_draft_type', 'Speculative draft type', ['draft-simple', 'draft-dflash', 'draft-dspark'], {
          hint: 'Usually inferred from the draft filename. Override this only when the publisher uses a nonstandard name.' }),
        select('kv_cache_type_k', 'KV cache · keys', KV_CACHE_TYPES, {
          defaultLabel: `Default · ${settings?.kv_cache_type_k ?? 'f16'}`,
          hint: 'Quantising the cache buys context length with a little quality.' }),
        select('kv_cache_type_v', 'KV cache · values', KV_CACHE_TYPES, {
          defaultLabel: `Default · ${settings?.kv_cache_type_v ?? 'f16'}` }),
        toggle('jinja', 'Jinja templates'),
        { type: 'template', key: 'chat_template', label: 'Chat template (Jinja)' },
        toggle('mlock', 'Lock in memory', '--mlock: stops the weights being paged out.'),
        toggle('no_mmap', 'Disable mmap', '--no-mmap: read the weights instead of mapping them.'),
        number('n_cpu_moe', 'MoE layers on CPU', { min: 0,
          hint: '--n-cpu-moe: how a large mixture-of-experts model fits on a small GPU.' }),
        number('cache_reuse', 'Cache reuse', { min: 0, hint: 'Tokens of prefix llama.cpp may reuse between requests.' }),
        number('defrag_threshold', 'Defrag threshold', { decimal: true }),
      ],
    }, {
      title: 'Context extension and multi-GPU',
      fields: [
        select('rope_scaling', 'RoPE scaling', ['none', 'linear', 'yarn'], {
          hint: 'Stretches the position encoding past the trained window.' }),
        number('rope_freq_base', 'RoPE frequency base', { decimal: true }),
        number('rope_freq_scale', 'RoPE frequency scale', { decimal: true }),
        number('yarn_orig_ctx', 'YaRN original context', { min: 0, hint: 'The window the model was actually trained at.' }),
        select('split_mode', 'Split mode', ['none', 'layer', 'row']),
        number('main_gpu', 'Main GPU', { min: 0 }),
        text('tensor_split', 'Tensor split', { placeholder: 'e.g. 0.6,0.4', hint: 'How the layers are divided across GPUs.' }),
      ],
    });
  }
  if (llama || mlx) {
    groups.push({ title: 'LoRA adapters', fields: [{ type: 'loras', key: 'loras', label: 'LoRA adapters', single: mlx }] },
      engineArguments(llama ? 'llama-server' : 'the MLX server'));
  } else {
    groups.push({
      title: 'LoRA adapters', fields: [],
      note: 'Adapters apply to models Brazier runs itself. This one is served elsewhere, so its LoRAs are configured wherever it runs.',
    });
  }
  return groups;
}

function diffusionGroups({ kind, defaults }: FieldContext): FieldGroup[] {
  const video = kind === 'video';
  const integrated = usesIntegratedGpuDefaults(defaults);
  return [{
    title: 'Output', open: true,
    fields: [
      number('width', 'Width', { min: 64, max: 4096, inherited: integrated && video ? INTEGRATED_GPU_VIDEO.width : 512 }),
      number('height', 'Height', { min: 64, max: 4096, inherited: integrated && video ? INTEGRATED_GPU_VIDEO.height : 512 }),
      number('steps', 'Steps', { min: 1, max: 1000, inherited: 20 }),
      ...(video ? [
        number('video_frames', 'Frames', { min: 1, max: 1024, inherited: integrated ? INTEGRATED_GPU_VIDEO.frames : 16 }),
        number('fps', 'FPS', { min: 1, max: 120, inherited: 24 }),
      ] : []),
      number('batch_count', 'Batch count', { min: 1, max: 64, hint: 'How many outputs one job renders.' }),
      number('seed', 'Seed'),
    ],
  }, {
    title: 'Guidance', summary: 'What the prompt is worth', open: true,
    fields: [
      number('cfg_scale', 'CFG scale', { min: 0, max: 30, decimal: true,
        hint: 'Distilled models such as Flux schnell need 1.0; SDXL likes 5–8.' }),
      number('guidance', 'Guidance', { min: 0, max: 30, decimal: true,
        hint: 'Distilled guidance, used by the Flux family instead of CFG.' }),
      number('img_cfg_scale', 'Image CFG scale', { min: 0, max: 30, decimal: true,
        hint: 'Applied to the starting image in image-to-image.' }),
      number('strength', 'Denoise strength', { min: 0, max: 1, decimal: true,
        hint: 'How far a starting image is departed from. 0 keeps it, 1 ignores it.' }),
      text('negative_prompt', 'Standing negative prompt', { multiline: true,
        hint: 'Added to whatever a job asks to avoid, rather than replacing it.' }),
    ],
  }, {
    title: 'Sampler',
    fields: [
      select('sampling_method', 'Sampling method', SAMPLING_METHODS),
      select('schedule', 'Schedule', SCHEDULES),
      number('clip_skip', 'CLIP skip', { min: -1, max: 12, hint: '-1 leaves it to the model.' }),
      number('eta', 'Eta', { min: 0, max: 1, decimal: true }),
      number('flow_shift', 'Flow shift', { min: 0, decimal: true, hint: 'Timestep shift for flow-matching models (Flux, Wan).' }),
      select('rng', 'RNG', ['std_default', 'cuda']),
      number('slg_scale', 'Skip-layer guidance', { min: 0, max: 30, decimal: true }),
      text('skip_layers', 'Skip layers', { placeholder: 'e.g. 7,8,9' }),
      number('skip_layer_start', 'Skip-layer start', { min: 0, max: 1, decimal: true }),
      number('skip_layer_end', 'Skip-layer end', { min: 0, max: 1, decimal: true }),
    ],
  }, {
    title: 'Memory and placement', summary: 'Fitting a large model on the host',
    fields: [
      toggle('vae_tiling', 'VAE tiling', 'Decodes in tiles, which is how a large image fits in VRAM.', integrated),
      toggle('vae_on_cpu', 'VAE on CPU'),
      toggle('clip_on_cpu', 'CLIP on CPU', undefined, integrated && !video),
      toggle('diffusion_fa', 'Diffusion flash attention', undefined, true),
      toggle('auto_fit', 'Automatic placement',
        'Lets sd.cpp choose execution devices. Disabled by default on integrated Vulkan GPUs, which upstream auto-fit currently skips.',
        !integrated),
      number('max_vram', 'GPU graph budget (GiB)', { min: 0, max: 256, decimal: true,
        ...(integrated && video ? { inherited: INTEGRATED_GPU_VIDEO.maxVram } : {}),
        hint: 'Maximum GiB used by one device before sd.cpp splits the execution graph.' }),
      text('params_backend', 'Parameter residency', { placeholder: integrated && video ? 'cpu' : 'Default',
        hint: 'Where weights wait between executions. CPU residency is required for layer streaming; disk residency only loads whole phases lazily.' }),
      toggle('stream_layers', 'Stream layers',
        'Loads and prefetches layers within the GPU graph budget instead of keeping the full model resident.', integrated && video),
      toggle('offload_to_cpu', 'Offload to CPU', 'Keeps weights in RAM and moves them per step. Slower, but it fits.', false),
      number('threads', 'Threads', { min: 1 }),
    ],
  },
  { title: 'LoRA adapters', fields: [{ type: 'loras', key: 'loras', label: 'LoRA adapters' }] },
  { title: 'ControlNet', fields: [{ type: 'control_nets', key: 'control_nets', label: 'ControlNet' }] },
  engineArguments('sd-cli')];
}

function transcriptionGroups({ modelId }: FieldContext): FieldGroup[] {
  if (modelId.startsWith('streaming-asr:')) {
    return [{
      title: 'Streaming', open: true,
      fields: [number('lookahead', 'Lookahead', { min: 0, max: 1000,
        hint: 'Frames of audio the model may wait for. Higher is more accurate and less immediate.' })],
      note: 'The streaming recogniser decodes as you speak, so batch decoding options such as beam search, fallbacks and thresholds do not apply.',
    }];
  }
  return [{
    title: 'Language', open: true,
    fields: [
      text('language', 'Language', { placeholder: 'auto', hint: 'ISO code, or `auto` to detect.' }),
      toggle('translate', 'Translate to English'),
      text('initial_prompt', 'Initial prompt', { multiline: true,
        hint: 'Biases the first window, which is useful for names and jargon it keeps mishearing.' }),
    ],
  }, {
    title: 'Decoding',
    fields: [
      number('beam_size', 'Beam size', { min: 1, max: 64 }),
      number('best_of', 'Best of', { min: 1, max: 64 }),
      number('temperature', 'Temperature', { min: 0, max: 2, decimal: true }),
      number('max_context', 'Context carried over', {
        hint: 'Tokens of previous text the next window sees. 0 stops earlier mistakes propagating.' }),
      toggle('no_fallback', 'No fallback', 'Do not retry a window at a higher temperature.'),
      number('threads', 'Threads', { min: 1 }),
      toggle('flash_attention', 'Flash attention'),
    ],
  }, {
    title: 'Segmentation and thresholds',
    fields: [
      number('max_len', 'Maximum segment length', { min: 0, hint: 'Characters per segment. 0 leaves it to the model.' }),
      toggle('split_on_word', 'Split on word'),
      number('word_threshold', 'Word threshold', { decimal: true }),
      number('entropy_threshold', 'Entropy threshold', { decimal: true }),
      number('logprob_threshold', 'Log-probability threshold', { decimal: true }),
      number('no_speech_threshold', 'No-speech threshold', { decimal: true,
        hint: 'How confident it must be that a window is silence.' }),
      toggle('suppress_nst', 'Suppress non-speech', 'Stops `[music]` and its like appearing in the transcript.'),
    ],
  }, engineArguments('whisper-cli')];
}

function voiceGroups(): FieldGroup[] {
  return [{
    title: 'Persona and voice', open: true,
    fields: [
      text('persona_text', 'Persona', { multiline: true, hint: 'How this model is told to behave when a session starts.' }),
      text('voice_id', 'Built-in voice', { placeholder: 'NATF2', hint: 'The voice id the model speaks in when no clip is given.' }),
      text('voice_prompt_path', 'Reference clip', { placeholder: 'Path to a clip on the host',
        hint: 'A clip clones its voice, and takes precedence over the id above. The file must already be on the host.' }),
    ],
  }, {
    title: 'Loading',
    fields: [select('quantization', 'Quantisation', ['4', '8', '16'], { numeric: true, defaultLabel: 'Default · 4-bit',
      hint: 'Weight precision in bits. 4 is the on-device default; 8 costs memory for fidelity.' })],
  }, engineArguments('the PersonaPlex server')];
}

/** The groups of fields a model takes, chosen by its kind and by the engine that runs it. */
export function fieldGroups(context: FieldContext): FieldGroup[] {
  switch (context.kind) {
    case 'text': return textGroups(context);
    case 'image': case 'video': return diffusionGroups(context);
    case 'transcription': return transcriptionGroups(context);
    case 'voice': return voiceGroups();
  }
}

/** The kind of settings a model takes, as the host decides it from the model's id. */
export function modelKindFor(modelId: string): ModelKind {
  if (modelId.startsWith('sdcpp-image:')) return 'image';
  if (modelId.startsWith('sdcpp-video:')) return 'video';
  if (modelId.startsWith('whisper:') || modelId.startsWith('streaming-asr:')) return 'transcription';
  if (modelId.startsWith('personaplex:')) return 'voice';
  return 'text';
}

export const emptyProfile = (kind: ModelKind): ModelProfile => ({ kind });

const isSet = (value: unknown) => value != null && !(Array.isArray(value) && value.length === 0);

/** How many settings a profile carries. */
export function profileCount(profile: ModelProfile | undefined): number {
  return profile ? Object.entries(profile).filter(([key, value]) => key !== 'kind' && isSet(value)).length : 0;
}

export const profileIsEmpty = (profile: ModelProfile) => profileCount(profile) === 0;

/** The profile with one field changed; an unset value removes the field, so the host's setting applies again. */
export function withField(profile: ModelProfile, key: string, value: unknown): ModelProfile {
  const { [key]: _removed, ...rest } = profile;
  return (isSet(value) ? { ...rest, [key]: value } : rest) as ModelProfile;
}

/** Whether two profiles save the same thing, whatever order their fields were set in. */
export function sameProfile(left: ModelProfile, right: ModelProfile): boolean {
  const normal = (profile: ModelProfile) => JSON.stringify(
    Object.entries(profile).filter(([, value]) => isSet(value)).sort(([a], [b]) => a.localeCompare(b)));
  return normal(left) === normal(right);
}

/** What was typed in a number field: the number, nothing (follow the default), or why it cannot be saved. */
export function parseNumber(field: NumberField, typed: string): { value: number | null } | { error: string } {
  const entry = typed.trim().replace(',', '.');
  if (!entry) return { value: null };
  const value = Number(entry);
  if (!Number.isFinite(value) || !/^-?(\d+\.?\d*|\.\d+)$/.test(entry)) return { error: 'Enter a number.' };
  if (!field.decimal && !Number.isInteger(value)) return { error: 'Enter a whole number.' };
  const { min, max } = field;
  if (min !== undefined && max !== undefined && (value < min || value > max)) return { error: `Enter a number from ${min} to ${max}.` };
  if (min !== undefined && value < min) return { error: `Enter ${min} or more.` };
  if (max !== undefined && value > max) return { error: `Enter ${max} or less.` };
  return { value };
}

/** A saved number as it is shown. The host keeps decimals in single precision, so 0.3 comes back as 0.30000001192. */
export const numberText = (value: number) => String(Number.isInteger(value) ? value : Number(value.toPrecision(7)));

/** A one-line list as it is saved. */
export function parseList(field: ListField, typed: string): string[] {
  return typed.split(field.separator === 'comma' ? ',' : /\s+/u).map((part) => part.trim()).filter(Boolean);
}

export const listText = (field: ListField, value: unknown) =>
  Array.isArray(value) ? value.join(field.separator === 'comma' ? ', ' : ' ') : '';

/** What a field left unset shows in place of a value. */
export function defaultLabel(field: Field): string {
  if (field.type === 'toggle') return field.inherited === undefined ? 'Default' : `Default · ${field.inherited ? 'on' : 'off'}`;
  if (field.type === 'select') return field.defaultLabel ?? 'Default';
  if (field.type === 'number') return typeof field.inherited === 'number' ? numberText(field.inherited) : field.inherited ?? 'Default';
  return 'Default';
}

/** The summary under a collapsed group: how many of its fields are set. */
export function groupCount(group: FieldGroup, profile: ModelProfile): number {
  return group.fields.filter((field) => isSet(profile[field.key])).length;
}
