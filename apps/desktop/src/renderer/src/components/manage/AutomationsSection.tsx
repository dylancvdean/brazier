import { useCallback, useEffect, useMemo, useState } from 'react'
import {
  Bot,
  Brain,
  Check,
  Clock,
  LoaderCircle,
  Pause,
  Play,
  Plus,
  RefreshCw,
  RotateCcw,
  Shield,
  Square,
  Trash2
} from 'lucide-react'
import {
  saveMemoryPreference,
  type LocalModel,
  type MemoryPreference
} from '../../api'
import {
  approveDaemonDream,
  cancelAutomationActivity,
  createPersistentAgent,
  createPersistentGoal,
  createScheduledJob,
  declineDaemonDream,
  deletePersistentGoal,
  deleteScheduledJob,
  fetchAutomationsOverview,
  pauseAutomations,
  resumeAutomations,
  revertDreamRun,
  runDaemonDream,
  runPersistentGoal,
  runScheduledJob,
  saveAgentAccessDefaults,
  steerPersistentGoal,
  stopAllAutomations,
  transitionPersistentAgent,
  updateAutomationSettings,
  updatePersistentAgent,
  updatePersistentGoal,
  updateScheduledJob,
  updateUserAgentAccess,
  type AutomationsOverview,
  type PersistentAgent
} from '../../automationsApi'
import { errorText } from '../../errorText'
import { DEFAULT_DREAM_PROMPT, type DreamingMode } from '../../memory'
import { isChatModel, modelDisplayName } from '../../model-utils'

type Tab = 'zot' | 'dreaming' | 'schedules' | 'limits'

type Props = {
  models: LocalModel[]
  onError: (message: string | null) => void
  onMemoryPreferenceSaved?: (preference: MemoryPreference) => void
  onOpenChatSettings?: () => void
}

const DEFAULT_CADENCE_MINUTES = 720
const CADENCE_SLOTS = [
  240, 360, 480, 600, 720,
  960, 1200, 1440,
  2880, 4320, 5760, 7200, 8640, 10080,
  20160, 30240, 40320
]

function formatLocalTimestamp(input: number | string): string {
  const date =
    typeof input === 'number'
      ? new Date(input)
      : new Date(input.includes('T') ? input : `${input.replace(' ', 'T')}Z`)
  if (Number.isNaN(date.getTime())) {
    return typeof input === 'string' ? input.slice(0, 16) : ''
  }
  return date.toLocaleString(undefined, {
    month: 'short',
    day: 'numeric',
    hour: 'numeric',
    minute: '2-digit'
  })
}

function formatCadence(minutes: number): string {
  if (minutes >= 10080 && minutes % 10080 === 0) {
    const weeks = minutes / 10080
    return weeks === 1 ? '1 week' : `${weeks} weeks`
  }
  if (minutes >= 1440 && minutes % 1440 === 0) {
    const days = minutes / 1440
    return days === 1 ? '1 day' : `${days} days`
  }
  if (minutes >= 60 && minutes % 60 === 0) {
    const hours = minutes / 60
    return hours === 1 ? '1 hour' : `${hours} hours`
  }
  return `${minutes} min`
}

export function AutomationsSection(props: Props): React.JSX.Element {
  const [tab, setTab] = useState<Tab>('zot')
  const [overview, setOverview] = useState<AutomationsOverview | null>(null)
  const [loading, setLoading] = useState(true)
  const [busy, setBusy] = useState<string | null>(null)
  const [notice, setNotice] = useState<string | null>(null)

  // New named agent form
  const [agentName, setAgentName] = useState('')
  const [agentRole, setAgentRole] = useState('')
  const [agentInstructions, setAgentInstructions] = useState('')
  const [agentModel, setAgentModel] = useState('')
  const [agentSharedMemory, setAgentSharedMemory] = useState(true)

  // New goal form per agent
  const [goalAgentId, setGoalAgentId] = useState<string | null>(null)
  const [goalTitle, setGoalTitle] = useState('')
  const [goalInstructions, setGoalInstructions] = useState('')
  const [goalCriteria, setGoalCriteria] = useState('')
  const [goalCadence, setGoalCadence] = useState(DEFAULT_CADENCE_MINUTES)

  // Steering inline input
  const [steeringId, setSteeringId] = useState<string | null>(null)
  const [steeringNote, setSteeringNote] = useState('')

  // Dream prompt editor
  const [dreamPromptDraft, setDreamPromptDraft] = useState(DEFAULT_DREAM_PROMPT)
  const [notifyWebhookDraft, setNotifyWebhookDraft] = useState('')

  // New scheduled job form
  const [jobName, setJobName] = useState('')
  const [jobPrompt, setJobPrompt] = useState('')
  const [jobScheduleKind, setJobScheduleKind] = useState<'daily' | 'interval'>('daily')
  const [jobHour, setJobHour] = useState(9)
  const [jobMinute, setJobMinute] = useState(0)
  const [jobInterval, setJobInterval] = useState(DEFAULT_CADENCE_MINUTES)
  const [jobAgentId, setJobAgentId] = useState('')

  const chatModels = useMemo(
    () => props.models.filter((model) => isChatModel(model)),
    [props.models]
  )
  const localChatModels = useMemo(
    () => chatModels.filter((model) => model.engine !== 'remote' && !model.id.startsWith('remote:')),
    [chatModels]
  )

  const reload = useCallback(async (): Promise<void> => {
    try {
      const data = await fetchAutomationsOverview()
      setOverview(data)
      const defaultPrompt = data.default_dream_prompt?.trim() || DEFAULT_DREAM_PROMPT
      setDreamPromptDraft(data.memory_preference.dream_prompt?.trim() || defaultPrompt)
      setNotifyWebhookDraft(data.settings.notify_webhook_url ?? '')
      props.onMemoryPreferenceSaved?.(data.memory_preference)
    } catch (cause) {
      props.onError(errorText(cause))
    } finally {
      setLoading(false)
    }
  }, [props])

  useEffect(() => {
    void reload()
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [])

  async function mutate(label: string, action: () => Promise<void>): Promise<void> {
    setBusy(label)
    setNotice(null)
    props.onError(null)
    try {
      await action()
      await reload()
    } catch (cause) {
      props.onError(errorText(cause))
    } finally {
      setBusy(null)
    }
  }

  if (loading && !overview) {
    return (
      <section>
        <div className="manage-placeholder">
          <LoaderCircle className="spin" size={16} />
          Loading automations…
        </div>
      </section>
    )
  }

  if (!overview) {
    return (
      <section>
        <header className="manage-heading">
          <h2>Automations</h2>
          <p>Could not load automations from this host.</p>
        </header>
        <button className="secondary-action" onClick={() => void reload()}>
          <RefreshCw size={14} /> Retry
        </button>
      </section>
    )
  }

  const { settings, access, memory_preference: memPref } = overview
  const defaultDreamPrompt = overview.default_dream_prompt?.trim() || DEFAULT_DREAM_PROMPT
  const stopped = Boolean(settings.stopped_at)
  const statusLabel = stopped
    ? 'Stopped'
    : !settings.enabled
      ? 'Off'
      : settings.paused
        ? 'Paused'
        : 'Active'

  const activeAgents = overview.agents.filter((a) => a.status !== 'retired')
  const retiredAgents = overview.agents.filter((a) => a.status === 'retired')

  async function saveMemPref(patch: Partial<MemoryPreference>): Promise<void> {
    await mutate('dream-pref', async () => {
      const saved = await saveMemoryPreference({ ...memPref, ...patch })
      props.onMemoryPreferenceSaved?.(saved)
    })
  }

  return (
    <section>
      <header className="manage-heading">
        <h2>Automations</h2>
        <p>
          Automated inference on <strong>{overview.host_name}</strong>: Zot persistent agents,
          daemon dreaming, and scheduled tasks.
        </p>
      </header>

      <div className="settings-group">
        <div className="runtime-actions" style={{ justifyContent: 'space-between', flexWrap: 'wrap', gap: 10 }}>
          <div style={{ display: 'flex', alignItems: 'center', gap: 10 }}>
            <span className="installed-badge">{statusLabel}</span>
            <span className="model-help" style={{ margin: 0 }}>
              {overview.usage_today.runs_today}/{settings.max_daily_runs} runs today
              {overview.usage_today.tokens_today > 0
                ? ` · ${overview.usage_today.tokens_today.toLocaleString()} tokens`
                : ''}
            </span>
          </div>
          <div style={{ display: 'flex', gap: 8 }}>
            {settings.enabled && !stopped ? (
              <>
                {settings.paused ? (
                  <button
                    className="primary-action"
                    disabled={busy !== null}
                    onClick={() => void mutate('resume', async () => { await resumeAutomations() })}
                  >
                    <Play size={14} /> Resume
                  </button>
                ) : (
                  <button
                    className="secondary-action"
                    disabled={busy !== null}
                    onClick={() => void mutate('pause', async () => { await pauseAutomations() })}
                  >
                    <Pause size={14} /> Pause
                  </button>
                )}
                <button
                  className="secondary-action danger-action"
                  disabled={busy !== null}
                  onClick={() => {
                    if (
                      window.confirm(
                        `Stop all background work on ${overview.host_name}? Active runs will be cancelled and scheduled execution will stay off until re-enabled.`
                      )
                    ) {
                      void mutate('stop', async () => {
                        await stopAllAutomations()
                        setNotice('Stopped all background work.')
                      })
                    }
                  }}
                >
                  <Square size={14} /> Stop all background work
                </button>
              </>
            ) : (
              <button
                className="primary-action"
                disabled={busy !== null}
                onClick={() =>
                  void mutate('enable', async () => {
                    await updateAutomationSettings({
                      enabled: true,
                      paused: false,
                      onboarding_completed: true,
                      timezone: Intl.DateTimeFormat().resolvedOptions().timeZone || 'UTC',
                      utc_offset_minutes: -new Date().getTimezoneOffset()
                    })
                  })
                }
              >
                <Play size={14} /> Enable on {overview.host_name}
              </button>
            )}
          </div>
        </div>

        <div className="runtime-actions" style={{ marginTop: 12, gap: 6 }}>
          {(
            [
              ['zot', 'Zot', <Bot key="z" size={14} />],
              ['dreaming', 'Dreaming', <Brain key="d" size={14} />],
              ['schedules', 'Schedules', <Clock key="s" size={14} />],
              ['limits', 'Limits & Activity', <Shield key="l" size={14} />]
            ] as Array<[Tab, string, React.JSX.Element]>
          ).map(([id, label, icon]) => (
            <button
              key={id}
              type="button"
              className={tab === id ? 'primary-action' : 'secondary-action'}
              onClick={() => setTab(id)}
            >
              {icon} {label}
            </button>
          ))}
        </div>
        {notice && <p className="model-help" style={{ marginTop: 8 }}>{notice}</p>}
      </div>

      {tab === 'zot' && (
        <>
          <div className="settings-group">
            <div className="section-label">Zot — Persistent Agent</div>
            {!access.persistent_agent_allowed ? (
              <p className="settings-warning">
                {access.reason ?? 'An administrator has not enabled Zot for this account.'}
              </p>
            ) : (
              <>
                <label className="settings-toggle">
                  <input
                    type="checkbox"
                    checked={settings.persistent_agent_enabled}
                    disabled={busy !== null}
                    onChange={(event) =>
                      void mutate('zot-toggle', async () => {
                        await updateAutomationSettings({
                          persistent_agent_enabled: event.target.checked,
                          onboarding_completed: true
                        })
                      })
                    }
                  />
                  <span>
                    Enable Zot on {overview.host_name}
                    <small>
                      Follows ongoing responsibilities on this host and stays quiet when nothing has
                      changed.
                    </small>
                  </span>
                </label>
                {access.additional_agents_allowed && (
                  <p className="model-help">
                    Additional named agents: {access.active_additional_agents} of{' '}
                    {access.max_additional_agents} slots used.
                  </p>
                )}
                <div className="settings-grid" style={{ marginTop: 10 }}>
                  <label className="span-2">
                    <span>Notification webhook URL (optional)</span>
                    <div style={{ display: 'flex', gap: 6 }}>
                      <input
                        type="url"
                        style={{ flex: 1 }}
                        value={notifyWebhookDraft}
                        placeholder="https://ntfy.sh/my-brazier-zot"
                        disabled={busy !== null}
                        onChange={(e) => setNotifyWebhookDraft(e.target.value)}
                      />
                      <button
                        type="button"
                        className="secondary-action"
                        disabled={
                          busy !== null ||
                          notifyWebhookDraft.trim() === (settings.notify_webhook_url ?? '')
                        }
                        onClick={() =>
                          void mutate('notify-webhook', async () => {
                            const trimmed = notifyWebhookDraft.trim()
                            await updateAutomationSettings({
                              notify_webhook_url: trimmed || null
                            })
                            setNotice(
                              trimmed
                                ? 'Saved notification webhook URL.'
                                : 'Cleared notification webhook URL.'
                            )
                          })
                        }
                      >
                        <Check size={13} /> Save
                      </button>
                    </div>
                    <small className="model-help">
                      Push notifications for unattended Zot runs via ntfy, Pushover, or a webhook.
                    </small>
                  </label>
                </div>
              </>
            )}
          </div>

          {activeAgents.map((agent: PersistentAgent) => {
            const goals = overview.goals.filter((g) => g.agent_id === agent.id)
            return (
              <div className="settings-group" key={agent.id}>
                <div className="runtime-actions" style={{ justifyContent: 'space-between' }}>
                  <div>
                    <strong>{agent.name}</strong>{' '}
                    {agent.is_primary && <span className="installed-badge">Primary</span>}{' '}
                    {agent.status === 'paused' && <span className="installed-badge">Paused</span>}
                    {agent.role_description && (
                      <p className="model-help" style={{ margin: '4px 0 0' }}>
                        {agent.role_description}
                      </p>
                    )}
                  </div>
                  <div style={{ display: 'flex', gap: 6 }}>
                    <button
                      className="secondary-action"
                      onClick={() =>
                        setGoalAgentId(goalAgentId === agent.id ? null : agent.id)
                      }
                    >
                      <Plus size={13} /> Add goal
                    </button>
                    {agent.status === 'active' ? (
                      <button
                        className="secondary-action"
                        disabled={busy !== null}
                        onClick={() =>
                          void mutate(`pause-${agent.id}`, async () => {
                            await transitionPersistentAgent(agent.id, 'pause')
                          })
                        }
                      >
                        Pause
                      </button>
                    ) : (
                      <button
                        className="secondary-action"
                        disabled={busy !== null}
                        onClick={() =>
                          void mutate(`resume-${agent.id}`, async () => {
                            await transitionPersistentAgent(agent.id, 'resume')
                          })
                        }
                      >
                        Resume
                      </button>
                    )}
                    <button
                      className="secondary-action danger-action"
                      disabled={busy !== null}
                      onClick={() =>
                        void mutate(`retire-${agent.id}`, async () => {
                          await transitionPersistentAgent(agent.id, 'retire')
                        })
                      }
                    >
                      Retire
                    </button>
                  </div>
                </div>

                <label className="settings-toggle" style={{ marginTop: 8 }}>
                  <input
                    type="checkbox"
                    checked={agent.use_shared_memory}
                    disabled={busy !== null}
                    onChange={(event) =>
                      void mutate(`mem-${agent.id}`, async () => {
                        await updatePersistentAgent(agent.id, {
                          use_shared_memory: event.target.checked
                        })
                      })
                    }
                  />
                  <span>
                    Allow access to shared chat memory
                    <small>Agent-specific activity always stays scoped to this agent.</small>
                  </span>
                </label>

                {goalAgentId === agent.id && (
                  <div className="settings-grid" style={{ marginTop: 10 }}>
                    <label>
                      <span>Goal title</span>
                      <input
                        value={goalTitle}
                        placeholder="Track local LLM releases"
                        onChange={(e) => setGoalTitle(e.target.value)}
                      />
                    </label>
                    <label>
                      <span>Review cadence</span>
                      <select
                        value={goalCadence}
                        onChange={(e) =>
                          setGoalCadence(Number(e.target.value) || DEFAULT_CADENCE_MINUTES)
                        }
                      >
                        {CADENCE_SLOTS.map((mins) => (
                          <option key={mins} value={mins}>
                            Every {formatCadence(mins)}
                          </option>
                        ))}
                      </select>
                    </label>
                    <label className="span-2">
                      <span>Instructions</span>
                      <textarea
                        rows={2}
                        value={goalInstructions}
                        onChange={(e) => setGoalInstructions(e.target.value)}
                      />
                    </label>
                    <label className="span-2">
                      <span>Success criteria (optional)</span>
                      <input
                        value={goalCriteria}
                        onChange={(e) => setGoalCriteria(e.target.value)}
                      />
                    </label>
                    <div className="runtime-actions">
                      <button
                        className="primary-action"
                        disabled={!goalTitle.trim() || busy !== null}
                        onClick={() =>
                          void mutate('new-goal', async () => {
                            await createPersistentGoal(agent.id, {
                              title: goalTitle.trim(),
                              instructions: goalInstructions.trim(),
                              success_criteria: goalCriteria.trim(),
                              cadence_minutes: goalCadence
                            })
                            setGoalTitle('')
                            setGoalInstructions('')
                            setGoalCriteria('')
                            setGoalAgentId(null)
                          })
                        }
                      >
                        Create goal
                      </button>
                    </div>
                  </div>
                )}

                {goals.length === 0 ? (
                  <p className="model-help">No responsibilities assigned yet.</p>
                ) : (
                  <div style={{ display: 'flex', flexDirection: 'column', gap: 8, marginTop: 10 }}>
                    {goals.map((goal) => (
                      <div key={goal.id} className="memory-row" style={{ flexDirection: 'column', alignItems: 'stretch', gap: 6 }}>
                        <div className="runtime-actions" style={{ justifyContent: 'space-between' }}>
                          <div>
                            <strong>{goal.title}</strong>{' '}
                            <span className="installed-badge">{goal.status}</span>{' '}
                            <small className="model-help">Every {formatCadence(goal.cadence_minutes)}</small>
                          </div>
                          <div style={{ display: 'flex', gap: 6 }}>
                            <button
                              className="chip-button subtle"
                              onClick={() => {
                                setSteeringId(steeringId === goal.id ? null : goal.id)
                                setSteeringNote(goal.steering_note ?? '')
                              }}
                            >
                              Steer
                            </button>
                            <button
                              className="chip-button"
                              disabled={busy !== null}
                              onClick={() =>
                                void mutate(`run-goal-${goal.id}`, async () => {
                                  const res = await runPersistentGoal(goal.id)
                                  setNotice(res.summary)
                                })
                              }
                            >
                              Run now
                            </button>
                            <button
                              className="chip-button subtle"
                              disabled={busy !== null}
                              onClick={() =>
                                void mutate(`toggle-goal-${goal.id}`, async () => {
                                  await updatePersistentGoal(goal.id, {
                                    status: goal.status === 'paused' ? 'active' : 'paused'
                                  })
                                })
                              }
                            >
                              {goal.status === 'paused' ? 'Resume' : 'Pause'}
                            </button>
                            <button
                              className="chip-button subtle danger-hover"
                              disabled={busy !== null}
                              onClick={() =>
                                void mutate(`del-goal-${goal.id}`, async () => {
                                  await deletePersistentGoal(goal.id)
                                })
                              }
                            >
                              <Trash2 size={13} />
                            </button>
                          </div>
                        </div>
                        {goal.progress_summary && (
                          <p className="model-help" style={{ margin: 0 }}>{goal.progress_summary}</p>
                        )}
                        {goal.steering_note && (
                          <p className="model-help" style={{ margin: 0 }}>
                            Steering queued: {goal.steering_note}
                          </p>
                        )}
                        {steeringId === goal.id && (
                          <div style={{ display: 'flex', gap: 6 }}>
                            <input
                              style={{ flex: 1 }}
                              placeholder="Steer next review…"
                              value={steeringNote}
                              onChange={(e) => setSteeringNote(e.target.value)}
                            />
                            <button
                              className="primary-action"
                              disabled={!steeringNote.trim() || busy !== null}
                              onClick={() =>
                                void mutate(`steer-${goal.id}`, async () => {
                                  await steerPersistentGoal(goal.id, steeringNote.trim())
                                  setSteeringId(null)
                                  setSteeringNote('')
                                  setNotice(`Saved steering for ${goal.title}.`)
                                })
                              }
                            >
                              Save
                            </button>
                          </div>
                        )}
                      </div>
                    ))}
                  </div>
                )}
              </div>
            )
          })}

          {access.additional_agents_allowed && access.available_additional_slots > 0 && (
            <div className="settings-group">
              <div className="section-label">Create named agent</div>
              <div className="settings-grid">
                <label>
                  <span>Name</span>
                  <input
                    value={agentName}
                    placeholder="Research Watch"
                    onChange={(e) => setAgentName(e.target.value)}
                  />
                </label>
                <label>
                  <span>Model</span>
                  <select value={agentModel} onChange={(e) => setAgentModel(e.target.value)}>
                    <option value="">Default chat model</option>
                    {chatModels.map((m) => (
                      <option key={m.id} value={m.id}>
                        {modelDisplayName(m.id, m).title}
                      </option>
                    ))}
                  </select>
                </label>
                <label className="span-2">
                  <span>Role</span>
                  <input
                    value={agentRole}
                    placeholder="Tracks ongoing work for a specific project"
                    onChange={(e) => setAgentRole(e.target.value)}
                  />
                </label>
                <label className="span-2">
                  <span>Instructions</span>
                  <textarea
                    rows={2}
                    value={agentInstructions}
                    onChange={(e) => setAgentInstructions(e.target.value)}
                  />
                </label>
              </div>
              <label className="settings-toggle" style={{ marginTop: 8 }}>
                <input
                  type="checkbox"
                  checked={agentSharedMemory}
                  onChange={(e) => setAgentSharedMemory(e.target.checked)}
                />
                <span>Allow access to shared chat memory</span>
              </label>
              <div className="runtime-actions" style={{ marginTop: 10 }}>
                <button
                  className="primary-action"
                  disabled={!agentName.trim() || busy !== null}
                  onClick={() =>
                    void mutate('new-agent', async () => {
                      await createPersistentAgent({
                        name: agentName.trim(),
                        is_primary: false,
                        role_description: agentRole.trim(),
                        instructions: agentInstructions.trim(),
                        model: agentModel || null,
                        use_shared_memory: agentSharedMemory
                      })
                      setAgentName('')
                      setAgentRole('')
                      setAgentInstructions('')
                      setAgentModel('')
                    })
                  }
                >
                  <Plus size={14} /> Create agent
                </button>
              </div>
            </div>
          )}

          {retiredAgents.length > 0 && (
            <div className="settings-group">
              <div className="section-label">Retired agents</div>
              {retiredAgents.map((agent) => (
                <div key={agent.id} className="runtime-actions" style={{ justifyContent: 'space-between' }}>
                  <span>{agent.name} (history preserved)</span>
                  <button
                    className="secondary-action"
                    disabled={
                      busy !== null ||
                      (!agent.is_primary && (access.available_additional_slots <= 0 || access.over_quota))
                    }
                    onClick={() =>
                      void mutate(`restore-${agent.id}`, async () => {
                        await transitionPersistentAgent(agent.id, 'restore')
                      })
                    }
                  >
                    Restore
                  </button>
                </div>
              ))}
            </div>
          )}
        </>
      )}

      {tab === 'dreaming' && (
        <>
          <div className="settings-group">
            <div className="section-label">Daemon Dreaming</div>
            {!memPref.enabled && (
              <p className="settings-warning">
                Chat memory is turned off.{' '}
                {props.onOpenChatSettings && (
                  <button className="chip-button subtle" onClick={props.onOpenChatSettings}>
                    Open Chat settings
                  </button>
                )}
              </p>
            )}
            {overview.pending_dream && (
              <div className="server-key-reveal" style={{ marginBottom: 12 }}>
                <div className="server-key-reveal-head">
                  <strong>Dreaming pass awaiting your approval</strong>
                  <span>
                    {overview.pending_dream.reason} ({overview.pending_dream.source_count} recent
                    conversations)
                  </span>
                </div>
                <div className="runtime-actions">
                  <button
                    className="primary-action"
                    disabled={busy !== null}
                    onClick={() =>
                      void mutate('approve-dream', async () => {
                        const run = await approveDaemonDream()
                        setNotice(
                          `Dreaming applied: ${run.created_count} added, ${run.updated_count} updated, ${run.deleted_count} removed.`
                        )
                      })
                    }
                  >
                    Approve &amp; dream
                  </button>
                  <button
                    className="secondary-action"
                    disabled={busy !== null}
                    onClick={() => void mutate('decline-dream', async () => { await declineDaemonDream() })}
                  >
                    Not now
                  </button>
                </div>
              </div>
            )}
            <div className="toggle-list">
              {(
                [
                  ['off', 'Off', 'Never run dreaming.'],
                  ['auto', 'Auto', 'Run silently on the host when due.'],
                  ['ask', 'Ask', 'Create a durable approval request before consolidating.']
                ] as Array<[DreamingMode, string, string]>
              ).map(([mode, label, detail]) => (
                <label key={mode}>
                  <div>
                    <strong>{label}</strong>
                    <span>{detail}</span>
                  </div>
                  <input
                    type="radio"
                    name="auto-dreaming-mode"
                    checked={memPref.dreaming === mode}
                    disabled={busy !== null}
                    onChange={() => void saveMemPref({ dreaming: mode })}
                  />
                </label>
              ))}
            </div>
            <div className="settings-grid" style={{ marginTop: 10 }}>
              <label>
                <span>Dream every (days)</span>
                <input
                  type="number"
                  min={1}
                  max={365}
                  value={memPref.dream_interval_days}
                  disabled={busy !== null}
                  onChange={(e) =>
                    void saveMemPref({
                      dream_interval_days: Math.max(1, Number(e.target.value) || 7)
                    })
                  }
                />
              </label>
              <label>
                <span>Dreaming model</span>
                <select
                  value={settings.dream_model ?? ''}
                  disabled={busy !== null}
                  onChange={(e) =>
                    void mutate('dream-model', async () => {
                      await updateAutomationSettings({
                        dream_model: e.target.value || null
                      })
                    })
                  }
                >
                  <option value="">Default chat model</option>
                  {chatModels.map((m) => (
                    <option key={m.id} value={m.id}>
                      {modelDisplayName(m.id, m).title}
                    </option>
                  ))}
                </select>
              </label>
            </div>

            <details className="dream-prompt-editor" style={{ marginTop: 10 }}>
              <summary>Dreaming prompt</summary>
              <textarea
                className="dream-prompt-textarea"
                rows={8}
                value={dreamPromptDraft}
                disabled={busy !== null}
                onChange={(e) => setDreamPromptDraft(e.target.value)}
              />
              <div className="dream-prompt-actions">
                <button
                  type="button"
                  className="secondary-action"
                  disabled={busy !== null}
                  onClick={() => {
                    setDreamPromptDraft(defaultDreamPrompt)
                    void saveMemPref({ dream_prompt: null })
                  }}
                >
                  Reset to default
                </button>
                <button
                  type="button"
                  className="primary-action"
                  disabled={busy !== null}
                  onClick={() => {
                    const trimmed = dreamPromptDraft.trim()
                    void saveMemPref({
                      dream_prompt: trimmed === '' || trimmed === defaultDreamPrompt ? null : trimmed
                    })
                  }}
                >
                  <Check size={13} /> Save prompt
                </button>
              </div>
            </details>

            <div className="runtime-actions" style={{ marginTop: 12 }}>
              <button
                className="primary-action"
                disabled={!memPref.enabled || busy !== null}
                onClick={() =>
                  void mutate('run-dream', async () => {
                    const run = await runDaemonDream()
                    const changed = run.created_count + run.updated_count + run.deleted_count
                    setNotice(
                      changed === 0
                        ? 'Dreaming found nothing to change.'
                        : `Dreaming applied: ${run.created_count} added, ${run.updated_count} updated, ${run.deleted_count} removed.`
                    )
                  })
                }
              >
                {busy === 'run-dream' ? <LoaderCircle className="spin" size={14} /> : <Brain size={14} />}
                Run dreaming now
              </button>
            </div>
          </div>

          <div className="settings-group">
            <div className="section-label">Memory change history</div>
            {overview.dream_history.length === 0 ? (
              <p className="model-help">No daemon dreaming passes recorded yet.</p>
            ) : (
              <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
                {overview.dream_history.map((run) => (
                  <div key={run.id} className="memory-row" style={{ flexDirection: 'column', alignItems: 'stretch', gap: 4 }}>
                    <div className="runtime-actions" style={{ justifyContent: 'space-between' }}>
                      <span>
                        <strong>
                          {run.status === 'reverted'
                            ? 'Reverted'
                            : run.created_count + run.updated_count + run.deleted_count === 0
                              ? 'No changes'
                              : `${run.created_count} added, ${run.updated_count} updated, ${run.deleted_count} removed`}
                        </strong>{' '}
                        <small className="model-help">
                          {run.model ?? ''} · {formatLocalTimestamp(run.created_at)}
                        </small>
                      </span>
                      {run.status === 'applied' &&
                        run.created_count + run.updated_count + run.deleted_count > 0 && (
                          <button
                            className="chip-button subtle"
                            disabled={busy !== null}
                            onClick={() =>
                              void mutate(`revert-${run.id}`, async () => {
                                await revertDreamRun(run.id)
                                setNotice('Reverted dreaming pass.')
                              })
                            }
                          >
                            <RotateCcw size={12} /> Revert
                          </button>
                        )}
                    </div>
                    {run.changes.map((c, idx) => (
                      <small key={idx} className="model-help" style={{ margin: 0 }}>
                        [{c.action}] {c.before_text ? `${c.before_text} → ` : ''}
                        {c.after_text ?? '(removed)'}
                      </small>
                    ))}
                  </div>
                ))}
              </div>
            )}
          </div>
        </>
      )}

      {tab === 'schedules' && (
        <>
          <div className="settings-group">
            <div className="section-label">Scheduled tasks</div>
            {overview.jobs.length === 0 ? (
              <p className="model-help">No scheduled tasks yet.</p>
            ) : (
              <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
                {overview.jobs.map((job) => (
                  <div key={job.id} className="memory-row" style={{ flexDirection: 'column', alignItems: 'stretch', gap: 4 }}>
                    <div className="runtime-actions" style={{ justifyContent: 'space-between' }}>
                      <label style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
                        <input
                          type="checkbox"
                          checked={job.enabled}
                          disabled={busy !== null}
                          onChange={(e) =>
                            void mutate(`job-en-${job.id}`, async () => {
                              await updateScheduledJob(job.id, { enabled: e.target.checked })
                            })
                          }
                        />
                        <strong>{job.name}</strong>
                        <small className="model-help">
                          {job.schedule_kind === 'daily'
                            ? `Daily at ${String(job.daily_hour ?? 9).padStart(2, '0')}:${String(job.daily_minute ?? 0).padStart(2, '0')}`
                            : job.schedule_kind === 'interval'
                              ? `Every ${formatCadence(job.interval_minutes ?? 60)}`
                              : 'One-time'}
                        </small>
                      </label>
                      <div style={{ display: 'flex', gap: 6 }}>
                        <button
                          className="chip-button"
                          disabled={busy !== null}
                          onClick={() =>
                            void mutate(`job-run-${job.id}`, async () => {
                              const res = await runScheduledJob(job.id)
                              setNotice(res.summary)
                            })
                          }
                        >
                          Run now
                        </button>
                        <button
                          className="chip-button subtle danger-hover"
                          disabled={busy !== null}
                          onClick={() =>
                            void mutate(`job-del-${job.id}`, async () => {
                              await deleteScheduledJob(job.id)
                            })
                          }
                        >
                          <Trash2 size={13} />
                        </button>
                      </div>
                    </div>
                    {job.defer_reason && (
                      <p className="settings-warning" style={{ margin: 0 }}>
                        Deferred: {job.defer_reason}
                      </p>
                    )}
                    {job.last_result && (
                      <p className="model-help" style={{ margin: 0 }}>
                        Last result: {job.last_result}
                      </p>
                    )}
                  </div>
                ))}
              </div>
            )}
          </div>

          <div className="settings-group">
            <div className="section-label">New scheduled task</div>
            <div className="settings-grid">
              <label>
                <span>Name</span>
                <input
                  value={jobName}
                  placeholder="Morning briefing"
                  onChange={(e) => setJobName(e.target.value)}
                />
              </label>
              <label>
                <span>Schedule</span>
                <select
                  value={jobScheduleKind}
                  onChange={(e) => setJobScheduleKind(e.target.value as 'daily' | 'interval')}
                >
                  <option value="daily">Daily</option>
                  <option value="interval">Every N minutes</option>
                </select>
              </label>
              {jobScheduleKind === 'daily' ? (
                <>
                  <label>
                    <span>Hour (0–23)</span>
                    <input
                      type="number"
                      min={0}
                      max={23}
                      value={jobHour}
                      onChange={(e) => setJobHour(Math.max(0, Math.min(23, Number(e.target.value) || 0)))}
                    />
                  </label>
                  <label>
                    <span>Minute (0–59)</span>
                    <input
                      type="number"
                      min={0}
                      max={59}
                      value={jobMinute}
                      onChange={(e) => setJobMinute(Math.max(0, Math.min(59, Number(e.target.value) || 0)))}
                    />
                  </label>
                </>
              ) : (
                <label>
                  <span>Interval</span>
                  <select
                    value={jobInterval}
                    onChange={(e) =>
                      setJobInterval(Number(e.target.value) || DEFAULT_CADENCE_MINUTES)
                    }
                  >
                    {CADENCE_SLOTS.map((mins) => (
                      <option key={mins} value={mins}>
                        Every {formatCadence(mins)}
                      </option>
                    ))}
                  </select>
                </label>
              )}
              {activeAgents.length > 0 && (
                <label>
                  <span>Run as agent</span>
                  <select value={jobAgentId} onChange={(e) => setJobAgentId(e.target.value)}>
                    <option value="">None (standalone)</option>
                    {activeAgents.map((a) => (
                      <option key={a.id} value={a.id}>
                        {a.name}
                      </option>
                    ))}
                  </select>
                </label>
              )}
              <label className="span-2">
                <span>Prompt</span>
                <textarea
                  rows={2}
                  value={jobPrompt}
                  placeholder="What should run on this schedule?"
                  onChange={(e) => setJobPrompt(e.target.value)}
                />
              </label>
            </div>
            <div className="runtime-actions" style={{ marginTop: 10 }}>
              <button
                className="primary-action"
                disabled={!jobName.trim() || !jobPrompt.trim() || busy !== null}
                onClick={() =>
                  void mutate('new-job', async () => {
                    await createScheduledJob({
                      name: jobName.trim(),
                      prompt: jobPrompt.trim(),
                      agent_id: jobAgentId || null,
                      schedule_kind: jobScheduleKind,
                      daily_hour: jobScheduleKind === 'daily' ? jobHour : null,
                      daily_minute: jobScheduleKind === 'daily' ? jobMinute : null,
                      interval_minutes: jobScheduleKind === 'interval' ? jobInterval : null,
                      enabled: true
                    })
                    setJobName('')
                    setJobPrompt('')
                  })
                }
              >
                <Plus size={14} /> Add scheduled task
              </button>
            </div>
          </div>
        </>
      )}

      {tab === 'limits' && (
        <>
          <div className="settings-group">
            <div className="section-label">Host resources &amp; model policy</div>
            {overview.host_resources && (
              <div style={{ display: 'flex', flexDirection: 'column', gap: 6, marginBottom: 10 }}>
                <div style={{ display: 'flex', flexWrap: 'wrap', gap: 12, fontSize: 12 }}>
                  {overview.host_resources.available_memory_bytes != null &&
                    overview.host_resources.total_memory_bytes != null && (
                      <span>
                        RAM:{' '}
                        <strong>
                          {(overview.host_resources.available_memory_bytes / 1024 ** 3).toFixed(1)}{' '}
                          GiB
                        </strong>{' '}
                        free /{' '}
                        {(overview.host_resources.total_memory_bytes / 1024 ** 3).toFixed(1)} GiB
                      </span>
                    )}
                  {overview.host_resources.on_ac_power != null && (
                    <span>
                      Power:{' '}
                      <strong>
                        {overview.host_resources.on_ac_power ? 'AC Power' : 'Battery'}
                        {overview.host_resources.battery_percent != null
                          ? ` (${overview.host_resources.battery_percent}%)`
                          : ''}
                      </strong>
                    </span>
                  )}
                  {overview.host_resources.cpu_load_ratio != null && (
                    <span>
                      CPU load:{' '}
                      <strong>{Math.round(overview.host_resources.cpu_load_ratio * 100)}%</strong>
                    </span>
                  )}
                  {overview.host_resources.loaded_chat_model && (
                    <span>
                      Loaded model: <strong>{overview.host_resources.loaded_chat_model}</strong>
                    </span>
                  )}
                </div>
                {overview.host_resources.launch_blocked_reason && (
                  <p className="inline-warning" style={{ margin: 0 }}>
                    {overview.host_resources.launch_blocked_reason}
                  </p>
                )}
              </div>
            )}
            <label className="settings-toggle">
              <input
                type="checkbox"
                checked={settings.require_ac_power}
                disabled={busy !== null}
                onChange={(e) =>
                  void mutate('ac-power', async () => {
                    await updateAutomationSettings({ require_ac_power: e.target.checked })
                  })
                }
              />
              <span>
                Require AC power for background runs
                <small>Defer scheduled inference automatically when running on battery.</small>
              </span>
            </label>
            <div className="settings-grid" style={{ marginTop: 10 }}>
              <label>
                <span>Minimum free RAM to launch</span>
                <select
                  value={settings.min_free_memory_mb ?? 0}
                  disabled={busy !== null}
                  onChange={(e) => {
                    const val = Number(e.target.value)
                    void mutate('min-ram', async () => {
                      await updateAutomationSettings({
                        min_free_memory_mb: val === 0 ? null : val
                      })
                    })
                  }}
                >
                  <option value={0}>No minimum</option>
                  <option value={2048}>2 GiB</option>
                  <option value={4096}>4 GiB</option>
                  <option value={8192}>8 GiB</option>
                  <option value={16384}>16 GiB</option>
                </select>
              </label>
              <label>
                <span>Max background memory budget</span>
                <select
                  value={settings.max_background_memory_mb ?? 0}
                  disabled={busy !== null}
                  onChange={(e) => {
                    const val = Number(e.target.value)
                    void mutate('max-ram', async () => {
                      await updateAutomationSettings({
                        max_background_memory_mb: val === 0 ? null : val
                      })
                    })
                  }}
                >
                  <option value={0}>Use available headroom</option>
                  <option value={4096}>4 GiB</option>
                  <option value={8192}>8 GiB</option>
                  <option value={16384}>16 GiB</option>
                  <option value={32768}>32 GiB</option>
                </select>
              </label>
              <label>
                <span>Max CPU load to launch</span>
                <select
                  value={settings.max_cpu_load_percent ?? 0}
                  disabled={busy !== null}
                  onChange={(e) => {
                    const val = Number(e.target.value)
                    void mutate('max-cpu', async () => {
                      await updateAutomationSettings({
                        max_cpu_load_percent: val === 0 ? null : val
                      })
                    })
                  }}
                >
                  <option value={0}>No limit</option>
                  <option value={50}>50%</option>
                  <option value={75}>75%</option>
                  <option value={90}>90%</option>
                  <option value={100}>100%</option>
                </select>
              </label>
              <label>
                <span>Model selection policy</span>
                <select
                  value={settings.model_selection_policy ?? 'configured_only'}
                  disabled={busy !== null}
                  onChange={(e) =>
                    void mutate('model-policy', async () => {
                      await updateAutomationSettings({
                        model_selection_policy: e.target.value as
                          | 'configured_only'
                          | 'prefer_loaded'
                          | 'auto_fit_fallback'
                      })
                    })
                  }
                >
                  <option value="configured_only">Configured model only (defer if tight)</option>
                  <option value="prefer_loaded">Prefer already-loaded local model</option>
                  <option value="auto_fit_fallback">Auto-fit smaller local model when tight</option>
                </select>
              </label>
              {(settings.model_selection_policy ?? 'configured_only') === 'auto_fit_fallback' && (
                <label className="span-2">
                  <span>Fallback local model</span>
                  <select
                    value={settings.fallback_model ?? ''}
                    disabled={busy !== null}
                    onChange={(e) =>
                      void mutate('fallback-model', async () => {
                        await updateAutomationSettings({
                          fallback_model: e.target.value || null
                        })
                      })
                    }
                  >
                    <option value="">Automatic (largest fitting local model)</option>
                    {localChatModels.map((m) => (
                      <option key={m.id} value={m.id}>
                        {modelDisplayName(m.id, m).title}
                      </option>
                    ))}
                  </select>
                  <small className="model-help">
                    Automatic fallback stays local-only and never silently switches to a remote
                    provider.
                  </small>
                </label>
              )}
            </div>
          </div>

          <div className="settings-group">
            <div className="section-label">Execution window &amp; resource limits</div>
            <label className="settings-toggle">
              <input
                type="checkbox"
                checked={settings.idle_only}
                disabled={busy !== null}
                onChange={(e) =>
                  void mutate('idle', async () => {
                    await updateAutomationSettings({ idle_only: e.target.checked })
                  })
                }
              />
              <span>
                Defer while interactive chat or voice is active
                <small>Foreground inference always takes priority on this host.</small>
              </span>
            </label>
            <div className="settings-grid" style={{ marginTop: 10 }}>
              <label>
                <span>Daily run limit</span>
                <input
                  type="number"
                  min={1}
                  max={500}
                  value={settings.max_daily_runs}
                  disabled={busy !== null}
                  onChange={(e) =>
                    void mutate('daily-cap', async () => {
                      await updateAutomationSettings({
                        max_daily_runs: Math.max(1, Number(e.target.value) || 24)
                      })
                    })
                  }
                />
              </label>
              <label>
                <span>Max time per run (seconds)</span>
                <input
                  type="number"
                  min={15}
                  max={3600}
                  value={settings.max_run_seconds}
                  disabled={busy !== null}
                  onChange={(e) =>
                    void mutate('run-secs', async () => {
                      await updateAutomationSettings({
                        max_run_seconds: Math.max(15, Number(e.target.value) || 180)
                      })
                    })
                  }
                />
              </label>
              <label>
                <span>Background concurrency</span>
                <input
                  type="number"
                  min={1}
                  max={4}
                  value={settings.max_concurrent_runs}
                  disabled={busy !== null}
                  onChange={(e) =>
                    void mutate('conc', async () => {
                      await updateAutomationSettings({
                        max_concurrent_runs: Math.max(1, Math.min(4, Number(e.target.value) || 1))
                      })
                    })
                  }
                />
              </label>
              <label>
                <span>Time zone</span>
                <input value={settings.timezone} disabled />
              </label>
            </div>
          </div>

          <div className="settings-group">
            <div className="runtime-actions" style={{ justifyContent: 'space-between' }}>
              <div className="section-label" style={{ margin: 0 }}>Recent activity</div>
              <button className="chip-button subtle" onClick={() => void reload()}>
                <RefreshCw size={12} /> Refresh
              </button>
            </div>
            {overview.activity.length === 0 ? (
              <p className="model-help">No automated runs recorded yet.</p>
            ) : (
              <div style={{ display: 'flex', flexDirection: 'column', gap: 6, marginTop: 8 }}>
                {overview.activity.map((entry) => (
                  <div key={entry.id} className="memory-row">
                    <div className="memory-row-text">
                      <span>
                        <strong>{entry.title}</strong>{' '}
                        <span className="installed-badge">{entry.status}</span>
                      </span>
                      <span>{entry.summary}</span>
                      <small>
                        {[
                          entry.model,
                          entry.tokens_used != null ? `${entry.tokens_used} tok` : null,
                          entry.elapsed_ms != null ? `${(entry.elapsed_ms / 1000).toFixed(1)}s` : null,
                          formatLocalTimestamp(entry.created_at)
                        ]
                          .filter(Boolean)
                          .join(' · ')}
                      </small>
                    </div>
                    {entry.status === 'running' && (
                      <button
                        className="chip-button subtle danger-hover"
                        onClick={() =>
                          void mutate(`cancel-${entry.id}`, async () => {
                            await cancelAutomationActivity(entry.id)
                          })
                        }
                      >
                        Cancel
                      </button>
                    )}
                  </div>
                ))}
              </div>
            )}
          </div>

          {overview.admin_access && (
            <div className="settings-group">
              <div className="section-label">Agent access &amp; quotas (Admin)</div>
              <label className="settings-toggle">
                <input
                  type="checkbox"
                  checked={overview.admin_access.defaults.persistent_agent_allowed}
                  disabled={busy !== null}
                  onChange={(e) =>
                    void mutate('admin-def-1', async () => {
                      await saveAgentAccessDefaults({
                        ...overview.admin_access!.defaults,
                        persistent_agent_allowed: e.target.checked
                      })
                    })
                  }
                />
                <span>Allow members to use Zot by default</span>
              </label>
              <label className="settings-toggle">
                <input
                  type="checkbox"
                  checked={overview.admin_access.defaults.additional_agents_allowed}
                  disabled={busy !== null}
                  onChange={(e) =>
                    void mutate('admin-def-2', async () => {
                      await saveAgentAccessDefaults({
                        ...overview.admin_access!.defaults,
                        additional_agents_allowed: e.target.checked
                      })
                    })
                  }
                />
                <span>Allow additional named agents by default</span>
              </label>
              <div style={{ display: 'flex', flexDirection: 'column', gap: 6, marginTop: 10 }}>
                {overview.admin_access.users.map((row) => (
                  <div key={row.user_id} className="runtime-actions" style={{ justifyContent: 'space-between' }}>
                    <span>
                      <strong>{row.user_name}</strong>
                      {row.is_admin ? ' (Admin)' : ''} ·{' '}
                      <small className="model-help">
                        {row.effective.active_additional_agents}/{row.effective.max_additional_agents}{' '}
                        extra agents · {row.runs_today} runs today
                      </small>
                    </span>
                    <label style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
                      <input
                        type="checkbox"
                        checked={row.effective.persistent_agent_allowed}
                        disabled={row.is_admin || busy !== null}
                        onChange={(e) =>
                          void mutate(`user-${row.user_id}`, async () => {
                            await updateUserAgentAccess(row.user_id, {
                              persistent_agent_allowed: e.target.checked,
                              additional_agents_allowed: row.override_policy.additional_agents_allowed,
                              max_additional_agents: row.override_policy.max_additional_agents
                            })
                          })
                        }
                      />
                      <span>Zot</span>
                    </label>
                  </div>
                ))}
              </div>
            </div>
          )}
        </>
      )}
    </section>
  )
}
