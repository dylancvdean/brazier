import type { Conversation } from './api.ts';
import type { ChatBackend } from './local/engine.ts';

/** Wait while typing, or run immediately on keyboard submit. An old host may still return after abort. */
export function scheduleSearch<T>(
  delay: number, read: (signal: AbortSignal) => Promise<T>,
  found: (results: T) => void, failed: (error: unknown) => void,
) {
  const controller = new AbortController();
  const { signal } = controller;
  let started = false;
  async function submit() {
    if (signal.aborted || started) return;
    started = true;
    clearTimeout(timer);
    try {
      const results = await read(signal);
      if (!signal.aborted) found(results);
    } catch (error) {
      if (!signal.aborted) failed(error);
    }
  }
  const timer = setTimeout(submit, delay);
  return { submit, cancel() { clearTimeout(timer); controller.abort(); } };
}

export function scheduleConversationSearch(
  api: Pick<ChatBackend, 'conversations'>, query: string,
  found: (ids: Set<string>) => void, failed: (error: unknown) => void,
) {
  return scheduleSearch(250, signal => api.conversations(query, signal),
    results => found(new Set(results.map(({ id }) => id))), failed);
}

/** Keep the current order and titles, including edits and deletions made during the request. */
export function conversationMatches(chats: readonly Conversation[], query: string, ids?: ReadonlySet<string>) {
  const needle = query.trim().toLowerCase();
  if (!needle) return chats;
  // Titles may be newer than the search response or come from a cached list.
  return chats.filter(({ id, title }) => ids?.has(id) || title.toLowerCase().includes(needle));
}
