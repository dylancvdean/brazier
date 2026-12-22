import type { SettingsPath } from './api.ts';
import type { ModelKind } from './modelSettings.ts';

type Kind = 'flag' | 'prompt' | 'text' | 'secret' | 'number' | 'decimal' | ModelKind | readonly string[];
type Field = [key: string, label: string, kind: Kind, min?: number, max?: number];
type Group = { title: string; path?: SettingsPath; hint?: string; fields: Field[] };

const cache = ['f32', 'f16', 'bf16', 'q8_0', 'q5_1', 'q5_0', 'q4_1', 'q4_0', 'iq4_nl'];

export const groups: Group[] = [
  { title: 'Chat', hint: 'A model’s own prompt takes precedence. Clear the default to omit it.', fields: [
    ['default_chat_model', 'Default chat and agent model', 'text'],
    ['default_chat_prompt', 'Default system prompt', 'prompt'],
    ['temperature', 'Temperature', 'decimal', 0, 2],
    ['top_p', 'Top P', 'decimal', 0, 1],
    ['max_tokens', 'Response token limit', 'number', 1],
    ['enable_reasoning', 'Enable reasoning', 'flag'],
    ['reasoning_budget_tokens', 'Reasoning token budget', 'number', 1],
    ['drop_reasoning_between_turns', 'Omit previous reasoning from context', 'flag'],
    ['max_tool_rounds', 'Tool rounds per response', 'number', 1],
  ] },
  { title: 'Agent', path: '/api/v1/preferences/agent', hint: 'Workspace prompts take precedence. Light uses core tools and delegation; Heavy adds Git and extra host tools.', fields: [
    ['default_agent_prompt', 'Default system prompt', 'prompt'],
    ['default_runtime_id', 'New agent sessions', ['light', 'heavy']],
  ] },
  { title: 'Voice & transcription', hint: 'Dictation works independently of live voice. Disabling voice ends active calls on this host.', fields: [
    ['voice_enabled', 'Enable realtime voice mode', 'flag'],
    ['default_voice_model', 'Default voice model', 'voice'],
    ['default_voice_persona', 'Default voice persona', 'prompt'],
    ['whisper_model', 'Default Whisper model', 'transcription'],
    ['streaming_asr_model', 'Default streaming transcription model', 'transcription'],
  ] },
  { title: 'Generate', fields: [
    ['default_image_gen_model', 'Default image model', 'image'],
    ['default_video_gen_model', 'Default video model', 'video'],
    ['show_generated_images_to_model', 'Show generated images to the chat model', 'flag'],
    ['show_generated_video_to_model', 'Show video frames to the chat model', 'flag'],
    ['generation_timeout_secs', 'Timeout in seconds', 'number', 0, 86400],
  ] },
  { title: 'Web search', fields: [
    ['web_search_provider', 'Provider', ['duckduckgo', 'brave']],
    ['brave_api_key', 'Brave API key', 'secret'],
    ['web_safesearch', 'SafeSearch', ['strict', 'moderate', 'off']],
    ['web_search_region', 'Region (for example us-en)', 'text'],
  ] },
  { title: 'Computer use', path: '/api/v1/preferences/computer', fields: [
    ['action_settle_delay_ms', 'Wait after each action (ms)', 'number', 0, 10000],
    ['max_screenshots_kept', 'Recent screenshots in context', 'number', 1, 20],
  ] },
  { title: 'Engine', hint: 'Changes may restart loaded models. Prompt caching can store conversation text on disk, excluding incognito chats.', fields: [
    ['context_size', 'Context size', 'number', 512],
    ['batch_size', 'Batch size', 'number', 32, 8192],
    ['kv_cache_type_k', 'Key cache', cache],
    ['kv_cache_type_v', 'Value cache', cache],
    ['threads', 'Threads', 'number', 1, 65535],
    ['gpu_layers', 'GPU layers', 'number', -1, 999],
    ['flash_attention', 'Flash attention', ['auto', 'on', 'off']],
    ['jinja', 'Jinja templates', 'flag'],
    ['jit_loading', 'Load models on demand', 'flag'],
    ['persist_prompt_cache', 'Reuse prompts on disk', 'flag'],
    ['generation_memory_policy', 'Generation memory policy', ['auto', 'coresident', 'exclusive']],
    ['generation_memory_headroom_mb', 'Free memory reserve (MiB)', 'number', 0, 1048576],
    ['reload_llm_after_generation', 'Reload chat model after generation', 'flag'],
  ] },
  { title: 'Advanced', hint: 'Experimental features apply to everyone on this host. Disabling voice ends active calls.', fields: [
    ['voice_enabled', 'Enable realtime voice mode', 'flag'],
  ] },
];

export function parseSetting([key, label, kind, min, max]: Field, raw: string | boolean) {
  if (typeof raw === 'boolean') return raw;
  if (kind === 'number' || kind === 'decimal') {
    if (!raw.trim() && ['threads', 'max_tokens', 'max_tool_rounds', 'reasoning_budget_tokens'].includes(key)) return null;
    const value = Number(raw);
    if (!raw.trim() || !Number.isFinite(value) || (kind === 'number' && !Number.isInteger(value))
      || value < (min ?? 0) || value > (max ?? 4294967295)) throw Error('Invalid value for ' + label);
    return value;
  }
  if (key === 'default_chat_prompt' || key === 'default_agent_prompt') return raw;
  return raw.trim() || null;
}

export type HostSettings = Record<string, unknown>;
export function mergeSettings(initial: HostSettings, edits: HostSettings, latest: HostSettings) {
  for (const key of Object.keys(edits)) {
    if (initial[key] !== latest[key] && edits[key] !== latest[key])
      throw Error('This setting changed on another device. Reload and try again.');
  }
  return { ...latest, ...edits };
}
