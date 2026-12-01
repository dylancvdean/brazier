import { describe, expect, it } from 'vitest'
import { errorText, runStatusLabel, UNREACHABLE_TEXT } from './errorText'

describe('errorText', () => {
  it('keeps a message that already says what happened', () => {
    expect(errorText(new Error('The model file is missing.'))).toBe('The model file is missing.')
    expect(errorText('Choose a model first.')).toBe('Choose a model first.')
  })

  it('explains a request that never reached Brazier', () => {
    expect(errorText(new TypeError('Failed to fetch'))).toBe(UNREACHABLE_TEXT)
    expect(errorText(new TypeError('NetworkError when attempting to fetch resource.'))).toBe(UNREACHABLE_TEXT)
  })

  it('drops the wrapper Electron puts around a main-process error', () => {
    expect(
      errorText(new Error("Error invoking remote method 'connections:verify': Error: The handshake timed out."))
    ).toBe('The handshake timed out.')
    expect(errorText(new Error("Error invoking remote method 'x': TypeError: fetch failed"))).toBe(UNREACHABLE_TEXT)
  })

  it('says what a bare HTTP status means', () => {
    expect(errorText(new Error('Request failed with status 401.'))).toMatch(/no longer authorized/)
    expect(errorText(new Error('Request failed with status 502.'))).toMatch(/HTTP 502/)
    expect(errorText(new Error('Request failed with status 404.'))).toMatch(/Update it/)
  })

  it('shows a daemon fragment as a sentence and leaves field names alone', () => {
    expect(errorText(new Error('stop the agent before applying its worktree changes'))).toBe(
      'Stop the agent before applying its worktree changes.'
    )
    expect(errorText(new Error('sample_rate must be between 8000 and 96000'))).toBe(
      'sample_rate must be between 8000 and 96000.'
    )
    expect(errorText(new Error('Already a sentence.'))).toBe('Already a sentence.')
    expect(errorText(errorText(new Error('pairing request does not exist')))).toBe('Pairing request does not exist.')
  })

  it('never shows an object dump or an empty banner', () => {
    expect(errorText({ code: 7 })).toBe('Something went wrong. Try again.')
    expect(errorText(undefined)).toBe('Something went wrong. Try again.')
    expect(errorText(new Error(''))).toBe('Something went wrong. Try again.')
    expect(errorText(new DOMException('signal is aborted without reason', 'AbortError'))).toBe(
      'The request was cancelled.'
    )
  })
})

describe('runStatusLabel', () => {
  it('reads as a word, not a host identifier', () => {
    expect(runStatusLabel('idle')).toBe('Not started')
    expect(runStatusLabel('cancelled')).toBe('Stopped')
    expect(runStatusLabel('waiting_for_approval')).toBe('Waiting for approval')
    expect(runStatusLabel(null)).toBe('Not started')
  })
})
