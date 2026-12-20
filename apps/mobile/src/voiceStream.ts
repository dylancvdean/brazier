import type { daemonClient } from './api.ts';
import { errorText } from './errors.ts';
import { decode, packetizer } from './pcm.ts';
import { sessionUpdate, type VoiceSession } from './voice.ts';

type Options = {
  session: VoiceSession; tools: boolean; muted: boolean;
  send: (message: string) => void;
  play: (data: string) => void;
  flush: () => void;
  execute: ReturnType<typeof daemonClient>['voiceTool'];
  level: (value: number) => void;
  turn: (label: string, text: string, replace?: boolean) => void;
  fail: (message: string) => void;
  renew: (muted: boolean) => void;
};

/** Own the stream state for one ticket. A renewed session gets a new instance. */
export function voiceStream(options: Options) {
  const { session, tools, turn } = options;
  let stopped = false;
  let muted = options.muted;
  let speakingUntil = 0;
  let consecutiveLoud = 0;
  let ignoreUntil = 0;
  let pending = 0;
  let renewing = false;
  const calls = new Set<string>();
  const send = (event: object) => { if (!stopped) options.send(JSON.stringify(event)); };
  send(sessionUpdate(session, tools));

  function interrupt() {
    if (stopped) return;
    speakingUntil = 0;
    // Discard the tail of the interrupted response while cancellation travels to the host.
    ignoreUntil = Date.now() + 350;
    options.flush();
    send({ type: 'response.cancel' });
  }
  const packet = packetizer((audio, rms) => {
    options.level(Math.min(1, rms * 9));
    // Require two consecutive 80 ms frames above the noise floor during playback.
    consecutiveLoud = rms > 0.055 && speakingUntil > Date.now() ? consecutiveLoud + 1 : 0;
    if (consecutiveLoud === 2) interrupt();
    send({ type: 'input_audio_buffer.append', audio });
  });

  async function tool(callId: string, name: string, args: unknown) {
    if (!callId || calls.has(callId) || renewing) return;
    calls.add(callId);
    pending++;
    let output = 'Tool unavailable';
    try {
      if (tools && session.tools?.some(t => t.name === name)) {
        turn('Tool', name);
        const result = await options.execute(session.id, {
          call_id: callId, name, arguments: typeof args === 'string' ? JSON.parse(args || '{}') : args ?? {},
        });
        output = result.output;
        if (!stopped) turn(name, result.ok ? 'Completed' : 'Failed');
      }
    } catch (cause) {
      output = errorText(cause);
      if (!stopped) turn(name, output);
    }
    if (stopped) return;
    send({ type: 'conversation.item.create', item: { type: 'function_call_output', call_id: callId, output } });
    // All concurrent tools must return before asking the model to continue.
    if (--pending === 0) {
      if (renewing) options.renew(muted);
      else send({ type: 'response.create' });
    }
  }

  let partial = '';
  function message(raw: string) {
    if (stopped) return;
    let event: Record<string, any>;
    try {
      const parsed = JSON.parse(raw);
      if (!parsed || typeof parsed !== 'object') return;
      event = parsed as Record<string, any>;
    } catch {
      return;
    }
    const type = String(event.type);
    if (type === 'error') options.fail(event.error?.message || 'Voice server error.');
    else if (type === 'sessionLimitApproaching') {
      renewing = true;
      if (!pending) options.renew(muted);
    } else if (type === 'input_audio_buffer.speech_started') {
      speakingUntil = 0;
      options.flush();
    } else if (type === 'response.audio.delta' || type === 'response.output_audio.delta') {
      if (Date.now() < ignoreUntil || typeof event.delta !== 'string') return;
      // Three decoded bytes per four base64 characters, two bytes per sample.
      const duration = event.delta.length * 0.75 * 1000 / (2 * session.audio.output_sample_rate);
      speakingUntil = Math.max(Date.now(), speakingUntil) + duration;
      options.play(event.delta);
    } else if (type === 'conversation.item.input_audio_transcription.failed') {
      turn('Transcription', 'Speech could not be transcribed.');
    } else if (type === 'conversation.item.input_audio_transcription.completed') {
      if (event.transcript) turn('You', event.transcript);
    } else if (type === 'response.function_call_arguments.done') {
      void tool(event.call_id, event.name, event.arguments);
    } else if (/^response\.(output_)?(audio_transcript|text)\.(delta|done)$/.test(type)) {
      const continuing = !!partial;
      partial = event.transcript || event.text || partial + (event.delta || '');
      if (partial) turn('Assistant', partial, continuing);
      if (type.endsWith('.done')) partial = '';
    } else if (type === 'response.done') partial = '';
  }
  return {
    message, interrupt,
    capture(data: string) {
      if (stopped) return;
      const pcm = decode(data);
      packet(muted ? pcm.fill(0) : pcm);
    },
    mute(value: boolean) { muted = value; },
    stop() { stopped = true; },
  };
}
