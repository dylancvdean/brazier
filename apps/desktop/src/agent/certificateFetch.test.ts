import { createServer, type Server } from 'node:https'
import { createServer as createTcpServer, type AddressInfo } from 'node:net'
import { afterAll, beforeAll, describe, expect, it, vi } from 'vitest'
import { certificateFetch, routedFetch } from './certificateFetch'
import { previewPairing } from '../main/connections'

// A throwaway self-signed certificate for 127.0.0.1, used only by this test.
export const TEST_CERTIFICATE_SHA256 = 'cc70d8e8ec1efc61a97aec4a2f8ac0ca43cd3df84c2a323127d5b6951a5be1da'
const CERTIFICATE = `-----BEGIN CERTIFICATE-----
MIIBljCCATygAwIBAgIUbfvn/VbxxRwWvUhHJ+PJURnGq1MwCgYIKoZIzj0EAwIw
FzEVMBMGA1UEAwwMYnJhemllci10ZXN0MCAXDTI2MTIwNjIyNTQxOVoYDzIxMjYx
MTEyMjI1NDE5WjAXMRUwEwYDVQQDDAxicmF6aWVyLXRlc3QwWTATBgcqhkjOPQIB
BggqhkjOPQMBBwNCAASxZRnvixDN8ObYld3hRn9DpMNIQnL38UEH+Iilc/Mbyoul
TW+wIw7pRLWfPnwwjgWYj3C0JTZKWL4d6i4V56Pao2QwYjAdBgNVHQ4EFgQUxtnG
kfabJUnkCZ1enBERjWKPvgswHwYDVR0jBBgwFoAUxtnGkfabJUnkCZ1enBERjWKP
vgswDwYDVR0TAQH/BAUwAwEB/zAPBgNVHREECDAGhwR/AAABMAoGCCqGSM49BAMC
A0gAMEUCIGht6RIWSioiwbn7yL0UOm1tsVNU5wGx2rD4Qg5YHMoeAiEAruaM+nGP
EgWjzt+vI/U898T9frEImZgCAK3lI4XfJQY=
-----END CERTIFICATE-----`
const KEY = `-----BEGIN PRIVATE KEY-----
MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgNDPHuZg2CmEFRN4Z
T/O/5o8D5K+4mXuywLgk2CJCabehRANCAASxZRnvixDN8ObYld3hRn9DpMNIQnL3
8UEH+Iilc/MbyoulTW+wIw7pRLWfPnwwjgWYj3C0JTZKWL4d6i4V56Pa
-----END PRIVATE KEY-----`
const OTHER_SHA256 = 'a'.repeat(64)

describe('a host serving its own certificate', () => {
  let server: Server
  let origin: string
  const seen: string[] = []

  beforeAll(async () => {
    server = createServer({ key: KEY, cert: CERTIFICATE }, (request, response) => {
      seen.push(`${request.method} ${request.url} ${request.headers.authorization ?? ''}`.trim())
      response.setHeader('content-type', 'application/json')
      if (request.url === '/stream') {
        response.write('{"a":')
        setTimeout(() => response.end('1}'), 20)
        return
      }
      response.end(JSON.stringify({
        pairing: { id: 'abc', client_name: 'Laptop', scopes: ['inference'], expires_at: 9_999_999_999 },
        daemon: { instance_id: 'host-1', display_name: 'Studio' }
      }))
    })
    await new Promise<void>((resolve) => server.listen(0, '127.0.0.1', resolve))
    origin = `https://127.0.0.1:${(server.address() as AddressInfo).port}`
  })

  afterAll(() => {
    server.closeAllConnections()
    server.close()
  })

  it('is refused for an invite review without the invite certificate', async () => {
    await expect(previewPairing(origin, 'abc', 'code')).rejects.toThrow('Could not verify the host’s HTTPS certificate')
  })

  it('is reviewed with the invite certificate', async () => {
    const preview = await previewPairing(origin, 'abc', 'code', { certificateSha256: TEST_CERTIFICATE_SHA256 })
    expect(preview.daemon.display_name).toBe('Studio')
  })

  it('is refused before the request is sent when the certificate is another one', async () => {
    seen.length = 0
    await expect(previewPairing(origin, 'abc', 'code', { certificateSha256: OTHER_SHA256 }))
      .rejects.toThrow('Could not verify the host’s HTTPS certificate')
    await expect(certificateFetch(OTHER_SHA256)(`${origin}/x`, { headers: { authorization: 'Bearer secret' } }))
      .rejects.toThrow('Untrusted HTTPS certificate')
    expect(seen).toEqual([])
  })

  it('streams a response and sends headers and body', async () => {
    seen.length = 0
    const response = await certificateFetch(TEST_CERTIFICATE_SHA256)(`${origin}/stream`, {
      method: 'POST',
      headers: { authorization: 'Bearer key' },
      body: '{}'
    })
    expect(response.status).toBe(200)
    expect(await response.json()).toEqual({ a: 1 })
    expect(seen).toEqual(['POST /stream Bearer key'])
  })

  it('gives up, and closes the connection, when the host stalls in the handshake', async () => {
    let closed: () => void = () => undefined
    const closing = new Promise<void>((resolve) => { closed = resolve })
    const stalled = createTcpServer((socket) => socket.resume().on('close', closed).on('error', () => undefined))
    await new Promise<void>((resolve) => stalled.listen(0, '127.0.0.1', resolve))
    const address = `https://127.0.0.1:${(stalled.address() as AddressInfo).port}`
    try {
      await expect(previewPairing(address, 'abc', 'code', { certificateSha256: TEST_CERTIFICATE_SHA256, timeoutMs: 100 }))
        .rejects.toThrow('The pairing request timed out.')
      await closing
    } finally {
      stalled.close()
    }
  })

  it('routes only the pinned origin through the certificate', async () => {
    const base = vi.fn(async () => new Response('base'))
    const http = routedFetch(base as unknown as typeof fetch, () => [
      { address: 'http://127.0.0.1:7614' },
      { address: origin, certificateSha256: TEST_CERTIFICATE_SHA256 }
    ])
    expect(await (await http('http://127.0.0.1:7614/health')).text()).toBe('base')
    expect(await (await http('https://example.invalid/health')).text()).toBe('base')
    expect((await http(`${origin}/health`)).status).toBe(200)
    expect(base).toHaveBeenCalledTimes(2)
  })
})
