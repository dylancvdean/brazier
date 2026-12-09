import { describe, expect, it } from 'vitest'

import { MANAGED_FARA_BUNDLES, modelIdForManagedFara, recipeForModel } from './recipes'

describe('computer-use recipes', () => {
  it('routes managed model and projector pairs to a compatible computer-use recipe', () => {
    for (const bundle of MANAGED_FARA_BUNDLES) {
      expect(bundle.modelFile).toMatch(/\.gguf$/)
      expect(bundle.projectorFile).toMatch(/\.gguf$/)
      expect(modelIdForManagedFara(bundle)).toBe(
        `gguf:${bundle.quantRepo}/${bundle.modelFile}`
      )
      expect(recipeForModel(modelIdForManagedFara(bundle))?.actionDialect).toBe('fara-xml')
    }
  })
})
