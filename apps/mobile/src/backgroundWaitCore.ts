import { userKey, type HostEntry } from './hosts.ts';

/** Destinations a completion notification tap can navigate directly to. */
export type NotificationScreen = 'chat' | 'generate' | 'zots' | 'agent';

/** Deep-link target attached to a background completion notification. */
export type NotificationTarget = {
  screen: NotificationScreen;
  targetId?: string;
  /** The paired host and user this item belongs to. No origin or credentials. */
  account?: string;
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

// Both native bridges already round-trip an opaque targetId string. Keep older
// notifications readable without changing the native wait() signature.
const scoped = 'brazier:1:';
function notificationId(target?: NotificationTarget) {
  return target?.account ? scoped + JSON.stringify([target.account, target.targetId ?? null]) : target?.targetId ?? null;
}

/** Never look up a chat, task or Zot on another account. The app confirms host changes. */
export function notificationDestination(target: NotificationTarget, active: string | null, hosts: readonly HostEntry[]): HostEntry | 'here' | 'unknown' | 'unpaired' {
  if (!target.account) return hosts.length === 1 && active === hosts[0].id + userKey(hosts[0].user) ? 'here' : 'unknown';
  if (target.account === active) return 'here';
  return hosts.find(host => host.id + userKey(host.user) === target.account) ?? 'unpaired';
}

export function parseNotificationTarget(raw: unknown): NotificationTarget | null {
  if (!raw || typeof raw !== 'object') return null;
  const candidate = raw as { screen?: unknown; targetId?: unknown };
  if (typeof candidate.screen !== 'string' || !VALID_SCREENS.has(candidate.screen as NotificationScreen)) {
    return null;
  }
  const targetId = typeof candidate.targetId === 'string' && candidate.targetId.trim()
    ? candidate.targetId.trim()
    : undefined;
  const screen = candidate.screen as NotificationScreen;
  if (targetId?.startsWith(scoped)) {
    try {
      const parts: unknown = JSON.parse(targetId.slice(scoped.length));
      if (!Array.isArray(parts) || parts.length !== 2) return null;
      const [account, id] = parts;
      if (typeof account !== 'string' || !account.trim() || (id !== null && typeof id !== 'string')) return null;
      return { screen, account, ...(id ? { targetId: id } : {}) };
    } catch {
      return null;
    }
  }
  return { screen, ...(targetId ? { targetId } : {}) };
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
  let permission: Promise<boolean | undefined> | undefined;
  let onDenied: (() => void) | undefined;

  return {
    setCompletionNotificationsEnabled(next: boolean, denied?: () => void): void {
      if (next !== enabled) permission = undefined;
      enabled = next;
      onDenied = denied;
    },
    isCompletionNotificationsEnabled(): boolean {
      return enabled;
    },
    allowCompletionNotice(): Promise<boolean | undefined> {
      if (!enabled) return Promise.resolve(undefined);
      if (permission) return permission;
      const native = getNative();
      if (!native) return Promise.resolve(undefined);
      // Concurrent jobs share one prompt. A late result must not override
      // a newer choice in Settings.
      const check: Promise<boolean | undefined> = native.prepare().then(granted => {
        if (permission !== check) return undefined;
        if (!granted) {
          enabled = false;
          void native.cancelAll().catch(() => undefined);
          onDenied?.();
        }
        return granted;
      }, () => {
        if (permission === check) permission = undefined;
        return undefined;
      });
      permission = check;
      return check;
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
        notificationId(target),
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
