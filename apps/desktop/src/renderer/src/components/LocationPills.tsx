import {
  Bot,
  Check,
  ChevronDown,
  Cpu,
  LoaderCircle,
  Monitor,
  RefreshCw,
  Server,
  Settings2
} from 'lucide-react'
import { useCallback, useEffect, useRef, useState } from 'react'
import {
  connectionProfileStatus,
  listConnectionProfiles,
  selectConnectionProfile,
  setAgentExecution,
  type ConnectionProfile
} from '../api'
import {
  agentExecutionChoices,
  computerExecutionChoices,
  connectionStatusAdvice,
  connectionStatusLabel,
  remoteIdentityNote,
  remoteUserLabel,
  statusDotClass,
  type HostIdentity,
  type ProbeState
} from '../connectionLocation'
import {
  computerExecutionMode,
  localComputerAvailable,
  onComputerExecutionChanged,
  setComputerExecutionMode
} from '../computerExecution'
import { inferenceLocationLabel, type ActiveConnectionProfile } from '../connectionProfile'

type Props = {
  profile: ActiveConnectionProfile
  daemonStatus: 'checking' | 'healthy' | 'offline'
  /** Show the inference host selector. Agent/computer-only instances can hide it. */
  inference?: boolean
  /** Secondary connection text for the sidebar host card. */
  detail?: string
  /** Why the selected daemon is unavailable, when the app knows. */
  problem: string | null
  agentMode: boolean
  /** Computer mode is showing; on a remote it gets its own device pill. */
  computerMode?: boolean
  /** This app holds the host's own key; the host does not limit its computer use. */
  owner?: boolean
  /** A response is streaming; moving it mid-turn would discard it. */
  busy: boolean
  /** Unsaved work a switch would throw away, e.g. "the incognito chat". */
  discards?: string | null
  /** Scopes the selected remote granted this device. */
  scopes?: readonly string[]
  /** Who this device is on the selected host. */
  user?: HostIdentity
  onReconnect: () => void
  onManage: () => void
  onError: (message: string | null) => void
}

function errorText(cause: unknown): string {
  return cause instanceof Error ? cause.message : String(cause)
}

function useDismiss(open: boolean, close: () => void): React.RefObject<HTMLDivElement | null> {
  const ref = useRef<HTMLDivElement | null>(null)
  useEffect(() => {
    if (!open) return
    const onPointer = (event: PointerEvent): void => {
      if (ref.current && !ref.current.contains(event.target as Node)) close()
    }
    const onKey = (event: KeyboardEvent): void => {
      if (event.key === 'Escape') close()
    }
    document.addEventListener('pointerdown', onPointer)
    document.addEventListener('keydown', onKey)
    return () => {
      document.removeEventListener('pointerdown', onPointer)
      document.removeEventListener('keydown', onKey)
    }
  }, [open, close])
  return ref
}

/**
 * Topbar pills that say where work happens: which machine serves the model,
 * and, in Agent mode on a remote, which machine runs the agent's tools.
 */
export function LocationPills(props: Props): React.JSX.Element {
  const { profile, daemonStatus, onError } = props
  const [open, setOpen] = useState<'inference' | 'agent' | 'computer' | null>(null)
  const [profiles, setProfiles] = useState<ConnectionProfile[]>([])
  const [probes, setProbes] = useState<Record<string, ProbeState>>({})
  const [switching, setSwitching] = useState<string | null>(null)
  const close = useCallback(() => setOpen(null), [])
  const inferenceRef = useDismiss(open === 'inference', close)
  const agentRef = useDismiss(open === 'agent', close)
  const computerRef = useDismiss(open === 'computer', close)
  const [computerMode, setComputerMode] = useState(() => computerExecutionMode(profile))
  useEffect(() => {
    setComputerMode(computerExecutionMode(profile))
    return onComputerExecutionChanged(() => setComputerMode(computerExecutionMode(profile)))
  }, [profile])

  useEffect(() => {
    if (open !== 'inference') return
    let active = true
    void listConnectionProfiles()
      .then((entries) => {
        if (!active) return
        setProfiles(entries)
        // Probing Local would start its daemon; only remotes are checked.
        const remotes = entries.filter((entry) => entry.kind === 'remote' && entry.id !== profile.id)
        setProbes(Object.fromEntries(remotes.map((entry) => [entry.id, { status: 'checking' }])))
        for (const entry of remotes) {
          void connectionProfileStatus(entry.id)
            .catch((cause): ProbeState => ({ status: 'offline', message: errorText(cause) }))
            .then((state) => {
              if (active) setProbes((current) => ({ ...current, [entry.id]: state }))
            })
        }
      })
      .catch((cause) => onError(errorText(cause)))
    return () => {
      active = false
    }
  }, [open, profile.id, onError])

  async function choose(id: string): Promise<void> {
    if (id === profile.id) {
      close()
      return
    }
    setSwitching(id)
    onError(null)
    try {
      // Main validates the target first, then reloads the window on success.
      await selectConnectionProfile(id)
    } catch (cause) {
      // Nothing changed: say which machine failed and what to do about it.
      const name = profiles.find((entry) => entry.id === id)?.name ?? 'That connection'
      const state = await connectionProfileStatus(id).catch(() => null)
      if (state) setProbes((current) => ({ ...current, [id]: state }))
      onError(
        (state && connectionStatusAdvice(state, name)) ??
          `Could not switch to ${name}: ${errorText(cause)}`
      )
      setSwitching(null)
    }
  }

  async function chooseAgent(mode: 'host' | 'local'): Promise<void> {
    setSwitching(`agent:${mode}`)
    onError(null)
    try {
      await setAgentExecution(mode)
    } catch (cause) {
      onError(errorText(cause))
      setSwitching(null)
    }
  }

  function chooseComputer(mode: 'host' | 'local'): void {
    setComputerExecutionMode(profile, mode)
    close()
  }

  const label = inferenceLocationLabel(profile)
  const remote = profile.kind === 'remote'
  const agentMode = remote && profile.agentOnThisComputer ? 'local' : 'host'
  const choices = agentExecutionChoices(profile, props.scopes, props.user)
  const computerChoices = computerExecutionChoices(
    profile,
    props.user,
    localComputerAvailable(window.brazier.platform),
    props.owner
  )
  const userLabel = remoteUserLabel(profile, props.user)
  const identityNote = remoteIdentityNote(profile, props.user)
  const busyReason = props.busy
    ? 'Stop the response before moving it to another machine.'
    : props.discards
      ? `Switching machines reloads the window and would discard ${props.discards}. Leave it first.`
      : null
  const currentState: ProbeState =
    daemonStatus === 'healthy'
      ? undefined
      : daemonStatus === 'checking'
        ? { status: 'checking' }
        : { status: 'offline', message: props.problem ?? '' }

  return (
    <>
      {props.inference !== false && (
      <div className="location-pill-anchor" ref={inferenceRef}>
        <button
          type="button"
          className={`location-pill${remote ? ' remote' : ''}`}
          aria-haspopup="menu"
          aria-expanded={open === 'inference'}
          title={`Inference runs on ${remote ? `${profile.name} (${profile.hostLabel})` : 'this computer'}${userLabel ? `, where you are ${userLabel}` : ''}`}
          onClick={() => setOpen(open === 'inference' ? null : 'inference')}
        >
          <span className={`status-dot ${daemonStatus}`} />
          {remote ? <Server size={13} /> : <Cpu size={13} />}
          <span className="location-pill-main">
            <span className="location-pill-label">{label}</span>
            {props.detail && <span className="location-pill-detail">{props.detail}</span>}
          </span>
          {userLabel && <span className="location-pill-user">{userLabel}</span>}
          <ChevronDown size={12} />
        </button>
        {open === 'inference' && (
          <div className="location-menu" role="menu" aria-label="Where inference runs">
            <div className="popover-title">Inference runs on</div>
            {(profiles.length > 0 ? profiles : []).map((entry) => {
              const selected = entry.id === profile.id
              const state = selected ? currentState : probes[entry.id]
              const name = entry.kind === 'local' ? 'This computer' : entry.name
              const status = selected
                ? daemonStatus === 'healthy'
                  ? 'Connected'
                  : daemonStatus === 'checking'
                    ? 'Checking…'
                    : (props.problem ?? 'Unreachable')
                : connectionStatusLabel(state)
              const unusable =
                !selected && state !== undefined && state.status !== 'healthy' && state.status !== 'checking'
              return (
                <button
                  key={entry.id}
                  type="button"
                  role="menuitemradio"
                  aria-checked={selected}
                  className={`location-menu-item${selected ? ' selected' : ''}`}
                  disabled={switching != null || (!selected && Boolean(busyReason))}
                  title={
                    (!selected && busyReason) ||
                    (unusable ? (connectionStatusAdvice(state, name) ?? undefined) : undefined) ||
                    undefined
                  }
                  onClick={() => void choose(entry.id)}
                >
                  {entry.kind === 'local' ? (
                    <Cpu size={15} />
                  ) : (
                    <span className={`status-dot ${selected ? daemonStatus : statusDotClass(state)}`} />
                  )}
                  <span className="location-menu-item-text">
                    <strong>{name}</strong>
                    <span>
                      {entry.kind === 'local' ? 'Models on this machine' : entry.hostLabel}
                      {status ? ` · ${status}` : ''}
                    </span>
                  </span>
                  {switching === entry.id ? (
                    <LoaderCircle className="spin" size={14} />
                  ) : selected ? (
                    <Check size={14} />
                  ) : null}
                </button>
              )
            })}
            {profiles.length === 0 && (
              <div className="popover-empty">
                <LoaderCircle className="spin" size={14} /> Loading connections…
              </div>
            )}
            {identityNote && <p className="location-menu-note">{identityNote}</p>}
            {busyReason && <p className="location-menu-note">{busyReason}</p>}
            {daemonStatus === 'offline' && (
              <button
                type="button"
                className="popover-footer-action"
                onClick={() => {
                  close()
                  props.onReconnect()
                }}
              >
                <RefreshCw size={14} /> Reconnect to {label}
              </button>
            )}
            <button
              type="button"
              className="popover-footer-action"
              onClick={() => {
                close()
                props.onManage()
              }}
            >
              <Settings2 size={14} /> Add or manage connections…
            </button>
          </div>
        )}
      </div>
      )}
      {props.agentMode && remote && (
        <div className="location-pill-anchor" ref={agentRef}>
          <button
            type="button"
            className="location-pill agent"
            aria-haspopup="menu"
            aria-expanded={open === 'agent'}
            title={
              agentMode === 'local'
                ? `Agent tools run on this computer; ${profile.name} serves the model`
                : `Agent tools run on ${profile.name}`
            }
            onClick={() => setOpen(open === 'agent' ? null : 'agent')}
          >
            <Bot size={13} />
            <span className="location-pill-label">
              Agent: {agentMode === 'local' ? 'This computer' : profile.name}
            </span>
            <ChevronDown size={12} />
          </button>
          {open === 'agent' && (
            <div className="location-menu align-end" role="menu" aria-label="Where the agent runs">
              <div className="popover-title">Agent runs on</div>
              {choices.map((choice) => {
                const selected = choice.mode === agentMode
                const reason = selected ? null : (choice.disabledReason ?? busyReason)
                return (
                  <button
                    key={choice.mode}
                    type="button"
                    role="menuitemradio"
                    aria-checked={selected}
                    className={`location-menu-item${selected ? ' selected' : ''}`}
                    disabled={switching != null || Boolean(reason)}
                    title={reason ?? undefined}
                    onClick={() => (selected ? close() : void chooseAgent(choice.mode))}
                  >
                    {choice.mode === 'local' ? <Cpu size={15} /> : <Server size={15} />}
                    <span className="location-menu-item-text">
                      <strong>{choice.label}</strong>
                      <span>{choice.disabledReason ?? choice.detail}</span>
                    </span>
                    {switching === `agent:${choice.mode}` ? (
                      <LoaderCircle className="spin" size={14} />
                    ) : selected ? (
                      <Check size={14} />
                    ) : null}
                  </button>
                )
              })}
              <p className="location-menu-note">
                Agent sessions stay on the machine that ran them. Switching starts from that
                machine's own session list.
              </p>
            </div>
          )}
        </div>
      )}
      {props.computerMode && remote && (
        <div className="location-pill-anchor" ref={computerRef}>
          <button
            type="button"
            className="location-pill agent"
            aria-haspopup="menu"
            aria-expanded={open === 'computer'}
            title={
              computerMode === 'local'
                ? `Computer use controls this computer; ${profile.name} serves the model`
                : `Computer use controls ${profile.name}`
            }
            onClick={() => setOpen(open === 'computer' ? null : 'computer')}
          >
            <Monitor size={13} />
            <span className="location-pill-label">
              Computer: {computerMode === 'local' ? 'This computer' : profile.name}
            </span>
            <ChevronDown size={12} />
          </button>
          {open === 'computer' && (
            <div className="location-menu align-end" role="menu" aria-label="Which computer is controlled">
              <div className="popover-title">Computer use controls</div>
              {computerChoices.map((choice) => {
                const selected = choice.mode === computerMode
                const reason = selected ? null : (choice.disabledReason ?? busyReason)
                return (
                  <button
                    key={choice.mode}
                    type="button"
                    role="menuitemradio"
                    aria-checked={selected}
                    className={`location-menu-item${selected ? ' selected' : ''}`}
                    disabled={switching != null || Boolean(reason)}
                    title={reason ?? undefined}
                    onClick={() => (selected ? close() : chooseComputer(choice.mode))}
                  >
                    {choice.mode === 'local' ? <Cpu size={15} /> : <Server size={15} />}
                    <span className="location-menu-item-text">
                      <strong>{choice.label}</strong>
                      <span>{choice.disabledReason ?? choice.detail}</span>
                    </span>
                    {switching === `computer:${choice.mode}` ? (
                      <LoaderCircle className="spin" size={14} />
                    ) : selected ? (
                      <Check size={14} />
                    ) : null}
                  </button>
                )
              })}
              <p className="location-menu-note">
                Computer sessions stay on the machine that ran them.
              </p>
            </div>
          )}
        </div>
      )}
    </>
  )
}
