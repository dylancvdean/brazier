import { Image, LoaderCircle, Square, Users, Video } from 'lucide-react'
import { useEffect, useState } from 'react'
import {
  cancelGeneration,
  fetchGenerationActivity,
  type ActiveGeneration
} from '../api'
import { hostPhrase, useConnectionProfile } from '../connectionProfile'
import { startPolling } from '../polling'
import { useBlobUrls } from '../useBlobUrls'

function elapsedLabel(seconds: number): string {
  if (seconds < 60) return `${seconds}s`
  const minutes = Math.floor(seconds / 60)
  if (minutes < 60) return `${minutes}m ${seconds % 60}s`
  return `${Math.floor(minutes / 60)}h ${minutes % 60}m`
}

/**
 * The generation running right now, with the prompt behind it and a way to stop.
 *
 * A model can start a render that runs for hours from a prompt the user never
 * saw. Showing that prompt — and the picture it was handed — while the job is
 * still running is what makes stopping it a decision rather than a guess.
 */
export function GenerationActivity({
  onStopped
}: {
  onStopped?: () => void
}): React.JSX.Element | null {
  const [active, setActive] = useState<ActiveGeneration | null>(null)
  const [waiting, setWaiting] = useState(false)
  const [stopping, setStopping] = useState(false)
  const profile = useConnectionProfile()

  useEffect(() => {
    setActive(null)
    setWaiting(false)
    return startPolling(
      fetchGenerationActivity,
      (state) => {
        setActive(state.active)
        setWaiting(state.waitingForOtherUser)
      },
      1000
    )
  }, [profile.id])

  const initBlob = active?.init_image_blob ?? null
  const { urls } = useBlobUrls(initBlob ? [initBlob] : [])
  const initImageUrl = initBlob ? urls[initBlob] : undefined

  useEffect(() => {
    // Once the job is gone, let the surface refresh whatever it produced.
    if (!active) setStopping(false)
  }, [active])

  if (!active) {
    // A request held behind someone else's job would otherwise look stalled.
    // The host never says who the other user is or what they asked for.
    return waiting ? (
      <section className="generation-activity queue-wait" role="status" aria-live="polite">
        <div className="generation-activity-head">
          <Users size={14} />
          <strong>Waiting for another user’s job</strong>
          <span className="generation-activity-timing">
            {hostPhrase(profile)} is busy with someone else’s request. Yours starts as soon as it
            finishes.
          </span>
        </div>
      </section>
    ) : null
  }

  async function stop(): Promise<void> {
    setStopping(true)
    try {
      await cancelGeneration()
      onStopped?.()
    } catch {
      setStopping(false)
    }
  }

  const byModel = active.origin === 'model'
  const stepPercent =
    active.total_steps > 0
      ? Math.min(100, Math.round((active.current_step / active.total_steps) * 100))
      : 0
  return (
    <section className="generation-activity" role="status" aria-live="polite">
      <div className="generation-activity-head">
        <LoaderCircle className="spin" size={14} />
        {active.modality === 'video' ? <Video size={14} /> : <Image size={14} />}
        <strong>
          {byModel ? 'The model is generating' : 'Generating'} a {active.modality}
        </strong>
        <span className="generation-activity-timing">
          {active.current_step > 0
            ? `Step ${active.current_step} of ${active.total_steps}`
            : `Preparing · ${active.total_steps} steps`}
          {' · '}
          {elapsedLabel(active.elapsed_secs)} · gives up after{' '}
          {elapsedLabel(active.timeout_secs)}
        </span>
        <button
          type="button"
          className="chip-button subtle"
          disabled={stopping}
          onClick={() => void stop()}
          title="Stop this generation"
        >
          <Square size={12} fill="currentColor" />
          {stopping ? 'Stopping…' : 'Stop'}
        </button>
      </div>
      <div
        className="generation-activity-progress"
        role="progressbar"
        aria-label="Diffusion steps"
        aria-valuemin={0}
        aria-valuemax={active.total_steps}
        aria-valuenow={active.current_step}
      >
        <span style={{ width: `${stepPercent}%` }} />
      </div>
      <div className="generation-activity-body">
        {initImageUrl && (
          <img
            className="generation-activity-init"
            src={initImageUrl}
            alt="Image the generation was given to work from"
          />
        )}
        <div className="generation-activity-prompt">
          <p>{active.prompt}</p>
          {active.negative_prompt ? <p className="negative">Avoiding: {active.negative_prompt}</p> : null}
          <span className="generation-activity-model">{active.model_id}</span>
        </div>
      </div>
    </section>
  )
}
