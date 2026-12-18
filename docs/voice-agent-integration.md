# Realtime voice: direct native-tool duplex models

Brazier's Voice workspace talks directly to a native tool-support duplex
multimodal model. It no longer supports PersonaPlex / Moshi models and no longer
orchestrates a voice model with a separate LLM through ASR transcript routing.
Spoken turns are not submitted to Chat or Agent, there is no shared
voice/chat/agent coordinator, no voice context prompt builder, and no
background routing preference.

## Supported voice engines

| Engine | Runtime | Protocol | Notes |
| --- | --- | --- | --- |
| `vllm-omni` | vLLM-Omni Python env (`vllm serve … --omni`) | OpenAI Realtime duplex (`/v1/realtime?duplex=1`) | Fish Realtime1-Mini Thinker/ATD + S2-Pro; native tool calls |
| `fish-mlx` | Bundled `brazier_fish_mlx` Python worker (Apple Silicon, experimental) | Same OpenAI Realtime duplex subset | Local Fish Realtime1-Mini MLX snapshots; native tool calls |

Model IDs are `vllm-omni:{owner}/{repo}` and `fish-mlx:{owner}/{repo}`.
PersonaPlex (`personaplex`, `personaplex-mlx`) engine recipes, model IDs, and
download handling were removed. Persisted settings that still name those values
are ignored gracefully: stale voice interpreter overrides are skipped, a stale
PersonaPlex default voice model is cleared, and legacy `personaplex` download
queue rows fail cleanly.

## Components

| Concern | Owner | Notes |
| --- | --- | --- |
| Voice runtime | `crates/brazier-runtime/src/voice.rs` | Resolves the `vllm-omni` / `fish-mlx` Python env and local snapshot, spawns the loopback server, and waits for `/health`. Single active session. |
| Voice API | `crates/brazierd/src/api.rs` | `POST/GET /api/v1/voice/sessions`, `DELETE /api/v1/voice/sessions/{id}`, `GET …/stream`, `POST …/tools/execute`, `POST /api/v1/voice/license-consent`. |
| Voice transport | `apps/gpui/src/voice.rs` | Raw PCM16 16 kHz input, 44.1 kHz output, `session.update` with persona and tools, `function_call_arguments.done` handling, backend `input_audio_transcription.completed` display. |
| Voice capture | `apps/gpui/src/domains/voice/capture.rs`, `segmenter.rs`, `silero.rs` | Bundled Silero VAD v5 with energy fallback for barge-in, echo protection, and qualification metrics. It is not an ASR/routing front-end. |
| Dictation / transcription | `crates/brazier-runtime/src/{whisper,whisperkit,streaming_asr}.rs`, `apps/gpui/src/domains/voice/requests.rs` | Separate batch WAV transcription and dictation paths over `POST /v1/audio/transcriptions`; independent of live voice. |
| Voice UI | `apps/gpui/src/domains/voice.rs` | Model/runtime/persona setup, transcript, native tool activity, levels, VAD diagnostics, and qualification report. |

## Mobile

The mobile client uses the same paired-host endpoints. The protocol
checks and launch rules live in `apps/mobile/src/voice.ts`, with the call UI
and lifecycle in `Voice.tsx` and PCM framing in `pcm.ts`. The native bridges
in `apps/mobile/plugins/voice` use the existing paired certificate policy.
The stream ticket travels in the WebSocket subprotocol, never in the URL.
The client only deletes the session it created. A different active session
must end before a phone can take its place.

### Device checks

1. Pair one management device and an inference-only device. Change Advanced
   on the first. Reopen the second and check that it can start a call without
   editing defaults. Verify that a chat with messages, a draft, an attachment
   or a pending turn keeps its normal composer.
2. Deny microphone permission and verify that no session starts. Grant it,
   start a call and check two-way audio, transcript, mute, interruption,
   speaker echo and Bluetooth routing. Verify that tools require opt-in.
3. Background the app, switch hosts, and disconnect during startup and
   playback. Verify the OS microphone indicator clears and the initiating
   host releases the session when reachable.
4. With live voice disabled, dictate into existing Chat and Agent drafts.
   Check cancellation, no speech, and an unavailable transcription engine.
   Verify that no draft is submitted automatically.

## Session flow

1. `POST /api/v1/voice/sessions` requires `openai-realtime-duplex` in
   `supported_protocols`. The daemon resolves a `vllm-omni` or `fish-mlx`
   runtime and optional local snapshot, enforces Fish Audio license consent for
   Fish checkpoints, and starts the server on an ephemeral loopback port.
2. The client connects through the ticket-authenticated daemon WebSocket proxy.
   It sends a `session.update` carrying persona instructions and the host's
   allowed tool definitions.
3. Audio flows directly between the model and the browser/client capture and
   playback graph. The model emits audio deltas, assistant text deltas, and
   user transcripts; the client displays them without persisting them to chat.
4. When the model emits a native function call
   (`response.function_call_arguments.done`), the client posts it to
   `/api/v1/voice/sessions/{id}/tools/execute`. The daemon executes only enabled
   host tools, returns the result, and the client sends the
   `function_call_output` plus a `response.create` continuation.
5. Ending the session or hitting the duration cap stops the Python server and
   clears the single active session.

## Deliberately removed

- PersonaPlex / Moshi server launch, model IDs, model store paths, download
  endpoint, recipes, runtime slots, and UI entries.
- Voice-to-Chat / Voice-to-Agent transcript routing, local live ASR for routing,
  voice context prompt construction, background routing preferences, target
  destination selection, active agent binding from voice, and spoken agent
  approval forwarding.
- The shared voice/chat/agent coordinator integration. Chat and Agent keep their
  own conversation/persistence behavior; Voice is a direct duplex model surface.

Legacy Electron/Swift clients that only speak the removed Moshi binary protocol
are rejected by the voice session API with a clear `openai-realtime-duplex`
client requirement.
