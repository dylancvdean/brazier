/** Destinations a completion notification tap can navigate directly to. */
export type NotificationScreen = 'chat' | 'generate' | 'zots' | 'agent';

/** Deep-link target attached to a background completion notification. */
export type NotificationTarget = {
  screen: NotificationScreen;
  targetId?: string;
};

/** A host request that answers when a job ends. */
export type Watch = {
  url: string;
  apiKey?: string;
  headers?: Record<string, string>;
  pin?: string;
};

export type WaitNativeModule = {
  /** Asks once for permission to post notifications. */
  prepare(): Promise<boolean>;
  /** Registers or replaces one keyed watch; posts a notification when the host answers it. */
  wait(
    jobId: string,
    url: string,
    authorization: string,
    title: string,
    body: string,
    screen: string | null,
    targetId: string | null,
    pin: string | null,
  ): Promise<void>;
  /** Cancels a single keyed watch. */
  cancel(jobId: string): Promise<void>;
  /** Cancels all active watches. */
  cancelAll(): Promise<void>;
  /** Returns and clears any notification tap received before JS listeners attached. */
  consumePendingNotificationTap?(): Promise<{ screen?: unknown; targetId?: unknown } | null>;
};

export const NOTIFICATION_TAP_EVENT = 'BrazierBackgroundWaitNotificationTap';

const VALID_SCREENS = new Set<NotificationScreen>(['chat', 'generate', 'zots', 'agent']);

export function parseNotificationTarget(raw: unknown): NotificationTarget | null {
  if (!raw || typeof raw !== 'object') return null;
  const candidate = raw as { screen?: unknown; targetId?: unknown };
  if (typeof candidate.screen !== 'string' || !VALID_SCREENS.has(candidate.screen as NotificationScreen)) {
    return null;
  }
  const targetId = typeof candidate.targetId === 'string' && candidate.targetId.trim()
    ? candidate.targetId.trim()
    : undefined;
  return { screen: candidate.screen as NotificationScreen, ...(targetId ? { targetId } : {}) };
}

export function resolveAuthorization(watch: Watch): string {
  if (watch.headers) {
    for (const [key, value] of Object.entries(watch.headers)) {
      if (key.toLowerCase() === 'authorization' && value.trim()) return value.trim();
    }
  }
  return watch.apiKey ? `Bearer ${watch.apiKey}` : '';
}

export type TapSubscriber = (listener: (raw: unknown) => void) => () => void;

export function createBackgroundWait(
  getNative: () => WaitNativeModule | undefined,
  subscribeTap: TapSubscriber,
) {
  let enabled = true;

  return {
    setCompletionNotificationsEnabled(next: boolean): void {
      enabled = next;
    },
    isCompletionNotificationsEnabled(): boolean {
      return enabled;
    },
    allowCompletionNotice(): void {
      if (!enabled) return;
      void getNative()?.prepare().catch(() => undefined);
    },
    noticeWhenDone(
      jobId: string,
      watch: Watch,
      title: string,
      body: string,
      target?: NotificationTarget,
    ): void {
      if (!enabled || !jobId.trim() || !watch.url) return;
      const authorization = resolveAuthorization(watch);
      void getNative()?.wait(
        jobId,
        watch.url,
        authorization,
        title,
        body,
        target?.screen ?? null,
        target?.targetId ?? null,
        watch.pin ?? null,
      ).catch(() => undefined);
    },
    cancelCompletionNotice(jobId?: string): void {
      const mod = getNative();
      if (!mod) return;
      if (jobId) {
        void mod.cancel(jobId).catch(() => undefined);
      } else {
        void mod.cancelAll().catch(() => undefined);
      }
    },
    cancelAllCompletionNotices(): void {
      void getNative()?.cancelAll().catch(() => undefined);
    },
    async consumePendingNotificationTap(): Promise<NotificationTarget | null> {
      const mod = getNative();
      if (!mod?.consumePendingNotificationTap) return null;
      try {
        return parseNotificationTarget(await mod.consumePendingNotificationTap());
      } catch {
        return null;
      }
    },
    onNotificationTap(listener: (target: NotificationTarget) => void): () => void {
      if (!getNative()) return () => undefined;
      return subscribeTap((raw) => {
        const target = parseNotificationTarget(raw);
        if (target) listener(target);
      });
    },
  };
}
