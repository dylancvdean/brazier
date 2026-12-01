/**
 * The core retries a model request whose connection failed, and knows such a failure by the shape Node gives
 * it. The app's `fetch` words a dropped connection differently on each platform, so it is given that shape here.
 */
export function unreachable(cause: unknown): TypeError {
  return new TypeError(`fetch failed: ${cause instanceof Error ? cause.message : String(cause)}`, { cause });
}
