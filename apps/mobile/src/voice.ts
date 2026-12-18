export type AudioFeatures = {
  voice_enabled?: boolean;
  audio_interfaces?: {
    batch_asr?: { available?: boolean };
    streaming_asr?: { available?: boolean };
    realtime_voice?: { available?: boolean; engine?: string; native_tools?: boolean };
  };
};

export type VoiceSession = {
  id: string; ws_url: string; ws_protocol: string; wire_protocol: string;
  persona_text: string; engine: string; tools?: { name: string }[];
  audio: { format: string; input_sample_rate: number; output_sample_rate: number };
};

export const sessions = '/api/v1/voice/sessions';
export function sessionPath(id: string) {
  if (!/^[\da-f]{8}-(?:[\da-f]{4}-){3}[\da-f]{12}$/i.test(id)) throw Error('Invalid voice session ID.');
  return sessions + '/' + id;
}

export function voiceUrl(origin: string, session: VoiceSession) {
  const path = sessionPath(session.id) + '/stream';
  if (session.ws_url !== path || !/^brazier\.voice\.[a-zA-Z0-9_-]+$/.test(session.ws_protocol))
    throw Error('Invalid voice stream ticket or address.');
  if (session.wire_protocol !== 'openai-realtime-duplex' || session.audio?.format !== 'pcm16' ||
      session.audio.input_sample_rate !== 16000 || session.audio.output_sample_rate !== 44100)
    throw Error('This host uses an unsupported voice format.');
  return origin.replace(/^http/, 'ws') + path;
}

export function sessionUpdate(session: VoiceSession, tools: boolean) {
  return { type: 'session.update', session: {
    modalities: ['audio', 'text'], input_audio_format: 'pcm16', output_audio_format: 'pcm16',
    instructions: session.persona_text, tools: tools ? session.tools ?? [] : [],
    ...(tools && session.tools?.length ? { tool_choice: 'auto' } : {}),
  } };
}

export function canDictate(features?: AudioFeatures) {
  return !!(features?.audio_interfaces?.batch_asr?.available || features?.audio_interfaces?.streaming_asr?.available);
}

export function offerVoice(features: AudioFeatures | undefined, empty: boolean, draft: string, blocked: boolean) {
  return !!features?.voice_enabled && !!features.audio_interfaces?.realtime_voice?.available && empty && !draft.trim() && !blocked;
}
