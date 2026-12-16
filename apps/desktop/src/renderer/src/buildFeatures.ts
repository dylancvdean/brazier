/**
 * The legacy Electron voice UI speaks the removed PersonaPlex/Moshi binary
 * protocol. Hide it until the renderer gains a direct OpenAI Realtime duplex
 * transport; the daemon rejects clients that do not advertise
 * `openai-realtime-duplex`.
 */
export const VOICE_ENABLED = false
export function voiceModeAvailable(mode: string): boolean {
  return mode !== 'voice' || VOICE_ENABLED
}
