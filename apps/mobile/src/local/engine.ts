import { DaemonError, type Attachment, type AttachmentSupport, type ChatEvents, type Conversation, type HostTurn, type Message, type Model, type OpenAiMessage, type QueueStatus, type Tool } from '../api.ts';
import type { ToolResult } from './tools.ts';
import type { NewMessage } from './conversations.ts';
import type { RuntimeId } from './huggingface.ts';
import { installedName } from './catalogue.ts';
import type { InstalledModel } from './models.ts';

/** What Chat needs to produce a reply. A paired host and this device both provide it. */
export type ChatEngine = {
  loadedModel?(): Promise<string | null>;
  models(refresh?: boolean): Promise<Model[]>;
  /** Load the model so the first reply does not wait for it. */
  /** A host says through `onWaiting` when the load is held behind another user's request. */
  prepare(modelId: string, signal?: AbortSignal, onWaiting?: (waiting: boolean) => void, interrupt?: boolean): Promise<unknown>;
  /** On a host with users: whether this user's requests are waiting behind another user's. */
  queue?(): Promise<QueueStatus | null>;
  /** Streams the reply through `events`; aborting `signal` stops it. */
  chat(
    model: string, messages: OpenAiMessage[], signal: AbortSignal, events: ChatEvents | ChatEvents['onToken'],
    tools?: readonly string[], turn?: HostTurn,
  ): Promise<string>;
};

/** The engine plus where its conversations are kept: the host, or this device. */
export type ChatBackend = ChatEngine & {
  /** Newest first. With a query: those whose title or messages contain it. */
  conversations(query?: string, signal?: AbortSignal): Promise<Conversation[]>;
  suggestTitle?(chat: Conversation, model: string, prompt: string, answer: string): Promise<Conversation | undefined>;
  renameConversation(id: string, title: string): Promise<Conversation>;
  deleteConversation(id: string): Promise<void>;
  createConversation(title: string): Promise<Conversation>;
  messages(id: string): Promise<Message[]>;
  createMessage(id: string, message: NewMessage): Promise<Message>;
  appendUserMessage(id: string, viewedBranch: readonly Message[], content: unknown):
    Promise<{ user: Message; history: Message[] }>;
  /** On a host: stores a file there for a message to name. */
  uploadAttachment?(file: { base64: string; mimeType: string; name: string }, signal?: AbortSignal): Promise<Attachment>;
  /** On a host: deletes an uploaded file no saved message names. */
  deleteAttachment?(sha256: string): Promise<void>;
  /** On a host: what `model` can be sent besides text and documents. */
  attachmentSupport?(model: Model | undefined): Promise<AttachmentSupport>;
  tools(): Promise<Tool[]>;
  /** What the host remembers about the user that this turn should see, as a system message; hosts only. */
  recall?(prompt: string, canUpdate?: boolean): Promise<string | null>;
  /** On this device: whether the model's runtime can call tools. A host decides this itself. */
  supportsTools?(modelId: string): Promise<boolean>;
  /** On this device: a reason to ask before loading the model, such as one too large for memory. */
  loadWarning?(modelId: string): Promise<string | null>;
  /** On a host: whether it is still writing a reply it will save to the conversation. */
  turnProgress?(id: string): Promise<import('../api.ts').TurnProgress>;
  turnActive?(id: string, waitSeconds?: number): Promise<boolean>;
  turnState?(id: string, waitSeconds?: number): Promise<'active' | 'idle' | 'unsupported'>;
  /** On a host: stop the reply it is writing for the conversation. */
  cancelTurn?(id: string): Promise<void>;
};

export type ChatTurn = { role: 'system' | 'user' | 'assistant'; content: string };

/** One way of running a model on this device. */
export type Runtime = {
  id: RuntimeId;
  /** False when this phone, OS version or build cannot run it; its models are then not offered. */
  available(): Promise<boolean>;
  /** Models that need no download, such as the system model. */
  builtIn?(): Promise<Model[]>;
  /** `model` is null for a built-in model. */
  load(model: InstalledModel | null, signal?: AbortSignal): Promise<void>;
  generate(
    messages: ChatTurn[], signal: AbortSignal, onToken: (token: string) => void, onReasoning?: (text: string) => void,
  ): Promise<string>;
  /**
   * One round of a reply that may call tools: the text written and the calls asked for. Runtimes without
   * it chat without tools.
   */
  generateWithTools?(
    messages: ToolTurn[], tools: readonly object[], signal: AbortSignal, onToken: (token: string) => void,
    onReasoning?: (text: string) => void,
  ): Promise<{ content: string; calls: RequestedCall[] }>;
  unload(): Promise<void>;
};

export type RequestedCall = { id?: string; name: string; arguments: string };
type WireCall = { id: string; type: 'function'; function: { name: string; arguments: string } };
/** A message of a conversation that keeps its tool rounds. */
export type ToolTurn =
  | ChatTurn
  | { role: 'assistant'; content: string; tool_calls: WireCall[] }
  | { role: 'tool'; content: string; tool_call_id: string };

/** The tools a chat on this device can run, and how to run one. */
export type LocalTools = {
  maxCallsPerRound?: number;
  definitions(names: readonly string[]): object[];
  run(name: string, args: string, signal: AbortSignal): Promise<ToolResult>;
  /** Most rounds of tool calls one reply may take; the last is asked without tools so it ends in an answer. None when unset. */
  roundLimit?(): number | null;
};

/** Rounds whose calls all failed do not count toward a round limit; a limited turn may have this many. */
export const MAX_FAILED_TOOL_ROUNDS = 2;
/** A result this long would crowd the question out of a phone model's context. */
const MAX_RESULT_CHARS = 4_000;
/**
 * What is kept of a result from an earlier turn. The model has already answered from it, and whole pages
 * from several turns would not fit the context together.
 */
const OLD_RESULT_CHARS = 500;

/** Longest one tool call may take before the model is told it timed out. Tools bound themselves well below this. */
export const TOOL_CALL_TIMEOUT_MS = 60_000;

/**
 * A tool call that cannot end the reply: one that throws or never settles comes back as an error result the
 * model can read. Stopping the reply ends the wait at once.
 */
export async function survivable(
  name: string, run: () => Promise<ToolResult>, signal: AbortSignal, timeoutMs = TOOL_CALL_TIMEOUT_MS,
): Promise<ToolResult> {
  const failed = (reason: string): ToolResult => ({ output: `Error: the tool ${name} ${reason}`, is_error: true });
  let timer: ReturnType<typeof setTimeout> | undefined;
  let stop = () => undefined as void;
  try {
    return await Promise.race([
      Promise.resolve().then(run).then((result) => typeof result?.output === 'string' ? result
        : failed('returned nothing. Continue without it or try again.')),
      new Promise<ToolResult>((resolve) => {
        timer = setTimeout(() => resolve(failed(
          `did not finish within ${Math.round(timeoutMs / 1000)} seconds. Continue without it or try again.`)), timeoutMs);
        stop = () => resolve(failed('was stopped.'));
        signal.addEventListener('abort', stop, { once: true });
      }),
    ]);
  } catch (cause) {
    return failed(`failed: ${cause instanceof Error ? cause.message : String(cause)}`);
  } finally {
    clearTimeout(timer);
    signal.removeEventListener('abort', stop);
  }
}

let callCount = 0;
/**
 * Nine letters and digits, which is all some chat templates (Mistral's) accept as a call id; new for every
 * call, because some models would otherwise reuse the same id in every round.
 */
function callId(): string {
  callCount += 1;
  return (Date.now() * 1000 + callCount % 1000).toString(36).padStart(9, '0').slice(-9);
}

export async function availableRuntimes(runtimes: readonly Runtime[]): Promise<Runtime[]> {
  const checks = await Promise.all(runtimes.map((runtime) => runtime.available().catch(() => false)));
  return runtimes.filter((_, index) => checks[index]);
}

/**
 * On-device chat is text only: tool rounds and empty messages are left out. Neighbouring turns from the same
 * side become one, because a stopped reply leaves two user messages in a row and many chat templates
 * require the sides to alternate.
 */
export function chatTurns(messages: readonly OpenAiMessage[]): ChatTurn[] {
  const turns: ChatTurn[] = [];
  for (const message of messages) {
    const { role } = message;
    if ((role !== 'system' && role !== 'user' && role !== 'assistant') || message.tool_calls?.length ||
        !message.content.trim()) continue;
    const last = turns.at(-1);
    if (last?.role === role) last.content += `\n\n${message.content}`;
    else turns.push({ role, content: message.content });
  }
  return turns;
}

/**
 * The conversation for a runtime that calls tools. A tool round is kept only when it is whole (every call
 * has its result), because chat templates reject a call without one; a stopped reply can leave such a round.
 * Results from before the latest user message are cut short.
 */
export function toolTurns(messages: readonly OpenAiMessage[]): ToolTurn[] {
  const turns: ToolTurn[] = [];
  const latestUser = messages.findLastIndex(({ role }) => role === 'user');
  for (let index = 0; index < messages.length; index += 1) {
    const message = messages[index];
    if (message.role === 'assistant' && message.tool_calls?.length) {
      const calls = message.tool_calls.flatMap((value): WireCall[] => {
        const call = value as { id?: unknown; function?: { name?: unknown; arguments?: unknown } };
        if (typeof call?.id !== 'string' || typeof call.function?.name !== 'string') return [];
        const args = call.function.arguments;
        return [{ id: call.id, type: 'function', function: {
          name: call.function.name, arguments: typeof args === 'string' ? args : JSON.stringify(args ?? {}),
        } }];
      });
      const results: ToolTurn[] = [];
      while (messages[index + 1]?.role === 'tool') {
        index += 1;
        const result = messages[index];
        if (calls.some(({ id }) => id === result.tool_call_id)) {
          const old = index < latestUser && result.content.length > OLD_RESULT_CHARS;
          results.push({
            role: 'tool', tool_call_id: result.tool_call_id!,
            content: old ? `${result.content.slice(0, OLD_RESULT_CHARS)}\n[Cut short.]` : result.content,
          });
        }
      }
      if (calls.length && calls.length === message.tool_calls.length && results.length === calls.length) {
        turns.push({ role: 'assistant', content: message.content, tool_calls: calls }, ...results);
      } else if (message.content.trim()) {
        turns.push({ role: 'assistant', content: message.content });
      }
      continue;
    }
    if ((message.role !== 'system' && message.role !== 'user' && message.role !== 'assistant') || !message.content.trim()) continue;
    const last = turns.at(-1);
    if (last?.role === message.role && !('tool_calls' in last)) last.content += `\n\n${message.content}`;
    else turns.push({ role: message.role, content: message.content });
  }
  return turns;
}

/**
 * Text to show for a streamed llama.cpp token. When the runtime parses the reply it reports the answer so far
 * without the model's reasoning, so only what was added to that answer is new.
 */
export function answerDelta(shown: string, data: { token: string; content?: string; reasoning_content?: string; accumulated_text?: string }): string {
  const parsed = data.content !== undefined || data.reasoning_content !== undefined || data.accumulated_text !== undefined;
  if (!parsed) return data.token;
  const content = data.content ?? '';
  return content.startsWith(shown) ? content.slice(shown.length) : '';
}

/** Reasoning to show for a streamed llama.cpp token: what was added to the reasoning reported so far. */
export function reasoningDelta(shown: string, data: { reasoning_content?: string }): string {
  const reasoning = data.reasoning_content ?? '';
  return reasoning.startsWith(shown) ? reasoning.slice(shown.length) : '';
}

/** The local engine: picks the runtime for a model and keeps at most one model loaded. */
export type LocalEngine = ChatEngine & {
  /** Frees the loaded model; with an id, only if that model is the one loaded. Waits for a reply being written. */
  unload(modelId?: string): Promise<void>;
};

export function localEngine(
  runtimes: readonly Runtime[], installed: () => Promise<InstalledModel[]>, localTools?: LocalTools,
): LocalEngine & { chatUsing(tools?: LocalTools): ChatEngine['chat']; supportsTools(modelId: string): Promise<boolean> } {
  let loaded: { id: string; runtime: Runtime } | null = null;
  let loading: Promise<unknown> = Promise.resolve();

  async function resolve(modelId: string): Promise<{ runtime: Runtime; model: InstalledModel | null }> {
    const usable = await availableRuntimes(runtimes);
    for (const runtime of usable) {
      if ((await runtime.builtIn?.())?.some(({ id }) => id === modelId)) return { runtime, model: null };
    }
    const model = (await installed()).find(({ id }) => id === modelId);
    if (!model) throw new DaemonError('This model is not on this device. Add it in Models.');
    const runtime = usable.find(({ id }) => id === model.runtime);
    if (!runtime) throw new DaemonError(`This device cannot run ${model.runtime} models.`);
    return { runtime, model };
  }

  // Loads, replies and unloads run one at a time: a model freed or replaced under a reply ends it early,
  // and the cut-off text would be kept as the answer.
  function queued<T>(work: () => Promise<T>): Promise<T> {
    const next = loading.catch(() => undefined).then(work);
    loading = next;
    return next;
  }

  async function load(modelId: string, signal?: AbortSignal): Promise<void> {
    if (loaded?.id === modelId) return;
    const { runtime, model } = await resolve(modelId);
    // Phones rarely have memory for two models, so the previous one goes first.
    const previous = loaded;
    loaded = null;
    await previous?.runtime.unload().catch(() => undefined);
    await runtime.load(model, signal);
    loaded = { id: modelId, runtime };
  }

  // Capture the tool implementation per request. Ordinary chat and agent tasks share the
  // same model and serialization queue, but never share a workspace.
  function chatUsing(localTools?: LocalTools): ChatEngine['chat'] {
    return (model, messages, signal, events, tools = []) => {
      const { onToken, onReasoning, onToolCall, onTranscript } = typeof events === 'function' ? { onToken: events } as ChatEvents : events;
      const stopped = () => { if (signal.aborted) throw new DaemonError('Chat stopped.'); };
      return queued(async () => {
        await load(model, signal);
        stopped();
        const { runtime } = loaded!;
        const definitions = localTools && runtime.generateWithTools ? localTools.definitions(tools) : [];
        if (!definitions.length) {
          const answer = await runtime.generate(chatTurns(messages), signal, onToken, onReasoning);
          stopped();
          return answer;
        }
        const turns = toolTurns(messages);
        let spent = 0;
        const limit = localTools!.roundLimit?.() ?? null;
        for (let round = 1; ; round += 1) {
          const last = limit !== null && (spent >= limit || round > limit + MAX_FAILED_TOOL_ROUNDS);
          const { content, calls } = await runtime.generateWithTools!(
            turns, last ? [] : definitions, signal, onToken, onReasoning);
          stopped();
          if (!calls.length || last) return content;
          if (localTools!.maxCallsPerRound && calls.length > localTools!.maxCallsPerRound) {
            throw new DaemonError('Too many tool calls in one step. Try a smaller task.');
          }
          let worked = false;
          const wire = calls.map((call): WireCall => ({
            id: callId(), type: 'function',
            function: { name: call.name, arguments: call.arguments || '{}' },
          }));
          turns.push({ role: 'assistant', content, tool_calls: wire });
          onTranscript?.({ role: 'assistant', content, tool_calls: wire });
          for (const call of wire) {
            const { name, arguments: args } = call.function;
            const result = tools.includes(name) ? await survivable(name, () => localTools!.run(name, args, signal), signal)
              : { output: `Error: the tool ${name} is not available.`, is_error: true };
            stopped();
            worked ||= !result.is_error;
            const output = result.output.length > MAX_RESULT_CHARS
              ? `${result.output.slice(0, MAX_RESULT_CHARS)}\n[Cut short.]` : result.output;
            turns.push({ role: 'tool', content: output, tool_call_id: call.id });
            onToolCall?.({ call_id: call.id, name, arguments: args, output, is_error: result.is_error });
            onTranscript?.({ role: 'tool', content: output, tool_call_id: call.id });
          }
          if (worked) spent += 1;
        }
      });
    };
  }

  return {
    async models() {
      const usable = await availableRuntimes(runtimes);
      const builtIn = (await Promise.all(usable.map((runtime) => runtime.builtIn?.() ?? []))).flat();
      const downloaded = (await installed()).filter((model) => usable.some(({ id }) => id === model.runtime))
        .map((model): Model => ({ id: model.id, name: installedName(model), engine: model.runtime }));
      return [...builtIn, ...downloaded];
    },
    prepare: (modelId, signal) => queued(() => load(modelId, signal)),
    async supportsTools(modelId) {
      return !!localTools && !!(await resolve(modelId).catch(() => null))?.runtime.generateWithTools;
    },
    chat: chatUsing(localTools), chatUsing,
    unload(modelId) {
      return queued(async () => {
        if (!loaded || (modelId && loaded.id !== modelId)) return;
        const previous = loaded;
        loaded = null;
        await previous.runtime.unload();
      });
    },
  };
}
