// A model load that takes the whole app down (a native crash, or iOS ending the app for using too much memory)
// leaves nothing to show: no error reaches JS and iOS writes no crash report for a memory kill. So a load leaves
// a note on disk first and removes it when it ends either way; a note still there at the next launch is the report.

export type LoadTrace = { model: string; runtime: string; size: number; startedAt: number; log: string[] };
export type TraceStore = { read(): string | null; write(text: string): void; remove(): void };

const LOG_LINES = 40;

/** Runs `load` with the note on disk. `load` gets a function that adds native log lines to it. */
export async function traceLoad(
  store: TraceStore, about: Omit<LoadTrace, 'log'>, load: (log: (line: string) => void) => Promise<void>,
): Promise<void> {
  const trace: LoadTrace = { ...about, log: [] };
  // The note is a diagnostic: failing to write it must not stop the load.
  const save = () => { try { store.write(JSON.stringify(trace)); } catch { /* keep loading */ } };
  save();
  try {
    await load((line) => {
      const text = line.trim();
      if (!text) return;
      trace.log.push(text);
      if (trace.log.length > LOG_LINES) trace.log.shift();
      save();
    });
  } finally {
    try { store.remove(); } catch { /* a stale note is reported once and removed then */ }
  }
}

/** The note a load left behind, removed so it is reported once. Null when the last load ended normally. */
export function takeInterruptedLoad(store: TraceStore): LoadTrace | null {
  let text: string | null = null;
  try {
    text = store.read();
    if (text !== null) store.remove();
  } catch {
    return null;
  }
  if (text === null) return null;
  try {
    const { model, runtime, size, startedAt, log } = JSON.parse(text) as Partial<LoadTrace>;
    if (typeof model !== 'string' || typeof runtime !== 'string') return null;
    return {
      model, runtime, size: typeof size === 'number' ? size : 0, startedAt: typeof startedAt === 'number' ? startedAt : 0,
      log: Array.isArray(log) ? log.filter((line): line is string => typeof line === 'string') : [],
    };
  } catch {
    return null;
  }
}

const gigabytes = (bytes: number) => `${(bytes / 1024 ** 3).toFixed(2)} GB`;

/** The report as text to copy or send. */
export function loadReport(trace: LoadTrace, device: {
  model: string; system: string; totalMemory: number | null; memoryLimit: number | null;
}): string {
  return [
    `Brazier closed while loading ${trace.model}.`,
    `Runtime: ${trace.runtime}`,
    `Model size: ${gigabytes(trace.size)}`,
    `Started: ${new Date(trace.startedAt).toISOString()}`,
    `Device: ${device.model}, ${device.system}`,
    `Memory: ${device.totalMemory ? gigabytes(device.totalMemory) : 'unknown'} total, `
      + `${device.memoryLimit ? gigabytes(device.memoryLimit) : 'unknown'} app limit`,
    ...(trace.log.length ? ['Last log lines:', ...trace.log] : ['No log lines were recorded.']),
  ].join('\n');
}
