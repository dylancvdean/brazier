import { describe, expect, it } from 'vitest'

import { BrokerClient } from './brokerClient'

/**
 * A desktop connected to a remote can keep agent sessions and tools on its own
 * daemon and use the remote only for the model. Each daemon must see only its
 * own credential and only its own kind of request.
 */
function twoDaemons(): {
  http: typeof fetch
  seen: Array<{ host: string; path: string; authorization: string | null }>
} {
  const seen: Array<{ host: string; path: string; authorization: string | null }> = []
  const http = (async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = new URL(String(input))
    seen.push({
      host: url.host,
      path: url.pathname,
      authorization: new Headers(init?.headers).get('authorization')
    })
    const body =
      url.pathname === '/v1/models'
        ? { data: [{ id: 'remote-model' }] }
        : url.pathname === '/api/v1/agent/tools'
          ? { data: [] }
          : {}
    return new Response(JSON.stringify(body), {
      status: 200,
      headers: { 'content-type': 'application/json' }
    })
  }) as typeof fetch
  return { http, seen }
}

describe('broker with a separate inference daemon', () => {
  it('sends model requests to the inference daemon and tool requests to the agent daemon', async () => {
    const { http, seen } = twoDaemons()
    const broker = new BrokerClient({
      address: 'http://127.0.0.1:7614',
      apiKey: 'local-key',
      inference: { address: 'https://lab.example:7614', apiKey: 'remote-key' },
      fetch: http
    })

    await expect(broker.models()).resolves.toEqual([{ id: 'remote-model' }])
    await broker.runtimeInferenceSettings()
    await broker.tools()

    expect(seen).toEqual([
      { host: 'lab.example:7614', path: '/v1/models', authorization: 'Bearer remote-key' },
      {
        host: 'lab.example:7614',
        path: '/api/v1/runtime/settings',
        authorization: 'Bearer remote-key'
      },
      { host: '127.0.0.1:7614', path: '/api/v1/agent/tools', authorization: 'Bearer local-key' }
    ])
    expect(broker.openAiBaseUrl()).toBe('https://lab.example:7614/v1')
    expect(broker.apiKey()).toBe('remote-key')
  })

  it('uses one daemon for everything when no inference daemon is given', async () => {
    const { http, seen } = twoDaemons()
    const broker = new BrokerClient({ address: 'https://host.example', apiKey: 'k', fetch: http })
    await broker.models()
    await broker.tools()
    expect(new Set(seen.map((call) => call.host))).toEqual(new Set(['host.example']))
    expect(broker.openAiBaseUrl()).toBe('https://host.example/v1')
  })
})
