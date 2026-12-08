import { expect, it, vi } from 'vitest'
import { GenerationDraft } from './generationDraft'

it('releases only removed slots even when another slot has the same digest', () => {
  const draft = new GenerationDraft<{ sha256: string }>()
  const first = { blob: { sha256: 'same' }, release: vi.fn(async () => {}) }
  const second = { blob: { sha256: 'same' }, release: vi.fn(async () => {}) }
  draft.attach(first)
  draft.attach(second)
  draft.retain([second.blob])
  expect(first.release).toHaveBeenCalledOnce()
  expect(second.release).not.toHaveBeenCalled()
  draft.discard()
  expect(second.release).toHaveBeenCalledOnce()
  expect(first.release).toHaveBeenCalledOnce()
})

it('releases uploads that finish after a draft is discarded', () => {
  const draft = new GenerationDraft()
  const late = { blob: {}, release: vi.fn(async () => {}) }
  draft.discard()
  expect(draft.attach(late)).toBe(false)
  expect(late.release).toHaveBeenCalledOnce()
})
