/** Waits between attempts to reach a host that did not answer. */
export const RECONNECT_DELAYS_MS = [400, 1_000, 2_000, 4_000];

type Options<T> = {
  attempt: () => Promise<T>;
  /** True for a failure that another attempt can fix, such as no answer from the host. */
  transient: (error: unknown) => boolean;
  /** False once the result is no longer wanted. */
  wanted: () => boolean;
  delays?: readonly number[];
  sleep?: (ms: number) => Promise<void>;
};

/**
 * Runs `attempt`, trying again after a transient failure. A phone returning to the
 * foreground often has no network for a moment, and its first request then fails.
 */
export async function withReconnect<T>({
  attempt, transient, wanted, delays = RECONNECT_DELAYS_MS,
  sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms)),
}: Options<T>): Promise<T> {
  for (let tries = 0; ; tries += 1) {
    try {
      return await attempt();
    } catch (error) {
      if (tries >= delays.length || !transient(error) || !wanted()) throw error;
      await sleep(delays[tries]);
      if (!wanted()) throw error;
    }
  }
}
