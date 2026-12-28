import type { ZotMessage, ZotMessagePage } from './api.ts';

/** A host can finish one Zot's turn while another is on screen. */
type Thread = {
  draft: string;
  messages: readonly ZotMessage[] | null;
  hasMore: boolean;
  sendError: string;
  historyError: string;
  olderError?: boolean;
};
export type ZotThreads = ReadonlyMap<string, Thread>;
export const emptyThread: Thread = { draft: '', messages: null, hasMore: false, sendError: '', historyError: '' };

/** Use the largest exact unit. Rounding 90 minutes to two hours changes the schedule. */
export function formatCadence(minutes: number): string {
  if (minutes <= 0) return 'Manual';
  if (minutes % 1440 === 0) return `Every ${minutes / 1440}d`;
  if (minutes % 60 === 0) return `Every ${minutes / 60}h`;
  return `Every ${minutes}m`;
}

type Update = { id: string } & (
  | { type: 'edit'; text: string }
  | { type: 'sending'; keepDraft: boolean }
  | { type: 'dismissSendError' }
  | { type: 'failed'; error: string; unsent?: string }
  | { type: 'historyError'; error: string; older?: boolean }
  | { type: 'loaded'; page: ZotMessagePage; older?: boolean }
  | { type: 'committed'; message: ZotMessage }
);

/** Repeated prompts are common. Only a new user message can confirm an interrupted send. */
export function promptWasSaved(
  agent: string, draft: string, before: ReadonlySet<string> | null, latest?: readonly ZotMessage[],
): boolean {
  return !!before && !!latest?.some(message => message.agent_id === agent && message.role === 'user'
    && !before.has(message.id) && message.content === draft.trim());
}

export function updateZotThread(threads: ZotThreads, change: Update): ZotThreads {
  const { id } = change;
  const current = threads.get(id) ?? emptyThread;
  const update = (next: Partial<Thread>) => new Map(threads).set(id, { ...current, ...next });
  switch (change.type) {
    case 'edit': return update({ draft: change.text });
    case 'sending': return update({ draft: change.keepDraft ? current.draft : '', sendError: '' });
    case 'dismissSendError': return update({ sendError: '' });
    case 'failed': return update({
      draft: [change.unsent, current.draft].filter(Boolean).join('\n\n'),
      sendError: change.error,
    });
    case 'historyError': return update({ historyError: change.error, olderError: !!change.older });
    case 'loaded': {
      const previous = current.messages ?? [];
      const { data, total, has_more } = change.page;
      const incoming = data.filter(message => message.agent_id === id);
      let messages: readonly ZotMessage[];
      if (change.older) {
        const known = new Set(previous.map(message => message.id));
        messages = [...incoming.filter(message => !known.has(message.id)), ...previous];
      } else {
        // Newest pages are chronological. Keep older pages only across a shared boundary.
        const first = previous.findIndex(message => message.id === incoming[0]?.id);
        const start = total == null ? 0 : Math.max(0, first + incoming.length - total);
        messages = first > start ? [...previous.slice(start, first), ...incoming] : incoming;
      }
      const hasMore = total == null ? !!has_more : total > messages.length;
      return update({ messages, hasMore, historyError: '', olderError: false });
    }
    case 'committed': {
      const messages = current.messages ?? [];
      if (change.message.agent_id !== id || messages.some(message => message.id === change.message.id)) return threads;
      return update({ messages: [...messages, change.message] });
    }
  }
}
