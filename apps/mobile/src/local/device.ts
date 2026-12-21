import { deviceAgent } from './agent.ts';
import * as Device from 'expo-device';
import { fetch } from 'expo/fetch';
import { Directory, File, Paths } from 'expo-file-system';
import { withReconnect } from '../reconnect.ts';
import { createDownloadResumable } from 'expo-file-system/legacy';
import { conversationStore } from './conversations.ts';
import { historyStore } from '../history.ts';
import { blobFileName, parseHistory, type Generator } from '../media.ts';
import { availableRuntimes, localEngine, type ChatBackend, type ChatEngine, type LocalTools, type LocalEngine, type Runtime } from './engine.ts';
import { imageEngine } from './images.ts';
import { installedName } from './catalogue.ts';
import {
  fileUrl, listRepoFiles, modelChoices, parseSlug, readRepoInfo, repoInfo, type ModelChoice, type RepoLicense, type RuntimeId,
} from './huggingface.ts';
import { IMAGE_WORKING, memoryWarning, VIDEO_WORKING, type DeviceMemory } from './memory.ts';
import { addInstalled, installedFrom, modelId, parseInstalled, removeInstalled, type InstalledModel } from './models.ts';
import { LOCAL_TOOLS, runLocalTool, toolDefinitions, type ToolFetch } from './tools.ts';
import { loadReport, takeInterruptedLoad, traceLoad, type TraceStore } from './loadTrace.ts';
import { appMemoryLimit, appleRuntime, llamaContextBytes, llamaRuntime, mlxRuntime, sdcppRuntime } from './runtimes.ts';

// Everything "This device" keeps lives under one directory in the app's documents.
const root = () => {
  const directory = new Directory(Paths.document, 'local');
  if (!directory.exists) directory.create({ intermediates: true, idempotent: true });
  return directory;
};
const modelsRoot = () => new Directory(root(), 'models');
const modelDirectory = (id: string) => new Directory(modelsRoot(), id);
const filePath = (file: File | Directory) => decodeURIComponent(file.uri.replace(/^file:\/\//, '')).replace(/\/$/, '');

const textFiles = {
  async read(name: string) {
    const file = new File(root(), name);
    if (file.exists) return file.text();
    // A write that was interrupted between removing the old file and moving the new one into place.
    const next = new File(root(), `${name}.next`);
    return next.exists ? next.text() : null;
  },
  // Written beside the file and then moved into place, so a write that fails (a full disk) keeps the old contents.
  async write(name: string, text: string) {
    const next = new File(root(), `${name}.next`);
    if (next.exists) next.delete();
    next.create({ intermediates: true });
    next.write(text);
    const file = new File(root(), name);
    if (file.exists) file.delete();
    next.move(file);
  },
  async remove(name: string) {
    for (const path of [name, name + '.next']) {
      const file = new File(root(), path);
      if (file.exists) file.delete();
    }
  },
};

const installedFile = 'models.json';
export const installedModels = async (): Promise<InstalledModel[]> => parseInstalled(await textFiles.read(installedFile));

// A download finishing and a delete both rewrite the list, so changes to it run one at a time.
let listChange: Promise<unknown> = Promise.resolve();
function changeInstalled(change: (models: InstalledModel[]) => InstalledModel[]): Promise<void> {
  const next = listChange.catch(() => undefined)
    .then(async () => textFiles.write(installedFile, JSON.stringify(change(await installedModels()))));
  listChange = next;
  return next;
}

const newId = () => `${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 10)}`;

// Rewritten for every log line of a load, and the app may die during any of those writes: the new text goes
// beside the note and is then moved into place, so a complete note is always on disk.
const loadNote: TraceStore = {
  read() {
    const file = new File(root(), 'loading.json');
    if (file.exists) return file.textSync();
    // The app died between removing the old note and moving the new one into place.
    const next = new File(root(), 'loading.json.next');
    return next.exists ? next.textSync() : null;
  },
  write(text) {
    const next = new File(root(), 'loading.json.next');
    if (next.exists) next.delete();
    next.create({ intermediates: true });
    next.write(text);
    const file = new File(root(), 'loading.json');
    if (file.exists) file.delete();
    next.move(file);
  },
  remove() {
    for (const name of ['loading.json', 'loading.json.next']) {
      const file = new File(root(), name);
      if (file.exists) file.delete();
    }
  },
};

/** Sends llama.cpp's own log to `log` until the returned function is called. Nothing when the build cannot. */
async function llamaLog(log: (line: string) => void): Promise<() => void> {
  try {
    const { addNativeLogListener, toggleNativeLog } = await import('llama.rn');
    await toggleNativeLog(true);
    const listener = addNativeLogListener((_level, text) => log(text));
    return () => { listener.remove(); void toggleNativeLog(false).catch(() => undefined); };
  } catch {
    return () => undefined;
  }
}

/** The runtime with each load of a downloaded model leaving a note that says so if the app does not survive it. */
function traced<R extends { id: RuntimeId; load(model: InstalledModel | null, signal?: AbortSignal): Promise<void> }>(runtime: R): R {
  return {
    ...runtime,
    load: (model, signal) => !model ? runtime.load(model, signal) : traceLoad(loadNote,
      { model: installedName(model), runtime: runtime.id, size: model.size, startedAt: Date.now() }, async (log) => {
        const stop = runtime.id === 'llama.cpp' ? await llamaLog(log) : () => undefined;
        try {
          await runtime.load(model, signal);
        } finally {
          stop();
        }
      }),
  };
}

/** A report of the model load the app closed during last time, or null. It is given once. */
export async function interruptedLoadReport(): Promise<{ model: string; text: string } | null> {
  const trace = takeInterruptedLoad(loadNote);
  if (!trace) return null;
  return {
    model: trace.model,
    text: loadReport(trace, {
      model: Device.modelId ?? Device.modelName ?? 'unknown', system: `${Device.osName ?? ''} ${Device.osVersion ?? ''}`.trim(),
      totalMemory: Device.totalMemory, memoryLimit: await appMemoryLimit(),
    }),
  };
}

export const runtimes: readonly Runtime[] = [
  traced(llamaRuntime((model) => filePath(new File(modelDirectory(model.id), model.entry)))),
  appleRuntime(),
  traced(mlxRuntime((model) => filePath(modelDirectory(model.id)))),
];

const searchState = { blockedUntil: 0 };
let toolRoundLimit: number | null = null;
/** Sets how many rounds of tool calls a reply written on this device may take; none when null. */
export function setToolRoundLimit(limit: number | null): void { toolRoundLimit = limit; }
const localTools: LocalTools = {
  roundLimit: () => toolRoundLimit,
  definitions: toolDefinitions,
  run: (name, args, signal) => runLocalTool(name, args, { fetch: fetch as unknown as ToolFetch, search: searchState }, signal),
};
const chatEngine = localEngine(runtimes, installedModels, localTools);
const imageRuntime = traced(sdcppRuntime((model, file) => filePath(new File(modelDirectory(model.id), file))));

// Generated images and videos are kept under their hash, like a host's blobs, so history entries have the same shape.
const imagesRoot = () => {
  const directory = new Directory(root(), 'images');
  if (!directory.exists) directory.create({ intermediates: true, idempotent: true });
  return directory;
};
const imageFile = (sha256: string, mimeType: string) => new File(imagesRoot(), blobFileName({ sha256, mime_type: mimeType }));

let replying = 0;
const images = imageEngine(imageRuntime, {
  installed: installedModels,
  output: () => filePath(new File(imagesRoot(), `${newId()}.part`)),
  keep(output, { sha256 }, mimeType) {
    const written = new File(imagesRoot(), output.slice(output.lastIndexOf('/') + 1));
    const target = imageFile(sha256, mimeType);
    if (target.exists) written.delete();
    else written.move(target);
  },
  // Phones rarely have memory for a chat model and an image model together.
  async beforeLoad() {
    // Unloading under a reply would end it early and save the partial text as the answer.
    if (replying > 0) throw new Error('Wait for the chat reply to finish, or stop it, before generating an image.');
    await chatEngine.unload();
  },
  now: Date.now,
  random: Math.random,
});

/** Chat models on this device. Loading one frees the image model, and the other way round. */
function textOnly(chat: ChatEngine['chat']): ChatEngine['chat'] {
  return async (...request) => {
    replying += 1;
    try {
      await images.unload();
      return await chat(...request);
    } finally {
      replying -= 1;
    }
  };
}

export const deviceEngine: LocalEngine = {
  ...chatEngine,
  async prepare(modelId, signal) { await images.unload(); return chatEngine.prepare(modelId, signal); },
  chat: textOnly(chatEngine.chat),
  async unload(modelId) { await Promise.all([chatEngine.unload(modelId), images.unload(modelId)]); },
};

const historyName = 'generate-history.json';
const listed = new Set<string>();
const history = historyStore({
  async read() {
    const text = await textFiles.read(historyName);
    for (const { blob } of parseHistory(text)) listed.add(blobFileName(blob));
    return text;
  },
  async write(text) {
    await textFiles.write(historyName, text);
    const kept = new Set(parseHistory(text).map(({ blob }) => blobFileName(blob)));
    // An image that left the saved history (removed, or pushed out by newer ones) is deleted with it. Only
    // files the history has listed are candidates, so a new image whose entry is not saved yet survives.
    for (const name of listed) {
      if (kept.has(name)) continue;
      listed.delete(name);
      const file = new File(imagesRoot(), name);
      if (file.exists) file.delete();
    }
    for (const name of kept) listed.add(name);
  },
});

/** The Generate screen for this device: images and videos made and kept on the phone. */
export const deviceGenerator: Generator = {
  local: true,
  models: images.models,
  generate: (_modality, body) => images.generate(body),
  active: async () => images.active(),
  cancel: async () => images.cancel(),
  async file(blob) {
    const file = imageFile(blob.sha256, blob.mime_type);
    if (!file.exists) throw new Error('This file is no longer on this device.');
    return file.uri;
  },
  history: history.list, addHistory: history.add, removeHistory: history.remove,
};

/** Chat on this device: local runtimes, conversations kept on the phone, and tools that run on it. */
/** What this device has for a model: the app's limit where iOS reports it, and physical memory. */
export const deviceMemory = async (): Promise<DeviceMemory> => ({ limit: await appMemoryLimit(), total: Device.totalMemory });

const contexts = new Map<string, Promise<number | null>>();

/** The context cache an installed model needs, read from its file once; null when unknown (MLX, unreadable). */
export function contextMemory(model: Pick<InstalledModel, 'id' | 'runtime' | 'entry' | 'video'>): Promise<number | null> {
  if (model.runtime === 'sd.cpp') return Promise.resolve(model.video ? VIDEO_WORKING : IMAGE_WORKING);
  if (model.runtime !== 'llama.cpp') return Promise.resolve(null);
  let known = contexts.get(model.id);
  if (!known) {
    known = llamaContextBytes(filePath(new File(modelDirectory(model.id), model.entry)));
    contexts.set(model.id, known);
  }
  return known;
}

export const deviceBackend: ChatBackend = {
  ...deviceEngine, ...conversationStore(textFiles, newId), tools: async () => [...LOCAL_TOOLS],
  supportsTools: chatEngine.supportsTools,
  async loadWarning(modelId) {
    const model = (await installedModels()).find(({ id }) => id === modelId);
    return model ? memoryWarning(model.peak ?? model.size, await deviceMemory(), await contextMemory(model)) : null;
  },
};

export const agentBackend = deviceAgent(deviceBackend, textFiles, newId, localTools,
  (tools) => textOnly(chatEngine.chatUsing(tools)));

/**
 * Space a download can use. What a failed download left staged counts: the next download either carries on
 * from those files or deletes them.
 */
export function freeSpace(): number {
  let staged = 0;
  try {
    const partial = new Directory(modelsRoot(), 'downloading');
    if (partial.exists) staged = partial.size ?? 0;
  } catch { /* counted as nothing */ }
  return Paths.availableDiskSpace + staged;
}

export async function usableRuntimes(): Promise<RuntimeId[]> {
  return [...(await availableRuntimes(runtimes)).map(({ id }) => id), ...(await imageRuntime.available() ? [imageRuntime.id] : [])];
}

/** Whether this build can make videos on this device. */
export const videoAvailable = (): Promise<boolean> => imageRuntime.video();

export async function builtInModels() {
  return (await Promise.all((await availableRuntimes(runtimes)).map((runtime) => runtime.builtIn?.() ?? []))).flat();
}

export async function repositoryChoices(input: string): Promise<{ slug: string; choices: ModelChoice[]; license: RepoLicense | null }> {
  const slug = parseSlug(input);
  const [files, info] = await Promise.all([listRepoFiles(fetch, slug), repoInfo(fetch, slug)]);
  return { slug, choices: modelChoices(files, await usableRuntimes(), info.image), license: info.license };
}

/** The licence a repository states, or null when it states none or cannot be reached. */
/** The licence to check before a download. Fails when it cannot be read, so a restricted model is never fetched unasked. */
export async function repositoryLicense(slug: string): Promise<RepoLicense | null> {
  try {
    return (await readRepoInfo(fetch, slug)).license;
  } catch {
    throw new Error('Could not read this model\u2019s licence from Hugging Face. Check the connection and try again.');
  }
}

export type ActiveDownload = { id: string; name: string; size: number; bytes: number };

// One download at a time, kept here rather than in the Models screen so it carries on, and is still shown,
// when the screen is closed and reopened.
let active: (ActiveDownload & { cancel(): void }) | null = null;
const watchers = new Set<() => void>();
const notify = () => watchers.forEach((watcher) => watcher());

export const activeDownload = (): ActiveDownload | null => active;
export const cancelDownload = () => active?.cancel();
/** Called when the download starts, makes progress, and ends. */
export function watchDownload(watcher: () => void): () => void {
  watchers.add(watcher);
  return () => { watchers.delete(watcher); };
}

/** Files land in a staging directory that becomes the model's directory only once all of them are complete. */
export async function downloadModel(slug: string, choice: ModelChoice): Promise<InstalledModel> {
  if (active) throw new Error('Another model is still downloading.');
  const id = modelId(slug, choice);
  // Not `${id}.part`: a repository's own name may end in `.part`, and that is another model's directory.
  // Every model id has `--` in it, so this name is never one.
  const partial = new Directory(modelsRoot(), 'downloading');
  let cancelled = false;
  let current: ReturnType<typeof createDownloadResumable> | null = null;
  let shown = 0;
  const progress = (bytes: number) => {
    if (!active) return;
    active = { ...active, bytes };
    // Progress arrives far more often than a screen needs to redraw.
    if (Date.now() - shown < 250 && bytes < choice.size) return;
    shown = Date.now();
    notify();
  };
  active = {
    id, name: installedName({ slug, entry: choice.entry, runtime: choice.runtime }), size: choice.size, bytes: 0,
    cancel: () => { cancelled = true; void current?.cancelAsync().catch(() => undefined); },
  };
  notify();
  try {
    // Only one download runs at a time, so what is staged here was left by an earlier one that ended with the
    // app (closed or killed mid-download). Earlier versions staged in `<id>.part`.
    // The files of this same model that an attempt cut short had finished are kept and not fetched again.
    const owner = new File(partial, STAGED_FOR);
    if (partial.exists && !(owner.exists && owner.textSync() === id)) partial.delete();
    const kept = new Set((await installedModels()).map((model) => model.id));
    for (const entry of modelsRoot().exists ? modelsRoot().list() : []) {
      if (entry instanceof Directory && entry.name.endsWith('.part') && !kept.has(entry.name)) entry.delete();
    }
    partial.create({ intermediates: true, idempotent: true });
    if (!owner.exists) { owner.create(); owner.write(id); }
    let finished = 0;
    for (const file of choice.files) {
      if (cancelled) break;
      const target = new File(partial, file.path);
      if (!target.parentDirectory.exists) target.parentDirectory.create({ intermediates: true, idempotent: true });
      // A file from another repository may be on this device already as a model of its own (Stable Diffusion
      // 1.5 under AnimateDiff): a copy saves the download.
      const twin = file.slug ? new File(modelDirectory(modelId(file.slug, { runtime: choice.runtime, entry: file.path })), file.path) : null;
      if (target.exists && target.size === file.size) {
        // Left complete by an earlier attempt.
      } else if (twin?.exists && twin.size === file.size) {
        if (target.exists) target.delete();
        twin.copy(target);
      } else {
        // A connection that drops (a change of network, a moment without signal) is tried again by itself.
        await withReconnect({
          delays: DOWNLOAD_RETRY_DELAYS_MS,
          wanted: () => !cancelled,
          transient: (cause) => !(cause instanceof DownloadRefused),
          attempt: async () => {
            if (target.exists) target.delete();
            current = createDownloadResumable(fileUrl(file.slug ?? slug, file.path), target.uri, {},
              ({ totalBytesWritten }) => progress(finished + totalBytesWritten));
            const result = await current.downloadAsync();
            if (cancelled) return;
            if (!result) throw new Error(`The download of ${file.path} stopped.`);
            if (result.status !== 200) {
              const message = `Hugging Face returned HTTP ${result.status} for ${file.path}.`;
              throw result.status >= 500 || result.status === 429 ? new Error(message) : new DownloadRefused(message);
            }
          },
        }).catch((cause) => { if (!cancelled) throw cause; });
        if (cancelled) break;
      }
      finished += file.size;
      progress(finished);
    }
    if (cancelled) throw new DownloadCancelled();
    await deviceEngine.unload(id);
    const directory = modelDirectory(id);
    if (directory.exists) directory.delete();
    owner.delete();
    partial.move(directory);
    const model = installedFrom(slug, choice);
    await changeInstalled((models) => addInstalled(models, model));
    return model;
  } catch (cause) {
    // A cancelled download is thrown away. One that failed keeps the files it finished for the next attempt.
    if (cancelled) try { if (partial.exists) partial.delete(); } catch { /* removed on the next attempt */ }
    throw cause;
  } finally {
    active = null;
    notify();
  }
}

/** Marks which model the staging directory holds files of. No repository file is named this. */
const STAGED_FOR = '.brazier-download';
const DOWNLOAD_RETRY_DELAYS_MS = [1_000, 3_000, 8_000, 15_000, 30_000];
/** An answer that asking again will not change: the file is gone or needs a licence accepted. */
class DownloadRefused extends Error {}

export class DownloadCancelled extends Error {
  constructor() { super('Download cancelled.'); }
}

export async function deleteModel(id: string): Promise<void> {
  await deviceEngine.unload(id);
  await changeInstalled((models) => removeInstalled(models, id));
  const directory = modelDirectory(id);
  if (directory.exists) directory.delete();
}
