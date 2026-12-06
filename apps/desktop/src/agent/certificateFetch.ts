/**
 * HTTPS to a host that serves its own self-signed certificate.
 *
 * A Brazier daemon listening beyond loopback has no CA to vouch for it; its
 * invite carries the certificate's SHA-256 instead. These clients accept a
 * publicly trusted certificate or exactly that one, and decide before any
 * request byte (pairing code, bearer) is written to the connection.
 */

import { Agent, request as httpsRequest, type RequestOptions } from 'node:https'
import { Readable } from 'node:stream'
import type { Duplex } from 'node:stream'
import { connect as tlsConnect } from 'node:tls'

export const UNTRUSTED_CERTIFICATE = 'Untrusted HTTPS certificate'

export function isCertificateSha256(value: unknown): value is string {
  return typeof value === 'string' && /^[0-9a-f]{64}$/.test(value)
}

const HANDSHAKE_TIMEOUT_MS = 10_000

type Connected = (error: Error | null, socket: Duplex) => void

class PinnedAgent extends Agent {
  constructor(private readonly certificateSha256: string) {
    super({ keepAlive: true })
  }

  // Hand the socket over only once its certificate is accepted, so a request
  // is never written to a host that turns out to be someone else.
  override createConnection(options: object, callback?: Connected): undefined {
    const socket = tlsConnect({ ...options, rejectUnauthorized: false })
    const fail = (error: Error): void => {
      socket.destroy()
      callback?.(error, socket)
    }
    socket.once('error', fail)
    // A host that accepts the connection and then says nothing must not hold it open.
    socket.setTimeout(HANDSHAKE_TIMEOUT_MS, () => fail(new Error('The host did not complete the HTTPS handshake.')))
    // Nor may a request that was given up on: it has no socket yet to close.
    const signal = (options as { handshakeSignal?: AbortSignal }).handshakeSignal
    const abandoned = (): void => fail(signal?.reason instanceof Error ? signal.reason : new Error('The request was aborted.'))
    signal?.addEventListener('abort', abandoned, { once: true })
    socket.once('secureConnect', () => {
      socket.off('error', fail)
      socket.setTimeout(0)
      signal?.removeEventListener('abort', abandoned)
      const fingerprint = socket.getPeerCertificate().fingerprint256?.replace(/:/g, '').toLowerCase()
      if (socket.authorized || fingerprint === this.certificateSha256) callback?.(null, socket)
      else fail(new Error(`${UNTRUSTED_CERTIFICATE}: ${String(socket.authorizationError)}`))
    })
    return undefined
  }
}

const agents = new Map<string, PinnedAgent>()

/** A streaming `fetch` for HTTPS URLs that also accepts exactly this certificate. */
export function certificateFetch(certificateSha256: string): typeof fetch {
  let agent = agents.get(certificateSha256)
  if (!agent) {
    agent = new PinnedAgent(certificateSha256)
    agents.set(certificateSha256, agent)
  }
  const pinned = (input: string | URL | Request, init?: RequestInit): Promise<Response> => {
    const from = input instanceof Request ? input : undefined
    const url = new URL(from ? from.url : input as string | URL)
    const method = (init?.method ?? from?.method ?? 'GET').toUpperCase()
    const signal = init?.signal ?? from?.signal ?? undefined
    const body = init?.body
    return new Promise<Response>((resolve, reject) => {
      if (url.protocol !== 'https:') {
        reject(new TypeError('A pinned certificate applies to HTTPS addresses only.'))
        return
      }
      if (body != null && typeof body !== 'string' && !(body instanceof Uint8Array)) {
        reject(new TypeError('Unsupported request body.'))
        return
      }
      if (signal?.aborted) {
        reject(signal.reason)
        return
      }
      const request = httpsRequest(url, {
        method,
        headers: Object.fromEntries(new Headers(init?.headers ?? from?.headers).entries()),
        agent,
        signal,
        // Node does not pass `signal` on to the agent.
        handshakeSignal: signal
      } as RequestOptions, (response) => {
        const headers = new Headers()
        for (const [name, value] of Object.entries(response.headers)) {
          for (const entry of Array.isArray(value) ? value : value === undefined ? [] : [value]) {
            headers.append(name, entry)
          }
        }
        const status = response.statusCode ?? 502
        const empty = method === 'HEAD' || [204, 205, 304].includes(status)
        if (empty) response.resume()
        resolve(new Response(
          empty ? null : Readable.toWeb(response) as unknown as ReadableStream<Uint8Array>,
          { status, statusText: response.statusMessage, headers }
        ))
      })
      request.on('error', reject)
      request.end(body ?? undefined)
    })
  }
  return pinned as typeof fetch
}

/** Where a daemon is and, when it serves its own certificate, which one. */
export type PinnedEndpoint = { address: string; certificateSha256?: string }

/**
 * `base` for every URL except those under an endpoint with a pinned
 * certificate, which go through `certificateFetch`.
 */
export function routedFetch(
  base: typeof fetch,
  endpoints: () => Array<PinnedEndpoint | undefined>
): typeof fetch {
  const routed = (input: string | URL | Request, init?: RequestInit): Promise<Response> => {
    const url = new URL(input instanceof Request ? input.url : input as string | URL)
    const pin = url.protocol === 'https:'
      ? endpoints().find((endpoint) =>
          isCertificateSha256(endpoint?.certificateSha256) && new URL(endpoint.address).origin === url.origin
        )?.certificateSha256
      : undefined
    return pin ? certificateFetch(pin)(input, init) : base(input, init)
  }
  return routed as typeof fetch
}
