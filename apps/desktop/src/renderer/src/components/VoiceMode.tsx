import {
  AlertTriangle,
  AudioLines,
  Bot,
  Download,
  LoaderCircle,
  Mic,
  MicOff,
  PhoneOff,
  ShieldAlert,
  Square,
  Timer,
  Volume2,
  VolumeX
} from 'lucide-react'
import { useEffect, useRef, useState } from 'react'
import type { BundledTool, LocalModel, RuntimeSettings } from '../api'
import { SPEECH_THRESHOLD } from '../audio/utterance'
import { primeVoiceAudio } from '../audio/voiceStream'
import { modelDisplayName } from '../model-utils'
import { VOICE_BACKGROUND_ROUTING_OPTIONS } from '../session/backgroundRouting'
import type { VoiceSessionTarget } from '../session/config'
import type { SessionCoordinatorHandle } from '../session/useSessionCoordinator'
import {
  VOICE_QUALIFICATION_PHRASES,
  buildVoiceQualificationResult,
  countRecognizedQualificationPhrases
} from '../session/voiceQualification'
import { VoiceSessionConfig } from './VoiceSessionConfig'
import type { ManageSection } from './ManagePanel'
import { Markdown } from './Markdown'
import { errorText } from '../errorText'
import { createBottomFollower } from '../stickToBottom'

type Props = {
  models: LocalModel[]
  realtimeAvailable: boolean
  /** Voice model chosen in this workspace; empty when none is installed. */
  modelId: string
  onModelChange: (modelId: string) => void
  /** Whether the browser can capture and encode audio at all. */
  audioSupported: boolean
  /**
   * Which ASR interfaces the daemon reports as usable. PersonaPlex reports only
   * its own speech, so with none of them a spoken turn never becomes text and
   * nothing reaches the conversation — except with `neither`, which needs no
   * transcript at all.
   */
  asrAvailable: { batch: boolean; streaming: boolean }
  persona: string
  onPersonaChange: (persona: string) => void
  /** Everything the session about to start is configured from. */
  chatModelId: string
  onChatModelChange: (modelId: string) => void
  tools: BundledTool[]
  enabledTools: string[]
  onEnabledToolsChange: (names: string[]) => void
  settings: RuntimeSettings | null
  onSettingsSaved: (settings: RuntimeSettings) => void
  onRuntimeActivated?: () => void
  onOpenManage?: (section: ManageSection) => void
  onAgentSessionBound: (agentSessionId: string) => void
  /** The shared conversation. Voice turns land in it beside typed ones. */
  session: SessionCoordinatorHandle
  onError: (message: string | null) => void
}

/** Engine ids as the daemon reports them, in the words the UI uses elsewhere. */
const ASR_LABELS: Record<string, string> = {
  'whisper.cpp': 'Whisper',
  'streaming-asr': 'Nemotron streaming'
}

/**
 * Where a live voice session sends what you say. Each choice names one
 * destination: a turn that could go to either place gives no way to tell which
 * answered, and no way to aim the next one.
 */
const TARGETS: Array<[VoiceSessionTarget, string, string]> = [
  [
    'chat',
    'Chat',
    'Your words go to the chat model and are saved in this conversation.'
  ],
  [
    'agent',
    'Agent',
    'Your words go to this conversation’s agent task. Without a task attached, turns are refused.'
  ],
  [
    'neither',
    'Neither',
    'Talk to the voice model directly. Nothing is saved.'
  ]
]

export function VoiceMode(props: Props): React.JSX.Element {
  const { session } = props
  const { snapshot, config, outputLevel } = session
  const [muted, setMuted] = useState(false)
  const [busy, setBusy] = useState(false)
  const [resolvingApproval, setResolvingApproval] = useState(false)
  const [microphoneClass, setMicrophoneClass] = useState<'built-in' | 'usb'>('built-in')
  const [qualificationTrial, setQualificationTrial] = useState<null | {
    phase: 'speech' | 'noise'
    transcriptBaseline: number
    transcriptTextBaseline: number
    vadProcessedBaseline: number
    interruptBaseline: number
    speechTranscriptEnd?: number
    speechTranscriptTextEnd?: number
    noiseStartedAt?: number
  }>(null)
  const scrollAnchor = useRef<HTMLDivElement>(null)

  const needsTranscripts = config.voiceSessionTarget !== 'neither'
  const anyAsr = props.asrAvailable.batch || props.asrAvailable.streaming
  const live = snapshot.voiceStatus === 'live'
  const starting = snapshot.voiceStatus === 'starting'
  const selected = props.models.find((model) => model.id === props.modelId)
  const task = snapshot.task
  const speaking = outputLevel > 0.02
  const working = snapshot.activeCorrelationId !== null
  /**
   * Why a conversation cannot start, in the order the user would fix them.
   * Empty when nothing is in the way.
   *
   * "Not connected" on its own read like a fault and sent people hunting
   * through Runtimes for a runtime that was already active, when what was
   * actually missing was ASR.
   */
  const blockedReason = !props.realtimeAvailable
    ? 'Voice isn’t set up yet'
    : !props.audioSupported
      ? 'Audio capture unavailable'
      : needsTranscripts && !anyAsr
        ? 'Transcription not installed'
        : ''
  const blocked = blockedReason !== ''

  const follower = useRef(createBottomFollower()).current
  const lastMessage = snapshot.messages.at(-1)
  const ownMessage = lastMessage?.role === 'user' ? lastMessage.id : null
  useEffect(() => {
    // The reader's own turn brings the conversation back to the end.
    if (ownMessage) follower.follow()
  }, [follower, ownMessage])
  const openConversation = lastMessage?.conversationId ?? null
  const sessionLive = snapshot.voiceStatus === 'live'
  useEffect(() => {
    // Another conversation or a new session starts at the end.
    follower.follow()
  }, [follower, openConversation, sessionLive])
  useEffect(() => {
    if (!follower.following()) return
    scrollAnchor.current?.scrollIntoView({ behavior: snapshot.streamingText ? 'auto' : 'smooth' })
  }, [
    follower,
    openConversation,
    sessionLive,
    snapshot.messages.length,
    snapshot.streamingText,
    snapshot.partialTranscript
  ])

  useEffect(() => {
    setResolvingApproval(false)
  }, [snapshot.pendingApproval])

  useEffect(() => {
    if (snapshot.voiceStatus === 'off' || snapshot.voiceStatus === 'error') {
      setQualificationTrial(null)
      setMuted(false)
    }
  }, [snapshot.voiceStatus])

  async function guard(action: () => Promise<void>): Promise<void> {
    setBusy(true)
    props.onError(null)
    try {
      await action()
    } catch (cause) {
      props.onError(errorText(cause))
    } finally {
      setBusy(false)
    }
  }

  function toggleMute(): void {
    const next = !muted
    setMuted(next)
    session.setMuted(next)
  }

  function startQualificationTrial(): void {
    const metrics = session.metrics()
    setQualificationTrial({
      phase: 'speech',
      transcriptBaseline: metrics.transcriptWaitMs.length,
      transcriptTextBaseline: metrics.transcriptTexts.length,
      vadProcessedBaseline: snapshot.capture.vadProcessedWindows,
      interruptBaseline: metrics.interruptToSpeechStopMs.length
    })
  }

  function startQualificationNoiseWindow(): void {
    if (!qualificationTrial || qualificationTrial.phase !== 'speech') return
    setQualificationTrial({
      ...qualificationTrial,
      phase: 'noise',
      speechTranscriptEnd: session.metrics().transcriptWaitMs.length,
      speechTranscriptTextEnd: session.metrics().transcriptTexts.length,
      noiseStartedAt: Date.now()
    })
  }

  async function saveTrialReport(): Promise<void> {
    if (
      !qualificationTrial ||
      qualificationTrial.phase !== 'noise' ||
      qualificationTrial.speechTranscriptEnd === undefined ||
      qualificationTrial.speechTranscriptTextEnd === undefined ||
      qualificationTrial.noiseStartedAt === undefined
    ) {
      throw new Error('Finish the speech and noise phases before saving qualification evidence.')
    }
    const allMetrics = session.metrics()
    const noiseMinutes = (Date.now() - qualificationTrial.noiseStartedAt) / 60_000
    const report = await buildVoiceQualificationResult({
      host: await window.brazier.qualificationHost(),
      microphoneClass,
      expectedSpeechUtterances: VOICE_QUALIFICATION_PHRASES.length,
      recognizedSpeechUtterances: countRecognizedQualificationPhrases(
        allMetrics.transcriptTexts.slice(
          qualificationTrial.transcriptTextBaseline,
          qualificationTrial.speechTranscriptTextEnd
        )
      ),
      noiseMinutes,
      falseNoiseUtterances:
        allMetrics.transcriptWaitMs.length - qualificationTrial.speechTranscriptEnd,
      captureVad: snapshot.capture.vad,
      vadWindowP95Ms: snapshot.capture.vadInferenceP95Ms,
      vadQueueLagP95Ms: snapshot.capture.vadQueueLagP95Ms,
      vadSamples: snapshot.capture.vadProcessedWindows - qualificationTrial.vadProcessedBaseline,
      models: { voice: props.modelId, background: props.chatModelId },
      metrics: {
        transcriptWaitMs: allMetrics.transcriptWaitMs.slice(
          qualificationTrial.transcriptBaseline,
          qualificationTrial.speechTranscriptEnd
        ),
        interruptToSpeechStopMs: allMetrics.interruptToSpeechStopMs.slice(
          qualificationTrial.interruptBaseline
        )
      }
    })
    const bytes = new TextEncoder().encode(`${JSON.stringify(report, null, 2)}\n`)
    const saved = await window.brazier.saveFile(
      `brazier-voice-${report.host_id}-${new Date().toISOString().replace(/[:.]/g, '-')}.json`,
      bytes.buffer
    )
    if (!saved) return
    setQualificationTrial(null)
    if (!report.passed) {
      throw new Error('The report was saved, but this trial did not satisfy the beta qualification gate.')
    }
  }

  /**
   * Shown wherever the agent destination is in force. Speech reaching an agent
   * means a misheard word can edit files and run commands. A call the permission
   * broker holds needs a spoken yes or a click — but the broker only holds what
   * its mode says to hold, and
   * the transcript is still the least reliable input in the application.
   */
  const agentWarning = (
    <p className="voice-danger">
      <AlertTriangle size={14} />
      <span>
        Experimental. Held actions need a spoken yes; with permissions skipped, the agent acts on
        whatever it heard.
      </span>
    </p>
  )

  const statusLabel = starting
    ? 'Loading voice model…'
    : live
      ? muted
        ? 'Microphone muted'
        : speaking
          ? 'Speaking'
          : working
            ? 'Working…'
            : // Speech detection and transcription can each stall without a
              // word, so the bar names the step the microphone has reached.
              snapshot.hearing === 'speaking'
              ? 'Hearing you…'
              : snapshot.hearing === 'transcribing'
                ? 'Transcribing…'
                : 'Listening'
      : snapshot.voiceStatus === 'error'
        ? `Stopped: ${snapshot.voiceError ?? 'unknown error'}`
        : blockedReason || 'Ready'

  return (
    <section className="voice-mode">
      <header className="voice-bar">
        <div className={`voice-status ${live ? 'live' : ''}`}>
          <span className="voice-status-dot" />
          <span>{statusLabel}</span>
        </div>
        {/* Labelled, because two bare bars stacked together gave no way to tell
            the microphone from the model — and "the meter moves" then says
            nothing about whether anything is being heard. */}
        <div className="voice-meters" hidden={!live}>
          <div className="voice-meter-row" title="What the microphone is picking up">
            <Mic size={12} />
            <div className="voice-meter">
              <div
                className="voice-meter-fill"
                style={{ width: `${Math.round(session.inputLevel * 100)}%` }}
              />
            </div>
          </div>
          <div className="voice-meter-row" title="What the model is playing back">
            <Volume2 size={12} />
            <div className="voice-meter">
              <div
                className="voice-meter-fill model"
                style={{ width: `${Math.round(session.outputLevel * 100)}%` }}
              />
            </div>
          </div>
        </div>
        <div className="voice-bar-spacer" />
        {props.modelId ? (
          <span className="voice-status-model">
            {modelDisplayName(props.modelId, selected).title}
          </span>
        ) : null}
        {qualificationTrial?.phase === 'noise' ? (
          <button
            type="button"
            title="Save the trial report"
            onClick={() => void guard(saveTrialReport)}
          >
            <Download size={15} /> Save qualification
          </button>
        ) : null}
        {starting ? (
          <button
            type="button"
            className="danger"
            disabled={busy}
            onClick={() => void guard(() => session.endVoice())}
          >
            <PhoneOff size={15} /> Cancel
          </button>
        ) : live ? (
          <>
            <button
              type="button"
              className={muted ? 'toggled' : ''}
              disabled={busy}
              onClick={toggleMute}
            >
              {muted ? <MicOff size={15} /> : <Mic size={15} />}
              {muted ? 'Unmute' : 'Mute'}
            </button>
            {/* Three controls, because silencing the voice, dropping this
                answer, and abandoning the task are different decisions. */}
            <button
              type="button"
              title="Silence the voice. Any task keeps running."
              onClick={() => void guard(() => session.stopSpeaking())}
            >
              <VolumeX size={15} /> Stop speaking
            </button>
            <button
              type="button"
              className="danger"
              disabled={!working}
              title="Stop the current response"
              onClick={() => void guard(() => session.cancelResponse())}
            >
              <Square size={13} fill="currentColor" /> Cancel task
            </button>
            <button
              type="button"
              className="danger"
              disabled={busy}
              onClick={() => void guard(() => session.endVoice())}
            >
              <PhoneOff size={15} /> End
            </button>
          </>
        ) : null}
      </header>

      {live ? (
        <section className="voice-qualification" aria-label="Voice hardware qualification">
          {!qualificationTrial ? (
            <>
              <span>Beta hardware trial</span>
              <select
                aria-label="Qualification microphone class"
                value={microphoneClass}
                onChange={(event) => setMicrophoneClass(event.target.value as 'built-in' | 'usb')}
              >
                <option value="built-in">Built-in microphone</option>
                <option value="usb">USB microphone</option>
              </select>
              <button
                type="button"
                disabled={!anyAsr || snapshot.capture.vad !== 'silero-v5'}
                title={
                  !anyAsr
                    ? 'Install a transcription runtime first'
                    : snapshot.capture.vad !== 'silero-v5'
                      ? 'Needs Silero voice detection'
                      : 'Run the speech and noise test'
                }
                onClick={startQualificationTrial}
              >
                Qualify voice
              </button>
            </>
          ) : qualificationTrial.phase === 'speech' ? (
            <details open>
              <summary>
                Read all {VOICE_QUALIFICATION_PHRASES.length} sentences once, and interrupt at
                least three answers
              </summary>
              <ol>
                {VOICE_QUALIFICATION_PHRASES.map((phrase) => <li key={phrase}>{phrase}</li>)}
              </ol>
              <button type="button" onClick={startQualificationNoiseWindow}>
                All read — start noise window
              </button>
            </details>
          ) : (
            <span>
              Noise window: {((Date.now() - (qualificationTrial.noiseStartedAt ?? Date.now())) / 60_000).toFixed(1)} / 5 minutes.
              Do not speak; use the room normally. Save from the top bar when complete.
            </span>
          )}
        </section>
      ) : null}

      {/* A live session that cannot transcribe, or whose turns are refused,
          fails once per utterance and otherwise looks exactly like one that is
          listening. Say so where the user is looking. */}
      {live && (snapshot.notice || snapshot.voiceError) ? (
        <p className="voice-live-notice">
          <AlertTriangle size={13} />
          <span>{snapshot.notice ?? snapshot.voiceError}</span>
        </p>
      ) : null}

      {live && config.voiceSessionTarget === 'agent' ? agentWarning : null}

      {/* A held call is otherwise only visible in the agent panel, which the
          person talking is very likely not looking at. Buttons as well as
          words: a spoken yes is the convenience, not the only way through. */}
      {live && snapshot.pendingApproval ? (
        <div
          className={`voice-approval ${snapshot.pendingApproval.environment === 'host' ? 'host' : ''}`}
        >
          <ShieldAlert size={16} />
          <div className="voice-approval-body">
            <strong>{snapshot.pendingApproval.summary}</strong>
            <span>
              {snapshot.pendingApproval.tool} · {snapshot.pendingApproval.risk} ·{' '}
              {snapshot.pendingApproval.environment === 'host'
                ? `outside the sandbox on ${snapshot.pendingApproval.executionLocation.daemon_display_name}`
                : `in the sandbox on ${snapshot.pendingApproval.executionLocation.daemon_display_name}`}
              {' · '}{snapshot.pendingApproval.executionLocation.platform}/
              {snapshot.pendingApproval.executionLocation.arch}
            </span>
            <span className="voice-approval-hint">
              Say <strong>yes</strong> to allow it or <strong>no</strong> to stop. Anything else
              leaves it held.
            </span>
          </div>
          <button
            type="button"
            className="danger"
            disabled={resolvingApproval}
            onClick={() => {
              if (resolvingApproval) return
              setResolvingApproval(true)
              void guard(() => session.resolveApproval('deny')).finally(() =>
                setResolvingApproval(false)
              )
            }}
          >
            {resolvingApproval ? <LoaderCircle className="spin" size={14} /> : null}
            Refuse
          </button>
          <button
            type="button"
            className="primary"
            disabled={resolvingApproval}
            onClick={() => {
              if (resolvingApproval) return
              setResolvingApproval(true)
              void guard(() => session.resolveApproval('approve')).finally(() =>
                setResolvingApproval(false)
              )
            }}
          >
            {resolvingApproval ? <LoaderCircle className="spin" size={14} /> : null}
            Allow once
          </button>
        </div>
      ) : null}

      {live ? (
        <div
          className="voice-conversation"
          onScroll={(event) => follower.scrolled(event.currentTarget)}
        >
          {snapshot.messages.length === 0 && !snapshot.streamingText ? (
            <>
              <p className="voice-hint">
                {config.voiceSessionTarget === 'neither'
                  ? 'Go ahead. Nothing is saved.'
                  : config.voiceBackgroundRouting === 'always'
                    ? 'Go ahead. Each turn is sent when you pause.'
                    : config.voiceBackgroundRouting === 'auto'
                      ? 'Go ahead. Ask for real work and it goes to the background.'
                      : 'Go ahead. Ask explicitly when you want background work.'}
              </p>
              {/* Until the first turn lands, say what the microphone is
                  actually delivering. "Nothing happened" has two causes that
                  look identical — no audio arriving, and audio too quiet to
                  count as speech — and the tooltip tells them apart. */}
              <p
                className="voice-capture"
                title={
                  snapshot.capture.frames === 0
                    ? undefined
                    : snapshot.capture.vad === 'silero-v5'
                    ? `Microphone: ${snapshot.capture.frames} frames, Silero speech probability ${(
                      snapshot.capture.speechProbability ?? 0
                      ).toFixed(2)}, VAD ${snapshot.capture.vadInferenceMs.toFixed(
                        1
                      )} ms/window with ${snapshot.capture.vadQueueLagMs.toFixed(
                        0
                      )} ms queued, loudest recent ${snapshot.capture.peak.toFixed(3)}. ${
                        snapshot.capture.status
                      }`
                    : `Microphone: ${snapshot.capture.frames} frames, loudest recent ${snapshot.capture.peak.toFixed(
                        3
                      )} — fallback speech has to clear ${(
                        snapshot.capture.gate || SPEECH_THRESHOLD
                      ).toFixed(3)}, the room reads ${snapshot.capture.noiseFloor.toFixed(4)}. ${
                        snapshot.capture.status
                      }`
                }
              >
                {snapshot.capture.frames === 0
                  ? `No audio from the microphone yet${
                      snapshot.capture.status ? ` — ${snapshot.capture.status}` : ''
                    }`
                  : 'Microphone is live'}
              </p>
            </>
          ) : (
            snapshot.messages.map((message) => (
              <article className={`voice-turn ${message.role} ${message.status}`} key={message.id}>
                <div className="voice-turn-who">
                  {message.role === 'user' ? (
                    <>
                      <Mic size={12} /> You
                    </>
                  ) : message.role === 'system' ? (
                    'System'
                  ) : (
                    <>
                      <Bot size={12} /> {message.source === 'assistant_agent' ? 'Agent' : 'Brazier'}
                    </>
                  )}
                  {message.status !== 'final' && (
                    <span className="turn-badge">{message.status}</span>
                  )}
                </div>
                <Markdown>{message.content}</Markdown>
              </article>
            ))
          )}
          {snapshot.streamingText ? (
            <article className="voice-turn assistant">
              <div className="voice-turn-who">
                <Bot size={12} /> Answering
                <LoaderCircle className="spin" size={12} />
              </div>
              <Markdown>{snapshot.streamingText}</Markdown>
            </article>
          ) : null}
          {snapshot.partialTranscript ? (
            <article className="voice-turn user partial">
              <div className="voice-turn-who">
                <AudioLines size={12} /> Hearing
              </div>
              <p>{snapshot.partialTranscript}</p>
            </article>
          ) : null}
          <div ref={scrollAnchor} />
        </div>
      ) : (
        <div className="voice-setup">
          <div className="voice-setup-inner">
            <div className="voice-setup-mark">
              <AudioLines size={26} />
            </div>
            <h2>Talk to it</h2>
            <p className="mode-empty">
              Full-duplex speech with PersonaPlex. Use headphones so it doesn’t hear itself.
            </p>

            {props.realtimeAvailable && !props.audioSupported ? (
              <p className="mode-empty">
                This build can’t encode voice audio (WebCodecs Opus is missing).
              </p>
            ) : null}
            {props.realtimeAvailable && !anyAsr && needsTranscripts ? (
              <div className="mode-empty-state">
                <p className="mode-empty">
                  Sending your words to a model needs transcription: WhisperKit, whisper.cpp with a
                  Whisper model, or streaming ASR with the Nemotron model. Or choose{' '}
                  <strong>Neither</strong> to talk to the voice model directly.
                </p>
                <div className="mode-empty-actions">
                  {props.onOpenManage ? (
                    <>
                      <button
                        type="button"
                        className="primary-action"
                        onClick={() => props.onOpenManage?.('runtimes')}
                      >
                        Open Runtimes
                      </button>
                      <button
                        type="button"
                        className="secondary-action"
                        onClick={() => props.onOpenManage?.('discover')}
                      >
                        Download ASR model
                      </button>
                    </>
                  ) : null}
                  <button
                    type="button"
                    className="secondary-action"
                    onClick={() => session.setConfig({ ...config, voiceSessionTarget: 'neither' })}
                  >
                    Use Neither (direct voice)
                  </button>
                </div>
              </div>
            ) : null}

            <label className="voice-field">
              <span className="section-label">Persona</span>
              <textarea
                value={props.persona}
                onChange={(event) => props.onPersonaChange(event.target.value)}
                rows={3}
                placeholder="Describe who the model should be…"
              />
            </label>

            <div className="voice-field">
              <span className="section-label">Send what I say to</span>
              <div className="voice-target-choices" role="radiogroup" aria-label="Send speech to">
                {TARGETS.map(([value, label, detail]) => (
                  <button
                    key={value}
                    type="button"
                    role="radio"
                    aria-checked={config.voiceSessionTarget === value}
                    className={config.voiceSessionTarget === value ? 'active' : ''}
                    title={detail}
                    onClick={() => session.setConfig({ ...config, voiceSessionTarget: value })}
                  >
                    {label}
                  </button>
                ))}
              </div>
              <p className="voice-notice">
                {TARGETS.find(([value]) => value === config.voiceSessionTarget)?.[2]}
              </p>
              {config.voiceSessionTarget === 'agent' ? agentWarning : null}
            </div>

            <VoiceSessionConfig
              target={config.voiceSessionTarget}
              models={props.models}
              voiceModelId={props.modelId}
              onVoiceModelChange={props.onModelChange}
              chatModelId={props.chatModelId}
              onChatModelChange={props.onChatModelChange}
              tools={props.tools}
              enabledTools={props.enabledTools}
              onEnabledToolsChange={props.onEnabledToolsChange}
              settings={props.settings}
              onSettingsSaved={props.onSettingsSaved}
              onRuntimeActivated={props.onRuntimeActivated}
              onOpenManage={props.onOpenManage}
              asrAvailable={props.asrAvailable}
              asrPreference={config.asrPreference}
              onAsrPreferenceChange={(asrPreference) =>
                session.setConfig({ ...config, asrPreference })
              }
              agentSessionId={snapshot.agentSessionId}
              onAgentSessionBound={props.onAgentSessionBound}
              onError={props.onError}
            />

            <div className="voice-options">
              <label className="voice-field">
                <span>Send transcript to background</span>
                <select
                  value={config.voiceBackgroundRouting}
                  disabled={config.voiceSessionTarget === 'neither'}
                  onChange={(event) =>
                    session.setConfig({
                      ...config,
                      voiceBackgroundRouting: event.target
                        .value as typeof config.voiceBackgroundRouting
                    })
                  }
                >
                  {VOICE_BACKGROUND_ROUTING_OPTIONS.map((option) => (
                    <option key={option.value} value={option.value}>
                      {option.label}
                    </option>
                  ))}
                </select>
                <small>
                  {
                    VOICE_BACKGROUND_ROUTING_OPTIONS.find(
                      (option) => option.value === config.voiceBackgroundRouting
                    )?.detail
                  }
                </small>
              </label>
              <label>
                <input
                  type="checkbox"
                  checked={config.interruptCancelsAgent}
                  onChange={(event) =>
                    session.setConfig({ ...config, interruptCancelsAgent: event.target.checked })
                  }
                />
                Interrupting also cancels the task
              </label>
            </div>

            <button
              type="button"
              className="primary voice-start"
              disabled={starting || blocked}
              title={starting ? 'Starting…' : blocked ? blockedReason : undefined}
              onClick={() => {
                primeVoiceAudio()
                void guard(() => session.startVoice())
              }}
            >
              {starting ? <LoaderCircle className="spin" size={16} /> : <Mic size={16} />}
              Start conversation
            </button>
          </div>
        </div>
      )}

      {/* Which interface should transcribe a spoken turn is an open question,
          and the honest answer is whichever is faster on this machine. Say what
          each one is actually costing rather than leaving it to be felt. */}
      {live && snapshot.transcription.length > 0 ? (
        <p className="voice-asr-cost">
          <Timer size={12} />
          {snapshot.transcription.map((cost) => (
            <span
              key={cost.engine}
              title={`${cost.startedAtPause} of ${cost.utterances} started at a pause`}
            >
              {ASR_LABELS[cost.engine] ?? cost.engine}: {(cost.averageMs / 1000).toFixed(2)}s per
              turn ({cost.realTimeFactor.toFixed(2)}× real time, {(cost.averageWaitMs / 1000).toFixed(2)}s
              wait)
            </span>
          ))}
        </p>
      ) : null}

      {live && config.showVoiceTranscripts && snapshot.voiceModelText ? (
        <details className="voice-model-text">
          <summary>
            <Bot size={12} /> Voice model’s own words
          </summary>
          <p>{snapshot.voiceModelText.slice(-600)}</p>
          <small>
            Unchecked and not saved to the conversation.
          </small>
        </details>
      ) : null}

      {live && task ? (
        <div className="voice-task">
          <strong>
            {task.label} · {task.status}
            {task.activeTool ? ` · ${task.activeTool}` : ''}
          </strong>
          {task.confirmedResults.length > 0 ? (
            <ul>
              {task.confirmedResults.slice(-3).map((result, index) => (
                <li key={`${result}-${index}`}>{result}</li>
              ))}
            </ul>
          ) : null}
        </div>
      ) : null}
    </section>
  )
}
