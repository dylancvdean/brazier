import { NativeModules } from 'react-native';

type WaitModule = {
  /** Asks once for permission to post notifications. */
  prepare(): Promise<boolean>;
  /** Leaves one request with the system; a notification is posted when the host answers it. */
  wait(url: string, authorization: string, title: string, body: string): Promise<void>;
  cancel(): Promise<void>;
};

// iOS only: Android needs a foreground service to do the same, which the app does not have.
const native = (): WaitModule | undefined => NativeModules.BrazierBackgroundWait as WaitModule | undefined;

/** A host request that answers when a job ends. */
export type Watch = { url: string; apiKey: string };

/** Call when a host job starts, while the app can still show the permission prompt. */
export function allowCompletionNotice(): void {
  void native()?.prepare().catch(() => undefined);
}

/**
 * Call as the app leaves the foreground with a host job running. The system keeps the request open while the
 * app is suspended and the app posts a notification when the job ends. Best effort: the system decides when.
 */
export function noticeWhenDone(watch: Watch, title: string, body: string): void {
  void native()?.wait(watch.url, `Bearer ${watch.apiKey}`, title, body).catch(() => undefined);
}

/** Call when the app is in front again: the user can see the result. */
export function cancelCompletionNotice(): void {
  void native()?.cancel().catch(() => undefined);
}
