/**
 * Runtime registry.
 *
 * Agent modes are selected the way model providers are: by id. `light` exposes
 * the standard broker-sandboxed tool set; `heavy` adds the operator-enabled
 * power-tool surface. Both run on Brazier's first-party native agent harness.
 */

import type { BrokerClient } from './core/brokerClient'
import type { AgentRuntime, AgentRuntimeDescriptor } from './core/types'
import { NativeAgentRuntime } from './native/nativeRuntime'

export type AgentRuntimeFactory = (broker: BrokerClient, id: string) => AgentRuntime

const FACTORIES = new Map<string, AgentRuntimeFactory>([
  ['light', (broker, id) => new NativeAgentRuntime(broker, id)],
  ['heavy', (broker, id) => new NativeAgentRuntime(broker, id)]
])

export const DEFAULT_RUNTIME_ID = 'light'

/** Legacy ids normalize (`simple` → `light`, `powerful` → `heavy`); unknown or deleted modes become Light. */
export function normalizeRuntimeId(id: string | null | undefined): string {
  const trimmed = (id ?? '').trim()
  const mapped = trimmed === 'simple' ? 'light' : trimmed === 'powerful' ? 'heavy' : trimmed
  if (!mapped || !FACTORIES.has(mapped)) return DEFAULT_RUNTIME_ID
  return mapped
}

export function registerRuntime(id: string, factory: AgentRuntimeFactory): void {
  FACTORIES.set(id, factory)
}

export function createRuntime(id: string, broker: BrokerClient): AgentRuntime {
  const normalized = normalizeRuntimeId(id)
  const factory = FACTORIES.get(normalized)
  if (!factory) {
    return new NativeAgentRuntime(broker, DEFAULT_RUNTIME_ID)
  }
  return factory(broker, normalized)
}

export function availableRuntimes(broker: BrokerClient): AgentRuntimeDescriptor[] {
  return [...FACTORIES.entries()].map(([id, factory]) => {
    const runtime = factory(broker, id)
    try {
      return runtime.descriptor
    } finally {
      void runtime.dispose().catch(() => undefined)
    }
  })
}
