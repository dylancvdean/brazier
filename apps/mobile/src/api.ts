import { mergeSettings, type HostSettings } from './hostFields.ts';
import { sessionPath, sessions, type AudioFeatures, type VoiceSession } from './voice.ts';
import { inlineText, type TextAttachment } from './local/documents.ts';
import { isCertificateSha256, normalizeShareableOrigin, PAIRING_SCOPES, type PairingScope } from '../../../packages/pairing/src/invite.ts';
import type {
  Bundle, ChatTemplate, DraftOptions, HostHardware, HostModel, HubFiles, HubModel, ModelSettings, ModelTrust, Recommendations,
  Setup, SetupRequest, TokenStatus,
} from './hostModels.ts';
import { recallMemories, type Memory, type MemoryPreference } from './memories.ts';
import type { Adapter, HostDefaults, ModelProfile } from './modelSettings.ts';

export type InviteInput = { origin: string; pairingId: string; code: string; certificateSha256?: string };
export type Credential = { origin: string; instanceId: string; apiKey: string; certificateSha256?: string };
/** Who a device is on a host. Hosts before users leave it out; everyone there is the owner. */
export type HostUser = { id: string; name: string; role: 'admin' | 'member'; agent_allowed: boolean };
export type PairingWarning = { code: string; message: string };
export type Preview = {
  daemon: { instance_id: string; display_name: string };
  pairing: { id: string; client_name: string; scopes: PairingScope[]; expires_at: number };
  /** The user the new device will belong to, and what the host wants read before confirming. */
  user?: HostUser; warnings?: PairingWarning[];
};
export type Host = { displayName: string; scopes: PairingScope[]; user?: HostUser };
/** A user as the host's owner manages them. */
export type ManagedUser = HostUser & { device_count: number; remote_computer_use?: boolean };
/** The caller's place in the host's GPU queue. Says nothing about who the other user is. */
export type QueueStatus = {
  running: number; queued: number; busy_with_other_user: boolean; waiting_for_other_user: boolean; users_ahead: number;
};
/** Shown while a request waits its turn behind another user's. */
export const waitingForTurn = (hostName: string) => `Waiting for another user’s request to finish on ${hostName}…`;

/** The user in a host's answer, or undefined when it is missing or malformed. */
export function hostUser(value: unknown): HostUser | undefined {
  const user = value as Partial<HostUser> | null | undefined;
  if (typeof user?.id !== 'string' || !user.id || typeof user.name !== 'string' || !user.name.trim()) return undefined;
  const role = user.role === 'admin' ? 'admin' : 'member';
  return { id: user.id, name: user.name.trim(), role, agent_allowed: role === 'admin' || user.agent_allowed === true };
}

function pairingWarnings(value: unknown): PairingWarning[] {
  return Array.isArray(value) ? value.flatMap((warning): PairingWarning[] =>
    typeof warning?.message === 'string' && warning.message.trim()
      ? [{ code: typeof warning.code === 'string' ? warning.code : '', message: warning.message.trim() }] : []) : [];
}
export type InstalledWikipediaArchive = {
  bytes: number; filename: string; snapshot: string; sha256: string; installed_at: string;
};
export type WikipediaArchive = {
  id: string; language: string; language_name: string; language_code: string; variant: string; variant_label: string;
  title: string; summary: string; article_count: number; size_bytes: number; filename: string; snapshot: string;
  in_catalog: boolean; installed: InstalledWikipediaArchive | null;
};
export type KiwixSource = {
  id: string; family: string; family_label: string; category: string; language: string; language_name: string;
  title: string; summary: string; article_count: number; size_bytes: number; filename: string; snapshot: string;
  license: string; in_catalog: boolean; installed: InstalledWikipediaArchive | null;
};
export type KiwixLibrary = {
  categories: { key: string; label: string }[]; sources: KiwixSource[]; catalog_error: string | null;
};
/** A Brazier knowledge pack: documents, tables and facts in one file. */
export type KnowledgePack = {
  id: string; version: string; title: string; summary: string; category: string; group: string; partition: string;
  snapshot: string; license: string; attribution: string; documents: number; tables: number; entities: number;
  download_bytes: number; size_bytes: number; in_registry: boolean;
  installed: { version: string; snapshot: string; bytes: number } | null;
};
export type KnowledgePackLibrary = {
  /** False while the host's knowledge packs feature flag is off. */
  enabled?: boolean;
  registry_url: string | null; packs: KnowledgePack[]; imports: KnowledgePack[]; registry_error: string | null;
};
export type WikipediaLibrary = { archives: WikipediaArchive[]; fetched_at: string; catalog_error: string | null };
export type DownloadJob = {
  download_group?: string;
  id: string; kind: string; repo_id: string; filename: string; status: string; bytes_downloaded: number;
  total_bytes: number | null; error: string | null; label: string | null;
};
export type Model = {
  operations?: string[];
  id: string; name?: string; engine?: string; owned_by?: string;
  capabilities?: { output_modalities: string[]; input_modalities?: string[]; audio_input?: string | null; tools?: boolean };
  /** What an installed video model can be given besides the prompt. Hosts before this field leave it out. */
  conditioning?: 'text' | 'init_image' | 'first_last_frame' | 'references' | null;
};
/** `updated_at` is the time of the last message: ISO 8601 on this device, SQLite's UTC `YYYY-MM-DD HH:MM:SS` on a host. */
export type Conversation = { id: string; title: string; updated_at?: string };

/** A conversation's title as it is saved: one line, at most 72 characters. */
export const conversationTitle = (title: string) => Array.from(title.replace(/\s+/g, ' ').trim()).slice(0, 72).join('');
export type Message = {
  id: string; parent_id: string | null; role: string; content: unknown; status?: string;
  tool_calls?: unknown[] | null; tool_call_id?: string | null;
  /** The model's reasoning is kept under `reasoning_content`, as the desktop app keeps it. */
  metadata?: Record<string, unknown> | null;
};
/** The reasoning a model wrote before a saved reply, or '' when it wrote none. */
export function reasoningOf(message: Pick<Message, 'metadata'>): string {
  const reasoning = message.metadata?.reasoning_content;
  return typeof reasoning === 'string' ? reasoning.trim() : '';
}
/** `parts` is the message with its attachments, as a host reads it; a model on this device reads `content` only. */
export type OpenAiMessage = { role: string; content: string; parts?: unknown[]; tool_calls?: unknown[]; tool_call_id?: string };
/**
 * A file sent with a message. A host keeps it under `sha256`; `created` says this upload put it there, so it
 * is this app's to delete. A model on this device is given the file's `text` instead, and there is no `sha256`.
 */
export type Attachment = { id: string; name: string; type: string; sha256: string; created?: boolean; text?: TextAttachment };
/** What the host and the chosen model can be sent besides text and documents. */
export type AttachmentSupport = { image: boolean; audio: boolean; video: boolean };
export type Tool = { name: string; title: string; description?: string; network: boolean; source?: string; server_name?: string };
export type TurnProgress = {
  active: boolean;
  preview?: { text: string; reasoning: string; calls: ToolCall[] } | null;
};
export type ToolCall = {
  pending?: boolean;
  call_id: string; name: string; arguments: string; output: string; is_error: boolean;
  /** Files the tool produced, such as a generated image. */
  media?: { sha256: string; mime_type: string; name?: string | null }[];
};
/** A message the host produced while running tools; saved so later turns keep the tool results. */
export type TranscriptMessage = {
  role: string; content: unknown; tool_calls?: unknown[] | null; tool_call_id?: string | null;
  reasoning_content?: string | null;
};
export type GenerationStats = { prompt_tokens?: number; cached_tokens?: number; completion_tokens?: number; decode_duration_ms?: number };
export function generationLabel(stats: GenerationStats) {
  const { prompt_tokens: prompt, cached_tokens: cached, completion_tokens: generated, decode_duration_ms: ms } = stats;
  // Speed first: the line is cut at one row on a phone.
  return [ms && generated ? (1000 * generated / ms).toFixed(1) + ' tok/s' : '', generated != null && generated + ' generated',
    prompt != null && prompt + ' prompt', !!cached && cached + ' cached'].filter(Boolean).join(' · ');
}
export type ChatEvents = {
  onGeneration?: (stats: GenerationStats) => void;
  onToken: (token: string) => void;
  /** Reasoning the model writes before its answer; never part of the returned reply. */
  onReasoning?: (text: string) => void;
  onToolCall?: (call: ToolCall) => void;
  onTranscript?: (message: TranscriptMessage) => void;
  /** What is happening before any text arrives: the model loading, or the tool being called. */
  /** `queued`: the turn is waiting behind another user's request, not being worked on yet. */
  onStatus?: (status: string, queued?: boolean) => void;
  /** The host stored the turn itself: these are its messages, and the caller must not store them again. */
  onSaved?: (messages: Message[]) => void;
};

/** Names the conversation a reply belongs to, so the host saves the reply even if this app goes away. */
export type HostTurn = { conversation: string; parent: string };

/** Answers when the conversation's reply ends, or after `waitSeconds`. */
export const turnPath = (id: string, waitSeconds = 0) =>
  `/api/v1/conversations/${encodeURIComponent(id)}/turn${waitSeconds ? `?wait=${waitSeconds}` : ''}`;

/** Answers when a Zot's active turn ends, or after `waitSeconds`. */
export const zotTurnPath = (agentId: string, waitSeconds = 0) =>
  `/api/v1/automations/agents/${encodeURIComponent(agentId)}/turn${waitSeconds ? `?wait=${waitSeconds}` : ''}`;

export type AutomationSettings = {
  enabled: boolean;
  paused: boolean;
  stopped_at: string | null;
  persistent_agent_enabled: boolean;
  dream_model: string | null;
  timezone: string;
  utc_offset_minutes: number;
  window_start_hour: number | null;
  window_end_hour: number | null;
  idle_only: boolean;
  require_ac_power: boolean;
  max_concurrent_runs: number;
  max_run_seconds: number;
  max_daily_runs: number;
  max_daily_tokens: number | null;
  onboarding_completed: boolean;
  /** Optional webhook URL (e.g., ntfy / Pushover) for unattended push notifications. */
  notify_webhook_url?: string | null;
};

export type PersistentAgent = {
  id: string;
  user_id: string;
  name: string;
  is_primary: boolean;
  role_description: string;
  instructions: string;
  model: string | null;
  status: 'active' | 'paused' | 'retired';
  use_shared_memory: boolean;
  allowed_tools: string[];
  created_at: string;
  updated_at: string;
};

export type PersistentGoal = {
  id: string;
  agent_id: string;
  user_id: string;
  title: string;
  instructions: string;
  success_criteria: string;
  status: 'active' | 'paused' | 'completed' | 'needs_input';
  cadence_minutes: number;
  next_review_at_ms: number | null;
  last_review_at_ms: number | null;
  progress_summary: string;
  steering_note: string | null;
  revision: number;
  created_at: string;
  updated_at: string;
};

export type AutomationActivity = {
  id: string;
  user_id: string;
  agent_id: string | null;
  goal_id: string | null;
  job_id: string | null;
  kind: string;
  title: string;
  status: string;
  summary: string;
  detail: string | null;
  model: string | null;
  tokens_used: number | null;
  elapsed_ms: number | null;
  created_at: string;
  finished_at: string | null;
};

export type ZotToolEvent = {
  name: string;
  summary: string;
  task_id?: string | null;
  ok: boolean;
};

export type ZotMessage = {
  id: string;
  agent_id: string;
  user_id: string;
  role: 'user' | 'assistant';
  kind: 'chat' | 'proactive' | 'task_update' | 'needs_input';
  content: string;
  goal_id: string | null;
  activity_id: string | null;
  tool_events: ZotToolEvent[];
  model: string | null;
  read_at_ms: number | null;
  created_at_ms: number;
  created_at: string;
};

export type ZotMessagePage = { data: ZotMessage[]; total?: number; has_more?: boolean };

export type ZotChatStreamEvent =
  | { type: 'user_message'; message: ZotMessage }
  | { type: 'delta'; content: string }
  | { type: 'tool'; event: ZotToolEvent }
  | { type: 'assistant_message'; message: ZotMessage }
  | { type: 'error'; message: string }
  | { type: 'done' };

export type AutomationsOverview = {
  host_name: string;
  host_instance_id: string;
  daemon_version: string;
  settings: AutomationSettings;
  agents: PersistentAgent[];
  goals: PersistentGoal[];
  activity: AutomationActivity[];
  usage_today: {
    runs_today: number;
    tokens_today: number;
    active_runs: number;
  };
  unread_counts?: Record<string, number>;
};

export type ZotTurnWatch = {
  url: string;
  headers: Record<string, string>;
  pin?: string;
};

export class DaemonError extends Error {
  readonly status?: number;

  constructor(message: string, status?: number) {
    super(message);
    this.status = status;
  }
}

/** Whether a refused load only needs the person to agree to interrupt their own running work. */
export function interruptsRunningWork(cause: unknown): boolean {
  return cause instanceof DaemonError && cause.status === 409 && cause.message.includes('interrupt running tasks');
}

/** A dropped connection or an unavailable host can recover on retry. */
export class UnreachableError extends DaemonError {}

/** Native clients can return a multi-line TLS trace including process addresses.
 * A certificate or protocol refusal needs attention before retrying. */
export function connectionError(cause: unknown): DaemonError {
  const detail = cause instanceof Error ? cause.message.trim() : '';
  if (/does not match the pinned|certificate pinning failure/i.test(detail)) {
    return new DaemonError('The host certificate changed or does not match this invite. Check the host address and confirm the change with its owner before pairing again.');
  }
  if (/SSLPeerUnverifiedException|CertPathValidatorException|CertificateException|certificate (?:for this server is invalid|verify failed|has expired)|NSURLErrorDomain Code=-120[1-6]/i.test(detail)) {
    return new DaemonError('Could not verify the host certificate. Check the address and use the QR code or full invite from the host.');
  }
  if (/SSLHandshakeException|SSLProtocolException|HANDSHAKE_FAILURE|secure connection (?:could not be made|failed)|NSURLErrorDomain Code=-1200/i.test(detail)) {
    return new DaemonError('This device and the host could not establish a secure connection. Check for app and system updates or ask the host owner for a trusted HTTPS address.');
  }
  const reason = detail.split(/[\r\n]/, 1)[0].replace(/^fetch failed:\s*/i, '');
  return new UnreachableError('Could not reach the host. Check the address and network.' + (reason && reason.length < 160 ? ` (${reason})` : ''));
}

export function pairingOrigin(input: string, allowAndroidEmulator = false): string {
  if (allowAndroidEmulator) {
    const url = new URL(input.trim());
    if (url.protocol === 'http:' && url.hostname === '10.0.2.2' && url.pathname === '/' &&
        !url.username && !url.password && !url.search && !url.hash) return url.origin;
  }
  return normalizeShareableOrigin(input);
}

function scopesAreValid(scopes: unknown): scopes is PairingScope[] {
  return Array.isArray(scopes) && scopes.every((scope) => PAIRING_SCOPES.includes(scope));
}

export function parseCredential(raw: string, allowAndroidEmulator = false): Credential {
  const value = JSON.parse(raw) as Credential;
  if (typeof value?.origin !== 'string' || typeof value.instanceId !== 'string' || !value.instanceId ||
      typeof value.apiKey !== 'string' || !value.apiKey ||
      (value.certificateSha256 !== undefined && !isCertificateSha256(value.certificateSha256))) {
    throw new Error('Invalid stored host credential.');
  }
  return {
    origin: pairingOrigin(value.origin, allowAndroidEmulator), instanceId: value.instanceId, apiKey: value.apiKey,
    ...(value.certificateSha256 ? { certificateSha256: value.certificateSha256 } : {}),
  };
}

type MobileRequestInit = {
  method?: string; body?: string; headers?: HeadersInit; signal?: AbortSignal;
  credentials?: 'omit'; redirect?: 'error';
};
type Request = (url: string, init: MobileRequestInit) => Promise<Pick<Response, 'ok' | 'status' | 'json' | 'body'>>;

export type PairingPost = (url: string, body: string, pin: string) => Promise<{ status: number; body: string }>;

/** Direct invites use a private connection throughout preview, identity check and claim.
 * Never install a proposed certificate in the client that holds the current user's key. */
export function pairingRequest(fetch: Request, input: InviteInput, post?: PairingPost): Request {
  const pin = input.certificateSha256;
  if (!pin) return fetch;
  if (!post) throw new DaemonError('Update the installed Brazier app to verify this invite’s certificate.');
  return async (url, init) => {
    if (!url.startsWith(input.origin + '/api/v1/auth/pairings/') || init.method !== 'POST' ||
        !init.body || init.signal?.aborted) throw new Error('Invalid pairing request.');
    const result = await post(url, init.body, pin);
    if (init.signal?.aborted) throw new Error('Pairing timed out.');
    const status = result.status;
    return { status, ok: status >= 200 && status < 300, body: null, json: async () => JSON.parse(result.body) };
  };
}

export async function request(fetch: Request, origin: string, path: string, init: MobileRequestInit, key?: string): ReturnType<Request> {
  const headers = new Headers(init.headers);
  if (init.body) headers.set('content-type', 'application/json');
  if (key) headers.set('authorization', `Bearer ${key}`);
  let response: Awaited<ReturnType<Request>>;
  try {
    response = await fetch(origin + path, { ...init, headers, credentials: 'omit', redirect: 'error' });
  } catch (error) {
    if (init.signal?.aborted) throw error;
    throw connectionError(error);
  }
  if (response.ok) return response;
  const body = await response.json().catch(() => null) as { error?: { message?: string } } | null;
  if (response.status === 401 && key) throw new DaemonError('This device is no longer authorized. Pair again.', 401);
  if (response.status === 403) throw new DaemonError('This device does not have permission for this action.', 403);
  throw new DaemonError(body?.error?.message ?? `The host returned HTTP ${response.status}.`, response.status);
}

/** A stalled pairing would otherwise leave the form locked indefinitely. */
async function pairingJson<T>(fetch: Request, origin: string, path: string, body: object): Promise<T> {
  const timeout = new AbortController();
  const timer = setTimeout(() => timeout.abort(), 15_000);
  try {
    const response = await request(fetch, origin, path, {
      method: 'POST', body: JSON.stringify(body), signal: timeout.signal,
    });
    return await response.json() as T;
  } catch (cause) {
    if (timeout.signal.aborted) {
      if (path.endsWith('/claim')) {
        throw new DaemonError('Pairing timed out. The host may have used this invite. Check the device list on the host before trying again.');
      }
      throw new UnreachableError('The host did not answer. Check the address and network, then try again.');
    }
    if (cause instanceof SyntaxError) throw new DaemonError('The host returned an invalid pairing response. Check the address.');
    throw cause;
  } finally {
    clearTimeout(timer);
  }
}

async function exchange<T>(fetch: Request, input: InviteInput, action: 'preview' | 'claim', instanceId?: string, clientName?: string): Promise<T> {
  try {
    return await pairingJson<T>(fetch, input.origin, `/api/v1/auth/pairings/${encodeURIComponent(input.pairingId)}/${action}`, {
      code: input.code, expected_daemon_instance_id: instanceId,
      ...(action === 'claim' && clientName ? { client_name: clientName } : {}),
    });
  } catch (error) {
    if (error instanceof DaemonError && error.status === 400) {
      throw new DaemonError('The invite expired, was already used or canceled, or has an incorrect code. Ask for a fresh invite.', 400);
    }
    if (error instanceof DaemonError && error.status === 409) {
      throw new DaemonError('The host changed after review. Ask for a fresh invite.', 409);
    }
    throw error;
  }
}

export async function previewInvite(fetch: Request, input: InviteInput): Promise<Preview> {
  const data = await exchange<Preview>(fetch, input, 'preview');
  if (!data?.daemon?.instance_id || !data.daemon.display_name || data.pairing?.id !== input.pairingId ||
      typeof data.pairing.client_name !== 'string' || !scopesAreValid(data.pairing.scopes) || !Number.isSafeInteger(data.pairing.expires_at)) {
    throw new DaemonError('The host returned an invalid pairing preview.');
  }
  if (data.pairing.expires_at <= Date.now() / 1000) throw new DaemonError('This invite expired. Ask for a fresh invite.');
  if (!data.pairing.scopes.includes('inference')) throw new DaemonError('Chat needs an invitation with inference access.');
  const user = hostUser(data.user);
  return { daemon: data.daemon, pairing: data.pairing, ...(user ? { user } : {}), warnings: pairingWarnings(data.warnings) };
}

async function verifyPublicIdentity(fetch: Request, origin: string, instanceId: string): Promise<void> {
  const updateHost = 'The host does not support public identity verification. Update Brazier on the host.';
  const identity = await pairingJson<{ instance_id?: unknown }>(fetch, origin,
    '/api/v1/auth/pairings/00000000-0000-0000-0000-000000000000/preview', { code: '' }).catch((error) => {
    if (error instanceof DaemonError && [400, 404, 405].includes(error.status ?? 0)) {
      throw new DaemonError(updateHost);
    }
    throw error;
  });
  if (typeof identity?.instance_id !== 'string' || !identity.instance_id) throw new DaemonError(updateHost);
  assertIdentity(identity.instance_id, instanceId);
}

function assertIdentity(actual: unknown, expected: string): void {
  if (actual !== expected) {
    throw new DaemonError('The host identity changed. Verify its address and pair again.', 409);
  }
}

export async function claimInvite(fetch: Request, input: InviteInput, preview: Preview, deviceName?: string): Promise<Credential> {
  if (preview.pairing.expires_at <= Date.now() / 1000) throw new DaemonError('This invite expired. Ask for a fresh invite.');
  await verifyPublicIdentity(fetch, input.origin, preview.daemon.instance_id);
  const name = deviceName ? [...deviceName.replace(/\p{Cc}/gu, '').trim()].slice(0, 80).join('') : undefined;
  const data = await exchange<{ api_key?: string }>(fetch, input, 'claim', preview.daemon.instance_id, name);
  if (typeof data?.api_key !== 'string' || !data.api_key) {
    throw new DaemonError('The host did not return a credential. It may have used the invitation; ask for a fresh invite.');
  }
  return {
    origin: input.origin, instanceId: preview.daemon.instance_id, apiKey: data.api_key,
    ...(input.certificateSha256 ? { certificateSha256: input.certificateSha256 } : {}),
  };
}

function isChatModel(model: Model): boolean {
  if (model.operations) return model.operations.includes('chat');
  const engine = model.engine || model.owned_by?.replace(/^brazier:/, '') || '';
  return !['whisper.cpp', 'streaming-asr', 'stable-diffusion.cpp', 'vllm-omni', 'fish-mlx'].includes(engine) &&
    !['sdcpp-image:', 'sdcpp-video:', 'vllm-omni:', 'fish-mlx:', 'whisper:', 'streaming-asr:']
      .some((prefix) => model.id.startsWith(prefix)) &&
    (!model.capabilities || model.capabilities.output_modalities.includes('text'));
}

const MEMORY_SETTINGS = '/api/v1/memories/settings';
const QUEUE_POLL_MS = 2_000;
/** A host before users answers the newer routes as unknown paths. */
const olderHost = (cause: unknown) => cause instanceof DaemonError && (cause.status === 404 || cause.status === 405);

/** `owner/name`, as the two path segments the host routes a repository by. */
function repoPath(repoId: string): string {
  const [owner, name, ...rest] = repoId.split('/');
  if (!owner || !name || rest.length) throw new DaemonError('A repository is named owner/name.');
  return `${encodeURIComponent(owner)}/${encodeURIComponent(name)}`;
}

export type IntegrationPath = '/api/v1/mcp/servers' | '/api/v1/remote/connections';
export type Integration = {
  id: string; enabled: boolean; name?: string; command?: string; args?: string[]; tools?: unknown[];
  label?: string; base_url?: string; llama_cpp_compatible?: boolean; has_api_key?: boolean; api_key?: string;
};
export type SettingsPath = '/api/v1/runtime/settings' | '/api/v1/preferences/agent' | '/api/v1/preferences/computer';
export function daemonClient(fetch: Request, credential: Credential) {
  const json = async <T>(path: string, init: MobileRequestInit = {}): Promise<T> => {
    return (await request(fetch, credential.origin, path, init, credential.apiKey)).json() as Promise<T>;
  };
  const post = (body: object, signal?: AbortSignal) => ({ method: 'POST', body: JSON.stringify(body), signal });
  const messagesPath = (id: string) => `/api/v1/conversations/${encodeURIComponent(id)}/messages`;
  const zotMessagePage = (id: string, limit = 120, offset = 0, signal?: AbortSignal) =>
    json<ZotMessagePage>(`/api/v1/automations/agents/${encodeURIComponent(id)}/messages?limit=${limit}${offset ? `&offset=${offset}` : ''}`, { signal });
  const createMessage = (id: string, message: {
    parent_id: string | null; role: string; content: unknown; model?: string;
    tool_calls?: unknown[] | null; tool_call_id?: string | null; source?: string; metadata?: object;
  }) => json<Message>(messagesPath(id), post(message));
  /** Null from a host without users: nothing there waits behind another user. */
  const queue = async (): Promise<QueueStatus | null> => {
    try {
      return await json<QueueStatus>('/api/v1/queue');
    } catch (cause) {
      if (olderHost(cause)) return null;
      throw cause;
    }
  };
  return {
    async integrations(path: IntegrationPath) {
      return (await json<{ data: Integration[] }>(path)).data;
    },
    async changeIntegration(path: IntegrationPath, old: Integration | undefined, next?: Integration) {
      const id = old?.id ?? next?.id;
      if (!id || !/^[a-zA-Z0-9_-]+$/.test(id) || (next && next.id !== id)) throw Error('Use a stable ID with letters, digits, underscores or hyphens.');
      if (path === '/api/v1/remote/connections' && id !== id.toLowerCase()) throw Error('Use lowercase letters in provider IDs.');
      const current = (await this.integrations(path)).find(entry => entry.id === id);
      if (JSON.stringify(current) !== JSON.stringify(old)) throw Error('This ID is in use or changed on the host. Reload and try again.');
      const mcp = path === '/api/v1/mcp/servers';
      if (!next && !old) throw Error('Select a server.');
      if (!mcp && old?.has_api_key && next && old.base_url !== next.base_url && next.api_key === undefined)
        throw Error('Enter a new key or clear the old one before changing the URL.');
      await request(fetch, credential.origin, path + ((!next || (old && mcp)) ? '/' + id : ''), {
        method: !next ? 'DELETE' : mcp && !old ? 'POST' : 'PUT', body: JSON.stringify(next),
      }, credential.apiKey);
    },
    async audioFeatures(): Promise<AudioFeatures> {
      return (await json<{ features?: AudioFeatures }>('/api/v1/capabilities')).features ?? {};
    },
    runtimeSettings: (path: SettingsPath = '/api/v1/runtime/settings') => json<HostSettings>(path),
    async saveDefaults(initial: HostSettings, edits: HostSettings, path: SettingsPath = '/api/v1/runtime/settings') {
      const latest = await json<HostSettings>(path);
      return json<HostSettings>(path, { method: 'PUT', body: JSON.stringify(mergeSettings(initial, edits, latest)) });
    },
    transcribe: (wav: string, engine?: string) => json<{ text: string }>('/v1/audio/transcriptions',
      post({ file_base64: wav, mime_type: 'audio/wav', stream: false, engine })),
    startVoice: (model?: string, persona?: string) => json<VoiceSession>(sessions,
      post({ supported_protocols: ['openai-realtime-duplex'], model_id: model || undefined, persona_text: persona?.trim() || undefined })),
    stopVoice: (id: string) => request(fetch, credential.origin, sessionPath(id), { method: 'DELETE' }, credential.apiKey),
    voiceTool: (id: string, call: { call_id: string; name: string; arguments: unknown }) =>
      json<{ ok: boolean; output: string }>(sessionPath(id) + '/tools/execute', post(call)),
    acceptFish: (license_id: string, version: string) => json('/api/v1/voice/license-consent', post({ license_id, version })),
    queueSpeech: (repo_id: string, engine: 'fish-mlx' | 'vllm-omni' | 'streaming-asr') =>
      json('/api/v1/models/download/queue/snapshot/' + encodeURIComponent(engine), post({ repo_id, engine, revision: 'main' })),
    async verify(): Promise<Host> {
      await verifyPublicIdentity(fetch, credential.origin, credential.instanceId);
      const info = await json<{
        product: string; management_api: { major: number };
        daemon: { instance_id: string; display_name: string };
        client: { scopes: PairingScope[] };
        user?: unknown;
      }>('/api/v1/daemon/info');
      if (info?.product !== 'brazier' || info.management_api?.major !== 1 || !info.daemon?.display_name ||
          !scopesAreValid(info.client?.scopes)) throw new DaemonError('The address does not serve a compatible Brazier host.');
      assertIdentity(info.daemon.instance_id, credential.instanceId);
      if (!info.client.scopes.includes('inference')) throw new DaemonError('This device does not have inference access.', 403);
      const user = hostUser(info.user);
      return { displayName: info.daemon.display_name, scopes: info.client.scopes, ...(user ? { user } : {}) };
    },
    loadedModel: async () => (await json<{ model_id: string | null }>('/api/v1/models/loaded')).model_id,
    async models(refresh = false): Promise<Model[]> {
      return (await json<{ data: Model[] }>(refresh ? '/v1/models?refresh=true' : '/v1/models')).data.filter(isChatModel);
    },
    /** `onWaiting` hears when the load is held behind another user's request, and when its turn comes.
     *  `interrupt` agrees to stop this user's own running work; see `interruptsRunningWork`. */
    async prepare(modelId: string, signal?: AbortSignal, onWaiting?: (waiting: boolean) => void, interrupt = false): Promise<unknown> {
      const load = json('/api/v1/models/prepare', {
        ...post({ model_id: modelId, mode: 'chat' }, signal),
        ...(interrupt ? { headers: { 'x-brazier-confirm-interrupt': 'true' } } : {}),
      });
      if (!onWaiting) return load;
      let waiting = false;
      const poll = setInterval(() => {
        void queue().then((status) => {
          const next = status?.waiting_for_other_user === true;
          if (next !== waiting) { waiting = next; onWaiting(next); }
        }, () => undefined);
      }, QUEUE_POLL_MS);
      try {
        return await load;
      } finally {
        clearInterval(poll);
      }
    },
    queue,
    /** The owner's view of the host's users. Needs the owner's device and management access. */
    users: () => json<{ data: ManagedUser[]; agent_access_warning?: string }>('/api/v1/auth/users'),
    createUser: (name: string) => json<ManagedUser>('/api/v1/auth/users', post({ name })),
    updateUser: (id: string, change: { name?: string; agent_allowed?: boolean; remote_computer_use?: boolean }) =>
      json<ManagedUser>(`/api/v1/auth/users/${encodeURIComponent(id)}`, { method: 'PATCH', body: JSON.stringify(change) }),
    /** Starts a five-minute, one-time invitation for a device that will belong to `userId`. */
    async createPairing(userId: string, clientName: string, scopes: PairingScope[]): Promise<{
      pairing: { id: string; scopes: PairingScope[]; expires_at: number }; code: string; warnings: PairingWarning[];
    }> {
      const data = await json<{ pairing?: { id?: unknown; scopes?: unknown; expires_at?: unknown }; code?: unknown; warnings?: unknown }>(
        '/api/v1/auth/pairings', post({ client_name: clientName, scopes, ttl_seconds: 300, user_id: userId }));
      const { pairing, code } = data;
      if (typeof pairing?.id !== 'string' || typeof code !== 'string' || !Number.isSafeInteger(pairing.expires_at) ||
          !Array.isArray(pairing.scopes) || !pairing.scopes.every((scope) => PAIRING_SCOPES.includes(scope))) {
        throw new DaemonError('The host returned an invalid invitation.');
      }
      return {
        pairing: { id: pairing.id, scopes: pairing.scopes as PairingScope[], expires_at: pairing.expires_at as number },
        code, warnings: pairingWarnings(data.warnings),
      };
    },
    async cancelPairing(id: string): Promise<void> {
      // Answers 204 with no body.
      await request(fetch, credential.origin, `/api/v1/auth/pairings/${encodeURIComponent(id)}`, { method: 'DELETE' }, credential.apiKey);
    },
    async removeUser(id: string): Promise<void> {
      await json(`/api/v1/auth/users/${encodeURIComponent(id)}`, { method: 'DELETE' });
    },
    /** Newest first. With a query: those whose title or messages contain it. */
    async conversations(query = '', signal?: AbortSignal): Promise<Conversation[]> {
      const search = query.trim();
      return (await json<{ data: Conversation[] }>(
        `/api/v1/conversations${search ? `?q=${encodeURIComponent(search)}&include_matches=false` : ''}`, { signal })).data;
    },
    createConversation: (title: string) => json<Conversation>(
      '/api/v1/conversations', post({ title: Array.from(title).slice(0, 72).join('') })),
    async suggestTitle(chat: Conversation, model: string, prompt: string, answer: string) {
      const clip = (s: string) => Array.from(s).slice(0, 600).join('');
      const result = await json<{ choices?: { message?: { content?: string } }[] }>('/v1/chat/completions', post({
        model, tool_choice: 'none', enable_reasoning: false, max_tokens: 32, stream: false,
        messages: [
          { role: 'system', content: 'Write a title of 3 to 6 words. Return only the title without quotes, labels or punctuation.' },
          { role: 'user', content: 'User: ' + clip(prompt) + '\nAssistant: ' + clip(answer) },
        ],
      }));
      const title = result.choices?.[0]?.message?.content?.trim().split('\n')[0].replace(/^["' .]+|["' .]+$/g, '').slice(0, 72);
      if (!title || title.startsWith('<')) return;
      const latest = await json<Conversation>('/api/v1/conversations/' + encodeURIComponent(chat.id));
      if (latest.title === chat.title) return this.renameConversation(chat.id, title);
    },
    async renameConversation(id: string, title: string): Promise<Conversation> {
      const next = conversationTitle(title);
      if (!next) throw new DaemonError('Enter a title.');
      return json<Conversation>(`/api/v1/conversations/${encodeURIComponent(id)}`,
        { method: 'PATCH', body: JSON.stringify({ title: next }) });
    },
    async deleteConversation(id: string): Promise<void> {
      try {
        await json(`/api/v1/conversations/${encodeURIComponent(id)}`, { method: 'DELETE' });
      } catch (cause) {
        // Already deleted from the desktop app or another phone.
        if (!(cause instanceof DaemonError && cause.status === 404)) throw cause;
      }
    },
    async messages(id: string): Promise<Message[]> {
      return (await json<{ data: Message[] }>(messagesPath(id))).data;
    },
    createMessage,
    async appendUserMessage(id: string, viewedBranch: readonly Message[], content: unknown) {
      const user = await createMessage(id, { parent_id: viewedBranch.at(-1)?.id ?? null, role: 'user', content });
      return { user, history: [...viewedBranch, user] };
    },
    /** Stores a file on the host for a message to name. */
    async uploadAttachment(file: { base64: string; mimeType: string; name: string }, signal?: AbortSignal): Promise<Attachment> {
      const stored = await json<{ sha256?: unknown; mime_type?: unknown; created?: unknown }>('/api/v1/blobs', post({
        mime_type: file.mimeType || 'application/octet-stream', data_base64: file.base64, filename: file.name,
      }, signal));
      if (typeof stored?.sha256 !== 'string' || !/^[0-9a-f]{64}$/.test(stored.sha256)) throw new DaemonError('The host did not keep the file.');
      return {
        id: `${stored.sha256}-${Date.now()}-${Math.random().toString(36).slice(2)}`, name: file.name, sha256: stored.sha256,
        type: file.mimeType || (typeof stored.mime_type === 'string' ? stored.mime_type : 'application/octet-stream'),
        ...(stored.created === true ? { created: true } : {}),
      };
    },
    /** Deletes an uploaded file no saved message names. A host too old to delete uploads keeps it. */
    async deleteAttachment(sha256: string): Promise<void> {
      try {
        await json(`/api/v1/blobs/${encodeURIComponent(sha256)}`, { method: 'DELETE' });
      } catch (cause) {
        if (!(cause instanceof DaemonError && (cause.status === 404 || cause.status === 405))) throw cause;
      }
    },
    /** What `model` can be sent on this host, as the desktop app decides it. A host that cannot say takes documents only. */
    async attachmentSupport(model: Model | undefined): Promise<AttachmentSupport> {
      type Features = { video_preprocess?: boolean; audio_interfaces?: { batch_asr?: { available?: boolean } } };
      const features = await json<{ features?: Features }>('/api/v1/capabilities').then((body): Features => body?.features ?? {}, (cause): Features => {
        if (cause instanceof DaemonError && cause.status === 401) throw cause;
        return {};
      });
      const image = !!model?.capabilities?.input_modalities?.includes('image');
      return {
        image, audio: !!features.audio_interfaces?.batch_asr?.available || model?.capabilities?.audio_input === 'native',
        video: !!features.video_preprocess && image,
      };
    },
    async tools(): Promise<Tool[]> {
      return (await json<{ data: Tool[] }>('/api/v1/tools')).data;
    },
    async memories(query?: string, limit = 100): Promise<Memory[]> {
      const search = query ? `&q=${encodeURIComponent(query)}` : '';
      return (await json<{ data: Memory[] }>(`/api/v1/memories?limit=${limit}${search}`)).data;
    },
    async removeMemory(id: string): Promise<void> {
      await json(`/api/v1/memories/${encodeURIComponent(id)}`, { method: 'DELETE' });
    },
    /** The caller's own setting. A host before users keeps one setting, readable with management access only. */
    async memoryPreference(): Promise<MemoryPreference> {
      try {
        return await json<MemoryPreference>(MEMORY_SETTINGS);
      } catch (cause) {
        if (!olderHost(cause)) throw cause;
        return json<MemoryPreference>('/api/v1/preferences/memory');
      }
    },
    /** Turns the caller's memory on or off; the other settings keep their values. */
    async setMemoryEnabled(enabled: boolean): Promise<MemoryPreference> {
      try {
        return await json<MemoryPreference>(MEMORY_SETTINGS, { method: 'PUT', body: JSON.stringify({ enabled }) });
      } catch (cause) {
        if (!olderHost(cause)) throw cause;
        throw new DaemonError('This host runs an older Brazier. Update it to change memory from here.', 404);
      }
    },
    recall(prompt: string, canUpdate = true): Promise<string | null> {
      return recallMemories(this, prompt, undefined, canUpdate);
    },
    wikipediaLibrary: (refresh = false) =>
      json<WikipediaLibrary>(`/api/v1/knowledge/wikipedia${refresh ? '?refresh=true' : ''}`),
    installWikipedia: (id: string) =>
      json<{ job_id: string; status: string }>('/api/v1/knowledge/wikipedia/install', post({ id })),
    removeWikipedia: (id: string) =>
      json<{ removed: string }>(`/api/v1/knowledge/wikipedia/${encodeURIComponent(id)}`, { method: 'DELETE' }),
    kiwixLibrary: (refresh = false) =>
      json<KiwixLibrary>(`/api/v1/knowledge/kiwix${refresh ? '?refresh=true' : ''}`),
    installKiwix: (id: string) =>
      json<{ job_id: string; status: string }>('/api/v1/knowledge/kiwix/install', post({ id })),
    removeKiwix: (id: string) =>
      json<{ removed: string }>(`/api/v1/knowledge/kiwix/${encodeURIComponent(id)}`, { method: 'DELETE' }),
    knowledgePacks: (refresh = false) =>
      json<KnowledgePackLibrary>(`/api/v1/knowledge/packs${refresh ? '?refresh=true' : ''}`),
    installKnowledgePack: (id: string) =>
      json<{ job_id: string; status: string }>('/api/v1/knowledge/packs/install', post({ id })),
    removeKnowledgePack: (id: string) =>
      json<{ removed: string }>(`/api/v1/knowledge/packs/${encodeURIComponent(id)}`, { method: 'DELETE' }),
    downloadJobs: () => json<{ data: DownloadJob[] }>('/api/v1/models/downloads').then((body) => body.data),
    pauseDownload: (jobId: string) => json('/api/v1/models/download/pause', post({ job_id: jobId })),
    resumeDownload: (jobId: string) => json('/api/v1/models/download/resume', post({ job_id: jobId })),
    cancelDownload: (jobId: string) => json('/api/v1/models/download/cancel', post({ job_id: jobId })),
    /** Every model on the host, whatever it is for. Chat lists only the ones it can talk to. */
    async library(): Promise<HostModel[]> {
      return (await json<{ data: HostModel[] }>('/v1/models')).data;
    },
    removeModel: (modelId: string) =>
      json<{ deleted: string }>('/api/v1/models', { method: 'DELETE', body: JSON.stringify({ model_id: modelId }) }),
    modelSettings: () => json<ModelSettings>('/api/v1/models/settings'),
    async saveModelProfile(modelId: string, profile: ModelProfile): Promise<Record<string, ModelProfile>> {
      return (await json<{ models: Record<string, ModelProfile> }>('/api/v1/models/settings',
        { method: 'PUT', body: JSON.stringify({ model_id: modelId, profile }) })).models;
    },
    async resetModelProfile(modelId: string): Promise<Record<string, ModelProfile>> {
      return (await json<{ models: Record<string, ModelProfile> }>(
        '/api/v1/models/settings/reset', post({ model_id: modelId }))).models;
    },
    draftOptions: (modelId: string) =>
      json<DraftOptions>(`/api/v1/models/draft-options?model_id=${encodeURIComponent(modelId)}`),
    chatTemplate: (modelId: string) =>
      json<ChatTemplate>(`/api/v1/models/chat-template?model_id=${encodeURIComponent(modelId)}`),
    async adapters(): Promise<Adapter[]> {
      return (await json<{ data: Adapter[] }>('/api/v1/adapters')).data;
    },
    async hostDefaults(): Promise<HostDefaults & { hardware: HostHardware }> {
      const [settings, hardware] = await Promise.all([
        json<HostDefaults['settings']>('/api/v1/runtime/settings'), json<HostHardware>('/api/v1/hardware'),
      ]);
      return { settings, hardware };
    },
    async searchHub(query: string, engine: string, signal?: AbortSignal): Promise<HubModel[]> {
      return (await json<{ data: HubModel[] }>(
        `/api/v1/huggingface/models?q=${encodeURIComponent(query)}&engine=${encodeURIComponent(engine)}&limit=40`, { signal })).data;
    },
    hubFiles: (repoId: string, engine: 'llama.cpp' | 'whisper.cpp' = 'llama.cpp', signal?: AbortSignal) => json<HubFiles>(
      `/api/v1/huggingface/models/${repoPath(repoId)}/files${engine === 'whisper.cpp' ? '?engine=whisper.cpp' : ''}`, { signal }),
    modelTrust: (repoId: string, signal?: AbortSignal) => json<ModelTrust>(`/api/v1/huggingface/models/${repoPath(repoId)}/trust`, { signal }),
    hubToken: () => json<TokenStatus>('/api/v1/huggingface/token'),
    saveHubToken: (token: string) => json('/api/v1/huggingface/token', { method: 'PUT', body: JSON.stringify({ token }) }),
    clearHubToken: () => json('/api/v1/huggingface/token', { method: 'DELETE' }),
    queueModelDownload: (repoId: string, filename: string, engine: 'llama.cpp' | 'whisper.cpp', download_group?: string) => json<{ job_id: string }>(
      '/api/v1/models/download/queue', post({ repo_id: repoId, filename, revision: 'main', engine, download_group })),
    queueSnapshot: (repoId: string, engine: 'mlx-lm' | 'mlx-vlm') => json<{ job_id: string }>(
      '/api/v1/models/download/queue/snapshot/mlx', post({ repo_id: repoId, engine })),
    dismissDownload: (jobId: string) => json('/api/v1/models/download/dismiss', post({ job_id: jobId })),
    clearFinishedDownloads: () => json('/api/v1/models/downloads/finished', { method: 'DELETE' }),
    recommendations: () => json<Recommendations>('/api/v1/recommendations'),
    startSetup: (setup: SetupRequest) => json('/api/v1/recommendations/setups', post(setup)),
    /** Listing the installs is also what makes the host move each one on: finish it, or start its runtime build. */
    async setups(): Promise<Setup[]> {
      return (await json<{ data: Setup[] }>('/api/v1/recommendations/setups')).data;
    },
    async bundles(): Promise<Bundle[]> {
      return (await json<{ data: Bundle[] }>('/api/v1/models/sdcpp/catalog')).data;
    },
    acceptBundleLicense: (bundleId: string) => json('/api/v1/models/sdcpp/consent', post({ bundle_id: bundleId })),
    queueBundle: (target: { id: string } | { bundle: Bundle }) =>
      json<{ job_id: string }>('/api/v1/models/sdcpp/install/queue', post(target)),
    /** `tools` are the names the host may run for the model; omit or pass none for a plain chat. */
    async chat(
      model: string, messages: OpenAiMessage[], signal: AbortSignal, events: ChatEvents | ChatEvents['onToken'],
      tools: readonly string[] = [], turn?: HostTurn,
    ): Promise<string> {
      const response = await request(fetch, credential.origin, '/v1/chat/completions', {
        ...post({
          model, messages: messages.map(({ parts, ...message }) => parts ? { ...message, content: parts } : message), stream: true,
          ...(tools.length ? { builtin_tools: true, builtin_tool_names: tools } : {}),
          // The host offers the model save_memory and recall_memory, and runs them, when its memory is on.
          brazier_memory: turn ? { source_conversation_id: turn.conversation, source_message_id: turn.parent } : {},
        }, signal),
        headers: {
          accept: 'text/event-stream', 'x-brazier-mode': 'chat',
          ...(turn ? { 'x-brazier-conversation': turn.conversation, 'x-brazier-parent-message': turn.parent } : {}),
        },
      }, credential.apiKey);
      if (!response.body) throw new DaemonError('The host did not return a chat stream.');
      return consumeChatStream(response.body, signal, events, CHAT_STALL_MS);
    },
    turnProgress: (id: string) => json<TurnProgress>(turnPath(id) + '?preview=true'),
    async turnActive(id: string, waitSeconds = 0): Promise<boolean> {
      return await this.turnState(id, waitSeconds) === 'active';
    },
    /** As `turnActive`, telling a host that does not save replies itself (`unsupported`) from an idle one. */
    async turnState(id: string, waitSeconds = 0): Promise<'active' | 'idle' | 'unsupported'> {
      try {
        return (await json<{ active?: boolean }>(turnPath(id, waitSeconds))).active === true ? 'active' : 'idle';
      } catch (cause) {
        if (cause instanceof DaemonError && (cause.status === 404 || cause.status === 405)) return 'unsupported';
        throw cause;
      }
    },
    /** Stops the reply the host is writing for the conversation. */
    async cancelTurn(id: string): Promise<void> {
      await json(`/api/v1/conversations/${encodeURIComponent(id)}/turn/cancel`, post({}));
    },
    automationsOverview: () => json<AutomationsOverview>('/api/v1/automations/overview'),
    zotMessagePage,
    async zotMessages(agentId: string, limit = 120, signal?: AbortSignal): Promise<ZotMessage[]> {
      return (await zotMessagePage(agentId, limit, 0, signal)).data;
    },
    markZotMessagesRead: (agentId: string, through?: string) => {
      const path = `/api/v1/automations/agents/${encodeURIComponent(agentId)}/messages/read`;
      return json<{ marked_read: number; remaining_unread?: number }>(
        through ? `${path}?through=${encodeURIComponent(through)}` : path, { method: 'POST' });
    },
    async streamZotMessage(
      agentId: string,
      content: string,
      onEvent: (event: ZotChatStreamEvent) => void,
      options?: { model?: string | null; signal?: AbortSignal },
    ): Promise<void> {
      const signal = options?.signal ?? new AbortController().signal;
      const response = await request(fetch, credential.origin, `/api/v1/automations/agents/${encodeURIComponent(agentId)}/messages/stream`, {
        ...post({ content, ...(options?.model ? { model: options.model } : {}) }, signal),
        headers: { accept: 'text/event-stream' },
      }, credential.apiKey);
      if (!response.body) throw new DaemonError('The host did not return a Zot stream.');
      await consumeZotStream(response.body, signal, onEvent, CHAT_STALL_MS, agentId);
    },
    zotTurnWatch(agentId: string): ZotTurnWatch {
      return {
        url: credential.origin + zotTurnPath(agentId, 3600),
        headers: { Authorization: `Bearer ${credential.apiKey}` },
        ...(credential.certificateSha256 ? { pin: credential.certificateSha256 } : {}),
      };
    },
    async zotTurnActive(agentId: string, waitSeconds = 0, signal?: AbortSignal): Promise<boolean> {
      try {
        return (await json<{ active?: boolean }>(zotTurnPath(agentId, waitSeconds), { signal })).active === true;
      } catch (cause) {
        if (olderHost(cause)) return false;
        throw cause;
      }
    },
    steerGoal: (goalId: string, note: string) =>
      json<PersistentGoal>(`/api/v1/automations/goals/${encodeURIComponent(goalId)}/steer`, post({ note })),
    runGoal: (goalId: string) =>
      json<AutomationActivity>(`/api/v1/automations/goals/${encodeURIComponent(goalId)}/run`, { method: 'POST' }),
    updateGoal: (
      goalId: string,
      patch: Partial<Pick<PersistentGoal, 'title' | 'instructions' | 'success_criteria' | 'status' | 'cadence_minutes'>>,
    ) => json<PersistentGoal>(`/api/v1/automations/goals/${encodeURIComponent(goalId)}`, {
      method: 'PATCH', body: JSON.stringify(patch),
    }),
    updateAutomationSettings: (patch: Partial<AutomationSettings>) =>
      json<AutomationSettings>('/api/v1/automations/settings', {
        method: 'PUT', body: JSON.stringify(patch),
      }),
  };
}

export function messageText(content: unknown): string {
  if (typeof content === 'string') return content;
  if (!Array.isArray(content)) return '';
  return content.flatMap((part) => part?.type === 'text' && typeof part.text === 'string' ? [part.text] : []).join('\n');
}

const hiddenStatus = (message: Message) => ['queued', 'superseded'].includes(message.status ?? '');

/** The messages from the start of the conversation to `tip`; without one, to the newest message. */
export function chatBranch(messages: Message[], tip?: string | null): Message[] {
  const byId = new Map(messages.map((message) => [message.id, message]));
  const branch: Message[] = [];
  const seen = new Set<string>();
  let next = (tip ? byId.get(tip) : undefined) ?? messages.filter((message) => !hiddenStatus(message)).at(-1);
  while (next && !seen.has(next.id)) {
    seen.add(next.id);
    branch.push(next);
    next = next.parent_id ? byId.get(next.parent_id) : undefined;
  }
  return branch.reverse();
}

/** The newest message reached from `start` by following the newest reply at each step, as the desktop app does. */
export function latestBranchTip(messages: readonly Message[], start: string): string {
  const newest = new Map<string, string>();
  for (const message of messages) if (message.parent_id && !hiddenStatus(message)) newest.set(message.parent_id, message.id);
  const seen = new Set<string>();
  let current = start;
  while (!seen.has(current) && newest.has(current)) { seen.add(current); current = newest.get(current)!; }
  return current;
}

/**
 * The branch to show after the conversation was read again: the one being viewed, with whatever was added to its
 * end. Without a viewed message, or once it is gone, the newest branch.
 */
export function viewedBranch(messages: Message[], viewed?: string | null): Message[] {
  return viewed && messages.some(({ id }) => id === viewed) ? chatBranch(messages, latestBranchTip(messages, viewed)) : chatBranch(messages);
}

/** The alternatives to one message, oldest first, including the message itself. */
export function branchSiblings(messages: readonly Message[], id: string): Message[] {
  const message = messages.find((candidate) => candidate.id === id);
  if (!message) return [];
  return messages.filter((candidate) => candidate === message || (!hiddenStatus(candidate) && candidate.parent_id === message.parent_id &&
    (message.parent_id !== null || candidate.role === message.role)));
}

/** Build the visible sibling lists once for a transcript, without copying one list per message. */
export function indexBranchSiblings(messages: readonly Message[]) {
  const roots = new Map<string, Message[]>();
  const children = new Map<string, Message[]>();
  const byId = new Map<string, Message[]>();
  for (const message of messages) {
    if (hiddenStatus(message)) continue;
    const groups = message.parent_id === null ? roots : children;
    const key = message.parent_id ?? message.role;
    let siblings = groups.get(key);
    if (!siblings) { siblings = []; groups.set(key, siblings); }
    siblings.push(message);
    byId.set(message.id, siblings);
  }
  // An explicitly viewed superseded message still includes itself among its alternatives.
  return (id: string) => byId.get(id) ?? branchSiblings(messages, id);
}

const blobPart = (part: unknown) => (part as { type?: unknown })?.type === 'brazier_blob';
/** A file read on this device: its text is in the message. */
const filePart = (part: unknown): TextAttachment | null => {
  const file = (part as { type?: unknown; brazier_text?: Partial<TextAttachment> })?.type === 'brazier_text'
    ? (part as { brazier_text?: Partial<TextAttachment> }).brazier_text : null;
  return typeof file?.name === 'string' && typeof file.text === 'string' ? {
    name: file.name, text: file.text, mime_type: typeof file.mime_type === 'string' ? file.mime_type : 'text/plain',
    lines: Number(file.lines) || file.text.split('\n').length, characters: Number(file.characters) || file.text.length,
    truncated: file.truncated === true,
  } : null;
};
const textPart = (part: unknown) => (part as { type?: unknown })?.type === 'text' && typeof (part as { text?: unknown }).text === 'string';
// Media right after a tool result, in a user-role message, is the host handing it to the model, not something the user sent.
const hostHandover = (branch: readonly Message[], index: number) =>
  branch[index].role === 'user' && branch[index - 1]?.role === 'tool' && typeof branch[index].content !== 'string';
/** Whether the message is text, or text and attached files: what this app can send again. */
const resendable = (content: unknown) => typeof content === 'string' ||
  (Array.isArray(content) && content.length > 0 && content.every((part) => textPart(part) || blobPart(part) || filePart(part)));

/**
 * Where a branch can be switched: each message the user sent, and the first message of each reply (a reply with
 * tool rounds is several messages, switched as one). Keyed by the last message of the turn, under which the
 * switch is shown.
 */
export function branchPoints(branch: readonly Message[]): Map<string, string> {
  const points = new Map<string, string>();
  let root: string | null = null;
  let last: string | null = null;
  branch.forEach((message, index) => {
    if (message.role === 'user' && !hostHandover(branch, index)) {
      if (root && last) points.set(last, root);
      root = last = null;
      points.set(message.id, message.id);
      return;
    }
    root ??= message.id;
    last = message.id;
  });
  if (root && last) points.set(last, root);
  return points;
}

/** The content of a message the user sends: plain text, or text and files as the desktop app saves them. */
export function userContent(text: string, attachments: readonly Attachment[] = []): string | object[] {
  if (!attachments.length) return text;
  return [
    ...(text ? [{ type: 'text', text }] : []),
    ...attachments.map(({ sha256, type, name, text: file }) => file ? { type: 'brazier_text', brazier_text: file }
      : { type: 'brazier_blob', brazier_blob: { sha256, mime_type: type, name } }),
  ];
}

/** The files sent with a message, for sending them again with an edit. */
export function attachmentsOf(content: unknown): Attachment[] {
  if (!Array.isArray(content)) return [];
  return content.flatMap((part, index): Attachment[] => {
    const file = filePart(part);
    if (file) return [{ id: `text-${index}-${file.name}`, sha256: '', type: file.mime_type, name: file.name, text: file }];
    const blob = blobPart(part) ? (part as { brazier_blob?: { sha256?: unknown; mime_type?: unknown; name?: unknown } }).brazier_blob : null;
    if (typeof blob?.sha256 !== 'string' || typeof blob.mime_type !== 'string') return [];
    const kind = blob.mime_type.split('/')[0];
    return [{
      id: `${blob.sha256}-${index}`, sha256: blob.sha256, type: blob.mime_type,
      name: typeof blob.name === 'string' && blob.name ? blob.name : ['image', 'audio', 'video'].includes(kind) ? kind : 'attachment',
    }];
  });
}

/**
 * The conversation up to the user message the shown reply answers, for writing that reply again; null when
 * there is no reply to redo. The old reply stays saved as another branch, as on the desktop app.
 */
export function regenerationPoint(branch: readonly Message[]): { user: Message; history: Message[] } | null {
  const at = branch.map(({ role }, index) => role === 'user' && !hostHandover(branch, index)).lastIndexOf(true);
  if (at < 0 || at === branch.length - 1 || !resendable(branch[at].content)) return null;
  return { user: branch[at], history: branch.slice(0, at + 1) };
}

const wireContent = (content: unknown) => typeof content === 'string' ? content : JSON.stringify(content ?? '');

export function chatContext(messages: Message[]): OpenAiMessage[] {
  return messages.flatMap((message): OpenAiMessage[] => {
    if (message.role === 'tool') {
      return message.tool_call_id
        ? [{ role: 'tool', tool_call_id: message.tool_call_id, content: wireContent(message.content) }] : [];
    }
    if (message.role === 'assistant' && message.tool_calls?.length) {
      return [{ role: 'assistant', content: wireContent(message.content), tool_calls: message.tool_calls }];
    }
    if (!['system', 'user', 'assistant'].includes(message.role)) return [];
    // A file read on this device is given to the model as its text, after what the user wrote.
    const read = message.role === 'user' && Array.isArray(message.content) ? message.content.flatMap((part) => filePart(part) ?? []) : [];
    const content = [messageText(message.content), ...read.map(inlineText)].filter(Boolean).join('\n\n');
    // Files the user attached go to a host as it saved them; it reads them for the model.
    const files = message.role === 'user' && Array.isArray(message.content) ? message.content.filter(blobPart) : [];
    if (files.length) return [{ role: 'user', content, parts: [...(content.trim() ? [{ type: 'text', text: content }] : []), ...files] }];
    return content.trim() ? [{ role: message.role, content }] : [];
  });
}

/** Tool calls the model made in the saved messages, with each result filled in from its tool message. */
export function toolCallsOf(messages: readonly Message[]): Map<string, ToolCall[]> {
  const byMessage = new Map<string, ToolCall[]>();
  const byCall = new Map<string, ToolCall>();
  for (const message of messages) {
    if (message.role === 'assistant' && message.tool_calls?.length) {
      const calls = message.tool_calls.flatMap((value, index): ToolCall[] => {
        const call = value as { id?: unknown; function?: { name?: unknown; arguments?: unknown } };
        if (typeof call?.function?.name !== 'string') return [];
        const args = call.function.arguments;
        return [{
          call_id: typeof call.id === 'string' ? call.id : `${message.id}-${index}`, name: call.function.name,
          arguments: typeof args === 'string' ? args : JSON.stringify(args ?? {}), output: '', is_error: false,
        }];
      });
      for (const call of calls) byCall.set(call.call_id, call);
      byMessage.set(message.id, calls);
    } else if (message.role === 'tool' && message.tool_call_id) {
      const call = byCall.get(message.tool_call_id);
      if (!call) continue;
      call.output = messageText(message.content) || wireContent(message.content);
      // Saved results carry no flag; every tool reports a failure as text starting this way.
      call.is_error = call.output.startsWith('Error:');
    }
  }
  return byMessage;
}

/**
 * The host sends a keep-alive every ten seconds while a reply streams, so a stream silent for this long is a
 * connection that died without saying so: the phone changed networks, or the host went away.
 */
export const CHAT_STALL_MS = 45_000;

/** `stallMs`: how long the stream may stay silent before it is given up as unreachable. Unset, it may stay silent forever. */
async function readWithin(reader: ReadableStreamDefaultReader<Uint8Array>, stallMs?: number) {
  if (!stallMs) return reader.read();
  let timer: ReturnType<typeof setTimeout> | undefined;
  try {
    return await Promise.race([
      reader.read(),
      new Promise<never>((_, reject) => {
        timer = setTimeout(() => reject(new UnreachableError('The connection to the host went quiet.')), stallMs);
      }),
    ]);
  } finally {
    clearTimeout(timer);
  }
}

export async function consumeChatStream(
  body: ReadableStream<Uint8Array>, signal: AbortSignal, events: ChatEvents | ChatEvents['onToken'], stallMs?: number,
): Promise<string> {
  const { onToken, onReasoning, onToolCall, onTranscript, onStatus, onSaved, onGeneration } = typeof events === 'function' ? { onToken: events } as ChatEvents : events;
  const reader = body.getReader();
  const decoder = new TextDecoder();
  let result = '';
  let buffer = '';
  let completed = false;
  const cancel = () => { void reader.cancel().catch(() => undefined); };
  const checkAbort = () => {
    if (signal.aborted) throw new DaemonError('Chat stopped.');
  };
  signal.addEventListener('abort', cancel, { once: true });
  try {
    for (;;) {
      checkAbort();
      const chunk = await readWithin(reader, stallMs);
      checkAbort();
      if (chunk.done) throw new DaemonError('The chat stream closed before finishing.');
      buffer += decoder.decode(chunk.value, { stream: true });
      let separator: RegExpExecArray | null;
      while ((separator = /\r?\n\r?\n/.exec(buffer))) {
        const frame = buffer.slice(0, separator.index);
        buffer = buffer.slice(separator.index + separator[0].length);
        const data = frame.split(/\r?\n/).filter((line) => line.startsWith('data:'))
          .map((line) => line.slice(5).trimStart()).join('\n');
        if (!data) continue;
        if (data === '[DONE]') {
          completed = true;
          return result;
        }
        const payload = JSON.parse(data) as {
          error?: { message?: string } | string;
          choices?: { delta?: { content?: string; reasoning_content?: string; tool_calls?: { function?: { name?: string } }[] }; finish_reason?: string | null }[];
          brazier?: {
            generation?: GenerationStats;
            tool_call?: ToolCall; transcript_message?: TranscriptMessage;
            saved_messages?: Message[];
            load?: { message?: string; phase?: string }; prefill?: { total?: number; cached?: number; processed?: number };
          };
        };
        if (payload.error) {
          const message = typeof payload.error === 'string' ? payload.error : payload.error.message ?? 'Chat generation failed.';
          // The owner removed this phone's user while the turn waited; its devices went with it.
          if (/^user does not exist\b/i.test(message)) throw new DaemonError('This device is no longer authorized. Pair again.', 401);
          throw new DaemonError(message);
        }
        // Each notice is also a sign of life: a turn waiting behind another user's is not a silent stream.
        if (payload.brazier?.load?.message) onStatus?.(payload.brazier.load.message, payload.brazier.load.phase === 'queued');
        if (payload.brazier?.generation) onGeneration?.(payload.brazier.generation);
        const prefill = payload.brazier?.prefill;
        if (prefill?.total) {
          onStatus?.(`Reading the conversation… ${Math.min(100,
            Math.round(100 * ((prefill.cached ?? 0) + (prefill.processed ?? 0)) / prefill.total))}%`);
        }
        if (payload.brazier?.saved_messages) onSaved?.(payload.brazier.saved_messages);
        if (payload.brazier?.tool_call) onToolCall?.(payload.brazier.tool_call);
        if (payload.brazier?.transcript_message) {
          // Text the model wrote before calling tools is saved with that round, so the reply restarts after it.
          if (payload.brazier.transcript_message.role === 'assistant') result = '';
          onTranscript?.(payload.brazier.transcript_message);
        }
        const choice = payload.choices?.[0];
        if (choice?.finish_reason === 'tool_calls' && choice.delta?.tool_calls?.length) {
          const names = choice.delta.tool_calls.map((call) => call.function?.name ?? 'unknown').join(', ');
          throw new DaemonError(`The model asked for tools this app cannot run: ${names}.`);
        }
        // The host streams a call as the model writes it and runs it afterwards; name it while it runs.
        const calling = choice?.finish_reason ? undefined : choice?.delta?.tool_calls?.find((call) => call.function?.name);
        if (calling) onStatus?.(`Calling ${calling.function!.name}…`);
        if (choice?.delta?.reasoning_content) onReasoning?.(choice.delta.reasoning_content);
        const token = choice?.delta?.content;
        if (token) {
          result += token;
          onToken(token);
          checkAbort();
        }
      }
    }
  } finally {
    signal.removeEventListener('abort', cancel);
    if (!completed && !signal.aborted) cancel();
    reader.releaseLock();
  }
}

export async function consumeZotStream(
  body: ReadableStream<Uint8Array>,
  signal: AbortSignal,
  onEvent: (event: ZotChatStreamEvent) => void,
  stallMs?: number,
  agentId?: string,
): Promise<void> {
  let replied = false;
  await consumeEventStream<ZotChatStreamEvent>(body, signal, parsed => {
    if (parsed.type === 'assistant_message' || parsed.type === 'user_message') {
      if (!parsed.message?.id || (agentId && parsed.message.agent_id !== agentId)) return false;
      if (parsed.type === 'assistant_message') replied = true;
    }
    onEvent(parsed);
    if (parsed.type === 'error') throw new DaemonError(parsed.message || 'Zot reply failed.');
    return parsed.type === 'done';
  }, stallMs, 'Zot reply stopped.');
  // The host persists the assistant message before sending it. A clean socket
  // close by itself doesn't acknowledge a turn.
  if (!replied) throw new DaemonError('The connection closed before the reply was confirmed. Check messages before sending again.');
}

export async function consumeEventStream<T>(
  body: ReadableStream<Uint8Array>, signal: AbortSignal, receive: (event: T) => boolean,
  stallMs?: number, stopped = 'Stream stopped.',
): Promise<void> {
  const reader = body.getReader();
  const decoder = new TextDecoder();
  let buffer = '';
  let completed = false;
  const cancel = () => { void reader.cancel().catch(() => undefined); };
  const checkAbort = () => {
    if (signal.aborted) throw new DaemonError(stopped);
  };
  signal.addEventListener('abort', cancel, { once: true });
  try {
    for (;;) {
      checkAbort();
      const chunk = await readWithin(reader, stallMs);
      checkAbort();
      if (chunk.done) {
        completed = true;
        return;
      }
      buffer += decoder.decode(chunk.value, { stream: true });
      let separator: RegExpExecArray | null;
      while ((separator = /\r?\n\r?\n/.exec(buffer))) {
        const frame = buffer.slice(0, separator.index);
        buffer = buffer.slice(separator.index + separator[0].length);
        const data = frame.split(/\r?\n/).filter((line) => line.startsWith('data:'))
          .map((line) => line.slice(5).trimStart()).join('\n');
        if (!data) continue;
        let parsed: T;
        try {
          parsed = JSON.parse(data) as T;
        } catch {
          continue;
        }
        if (receive(parsed)) {
          completed = true;
          return;
        }
      }
    }
  } finally {
    signal.removeEventListener('abort', cancel);
    if (!completed && !signal.aborted) cancel();
    reader.releaseLock();
  }
}
