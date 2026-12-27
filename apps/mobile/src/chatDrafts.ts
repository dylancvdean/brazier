import type { Attachment, Conversation } from './api.ts';

export type Outgoing = { text: string; attachments: Attachment[] };
export const INCOGNITO: Conversation = { id: 'incognito', title: 'Incognito chat' };

export function hasDraft(draft: Outgoing) {
  return !!draft.text.trim() || draft.attachments.length > 0;
}

/**
 * Owned by one mounted chat screen, which is keyed by host and user. Only keep
 * inactive drafts. A null key is the public draft before its first message.
 */
export function createChatDrafts() {
  const inactive = new Map<string | null, Outgoing>();
  return {
    remove(id: string) { inactive.delete(id); },

    /** Commit a successful navigation. A queued follow-up returns to its own draft. */
    switchTo(from: string | null, to: string | null, current: Outgoing, queued: readonly Outgoing[], deleted = false): Outgoing {
      // Starting incognito from the blank chat moves the current draft into it.
      // Nothing from an incognito chat is ever added to the map.
      if (from === null && to === INCOGNITO.id) return current;
      if (from !== INCOGNITO.id && !deleted) {
        const draft = queued.length ? {
          text: [...queued.map(({ text }) => text), current.text].filter(Boolean).join('\n\n'),
          attachments: [...queued.flatMap(({ attachments }) => attachments), ...current.attachments],
        } : current;
        if (hasDraft(draft)) inactive.set(from, draft);
        else inactive.delete(from);
      }
      const next = inactive.get(to);
      inactive.delete(to);
      return next ?? { text: '', attachments: [] };
    },
  };
}
