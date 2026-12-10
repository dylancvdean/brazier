/** A fact the host keeps about the user across conversations; the desktop app saves and curates them. */
export type Memory = { id: string; text: string; kind?: string; pinned?: boolean; updated_at?: string };
export type MemoryPreference = { enabled: boolean; recall_count: number; recall_chars: number };
/** What the host uses when its owner has not changed the memory settings. */
export const defaultMemoryPreference: MemoryPreference = { enabled: true, recall_count: 6, recall_chars: 2400 };

export type MemorySource = {
  memories(query?: string, limit?: number): Promise<Memory[]>;
  memoryPreference(): Promise<MemoryPreference>;
};

const day = (value: string | undefined) => /^(\d{4}-\d{2}-\d{2})/.exec(value?.trim() ?? '')?.[1] ?? 'unknown';

/** The system message a turn is prefixed with, worded as the desktop app words it; null when nothing fits. */
export function memoryContext(
  memories: readonly Memory[],
  budgetChars: number,
  today: Date = new Date(),
  canUpdate = true,
): string | null {
  const lines: string[] = [];
  let used = 0;
  for (const memory of memories) {
    const line = `- ${memory.text} (updated ${day(memory.updated_at)})`;
    if (used + line.length + 1 > budgetChars) break;
    lines.push(line);
    used += line.length + 1;
  }
  if (!lines.length) return null;
  const instruction = canUpdate
    ? 'Use them when they are relevant, and update them when the user corrects one.'
    : 'Use them when they are relevant.';
  return [
    `The user has a long-term memory of the following facts, drawn from past conversations (today is ${today.toISOString().slice(0, 10)}).`,
    instruction,
    ...lines,
  ].join('\n');
}

/**
 * What the host remembers that a turn should see. Memory is an extra: a host that is older, unreachable or
 * refuses must not stop the chat, so every failure recalls nothing.
 */
export async function recallMemories(
  source: MemorySource,
  prompt: string,
  today?: Date,
  canUpdate = true,
): Promise<string | null> {
  try {
    // Each user has their own setting. Only a host before users refuses it to a phone without management
    // access, and there the host's defaults apply.
    const preference = await source.memoryPreference().catch((cause: unknown) => {
      if ((cause as { status?: number })?.status === 403) return defaultMemoryPreference;
      throw cause;
    });
    const count = Math.floor(preference.recall_count);
    if (!preference.enabled || !(count > 0) || !prompt.trim()) return null;
    const matches = await source.memories(prompt.trim(), count);
    // The host matches the query as one substring, which a whole sentence rarely is.
    const recalled = matches.length ? matches : await source.memories(undefined, count);
    return memoryContext(recalled.slice(0, count), preference.recall_chars, today, canUpdate);
  } catch {
    return null;
  }
}
