declare const __BRAZIER_VOICE_ENABLED__: boolean

/** Replaced by electron-vite at build time. Experimental voice is opt-in. */
export const VOICE_ENABLED = typeof __BRAZIER_VOICE_ENABLED__ !== 'undefined' && __BRAZIER_VOICE_ENABLED__
export function voiceModeAvailable(mode: string): boolean {
  return mode !== 'voice' || VOICE_ENABLED
}
