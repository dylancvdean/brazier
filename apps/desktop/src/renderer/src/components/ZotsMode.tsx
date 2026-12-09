import { useCallback, useEffect, useMemo, useState } from 'react'
import {
  Pause,
  Pencil,
  Play,
  Plus,
  RefreshCw,
  RotateCcw,
  SlidersHorizontal,
  Sparkles,
  Trash2
} from 'lucide-react'
import type { LocalModel } from '../api'
import {
  cancelAutomationActivity,
  createPersistentAgent,
  createPersistentGoal,
  deletePersistentGoal,
  fetchAutomationsOverview,
  runPersistentGoal,
  steerPersistentGoal,
  transitionPersistentAgent,
  updateAutomationSettings,
  updatePersistentAgent,
  updatePersistentGoal,
  type AutomationsOverview,
  type PersistentAgent
} from '../automationsApi'
import { isChatModel, modelDisplayName } from '../model-utils'

export type ZotsSidebarControls = {
  overview: AutomationsOverview | null
  selectedAgentId: string | null
  creatingNew: boolean
  selectAgent: (id: string) => void
  startNewAgent: () => void
  restoreAgent: (id: string) => void
}

type SidebarProps = {
  controls: ZotsSidebarControls | null
}

function formatCadence(minutes: number): string {
  if (minutes % 1440 === 0) {
    const days = minutes / 1440
    return days === 1 ? 'day' : `${days} days`
  }
  if (minutes % 60 === 0) {
    const hours = minutes / 60
    return hours === 1 ? 'hour' : `${hours} hours`
  }
  return `${minutes} min`
}

function policyLabel(policy?: string): string {
  switch (policy) {
    case 'prefer_loaded':
      return 'Prefer loaded model'
    case 'auto_fit_fallback':
      return 'Auto-fit smaller local model'
    default:
      return 'Configured model only'
  }
}

export function ZotsSidebar({ controls }: SidebarProps): React.JSX.Element {
  if (!controls || !controls.overview) {
    return (
      <>
        <button className="new-chat" type="button" disabled>
          <Sparkles size={17} />
          New Zot
        </button>
        <p className="empty-sidebar">Loading Zots…</p>
      </>
    )
  }

  const { overview, selectedAgentId, creatingNew } = controls
  const activeAgents = overview.agents
    .filter((a) => a.status !== 'retired')
    .sort((a, b) => {
      if (a.is_primary !== b.is_primary) return a.is_primary ? -1 : 1
      return a.created_at.localeCompare(b.created_at)
    })
  const retiredAgents = overview.agents.filter((a) => a.status === 'retired')
  const canCreateMore =
    overview.settings.persistent_agent_enabled &&
    overview.access.additional_agents_allowed &&
    overview.access.available_additional_slots > 0 &&
    !overview.access.over_quota

  return (
    <>
      {canCreateMore && (
        <button
          type="button"
          className={`new-chat ${creatingNew ? 'active' : ''}`}
          onClick={() => controls.startNewAgent()}
        >
          <Plus size={17} />
          New Zot
        </button>
      )}
      <div className="conversation-list">
        <div className="section-label conversation-list-head">
          <span>Zots</span>
          {overview.access.additional_agents_allowed && (
            <small className="model-help" style={{ marginLeft: 'auto' }}>
              {overview.access.active_additional_agents}/{overview.access.max_additional_agents} extra
            </small>
          )}
        </div>
        {activeAgents.length === 0 ? (
          <p className="empty-sidebar">
            {overview.settings.persistent_agent_enabled
              ? 'No active Zots yet.'
              : 'Enable your primary Zot to get started.'}
          </p>
        ) : (
          activeAgents.map((agent) => {
            const active = !creatingNew && selectedAgentId === agent.id
            const goalCount = overview.goals.filter(
              (g) => g.agent_id === agent.id && g.status === 'active'
            ).length
            return (
              <div
                key={agent.id}
                className={`conversation-row ${active ? 'active' : ''}`}
                onClick={() => controls.selectAgent(agent.id)}
              >
                <button
                  type="button"
                  className="conversation-select"
                  style={{ display: 'flex', flexDirection: 'column', alignItems: 'flex-start', gap: 2 }}
                >
                  <span style={{ display: 'flex', alignItems: 'center', gap: 6, width: '100%' }}>
                    <span
                      style={{
                        width: 7,
                        height: 7,
                        borderRadius: '50%',
                        flexShrink: 0,
                        background:
                          agent.status === 'active'
                            ? 'var(--ok, #22c55e)'
                            : 'var(--warn, #f59e0b)'
                      }}
                    />
                    <span className="conversation-title" style={{ flex: 1 }}>
                      {agent.name}
                    </span>
                    {agent.is_primary && (
                      <span className="installed-badge" style={{ fontSize: 10, padding: '1px 5px' }}>
                        Primary
                      </span>
                    )}
                  </span>
                  <small className="model-help" style={{ paddingLeft: 13 }}>
                    {goalCount === 0
                      ? agent.status === 'paused'
                        ? 'Paused'
                        : 'Ready'
                      : `${goalCount} active ${goalCount === 1 ? 'goal' : 'goals'}`}
                  </small>
                </button>
              </div>
            )
          })
        )}

        {retiredAgents.length > 0 && (
          <>
            <div className="section-label conversation-list-head" style={{ marginTop: 14 }}>
              Retired
            </div>
            {retiredAgents.map((agent) => (
              <div key={agent.id} className="conversation-row" style={{ opacity: 0.72 }}>
                <span className="conversation-title" style={{ padding: '6px 8px', flex: 1 }}>
                  {agent.name}
                </span>
                <button
                  type="button"
                  className="chip-button subtle"
                  style={{ marginRight: 6 }}
                  onClick={() => controls.restoreAgent(agent.id)}
                >
                  <RotateCcw size={12} /> Restore
                </button>
              </div>
            ))}
          </>
        )}
      </div>
    </>
  )
}

type ModeProps = {
  models: LocalModel[]
  onSidebarChange: (controls: ZotsSidebarControls | null) => void
  onOpenManage: (section: 'automations') => void
  onError: (message: string | null) => void
}

export function ZotsMode(props: ModeProps): React.JSX.Element {
  const [overview, setOverview] = useState<AutomationsOverview | null>(null)
  const [loading, setLoading] = useState(true)
  const [busy, setBusy] = useState<string | null>(null)
  const [notice, setNotice] = useState<string | null>(null)
  const [selectedAgentId, setSelectedAgentId] = useState<string | null>(null)
  const [creatingNew, setCreatingNew] = useState(false)

  // Initial primary Zot optional custom name
  const [initialPrimaryName, setInitialPrimaryName] = useState('')

  // Rename inline
  const [renaming, setRenaming] = useState(false)
  const [renameDraft, setRenameDraft] = useState('')

  // New named Zot form
  const [newName, setNewName] = useState('')
  const [newRole, setNewRole] = useState('')
  const [newInstructions, setNewInstructions] = useState('')
  const [newModel, setNewModel] = useState('')
  const [newSharedMemory, setNewSharedMemory] = useState(true)

  // Selected Zot config drafts
  const [editRole, setEditRole] = useState('')
  const [editInstructions, setEditInstructions] = useState('')
  const [editModel, setEditModel] = useState('')
  const [editSharedMemory, setEditSharedMemory] = useState(true)

  // Goal creation & steering
  const [addingGoal, setAddingGoal] = useState(false)
  const [goalTitle, setGoalTitle] = useState('')
  const [goalInstructions, setGoalInstructions] = useState('')
  const [goalCriteria, setGoalCriteria] = useState('')
  const [goalCadence, setGoalCadence] = useState(360)
  const [steeringId, setSteeringId] = useState<string | null>(null)
  const [steeringNote, setSteeringNote] = useState('')
  const [expandedActivity, setExpandedActivity] = useState<Record<string, boolean>>({})

  const chatModels = useMemo(
    () => props.models.filter((model) => isChatModel(model)),
    [props.models]
  )

  const reload = useCallback(async (): Promise<AutomationsOverview | null> => {
    try {
      const data = await fetchAutomationsOverview()
      setOverview(data)
      setSelectedAgentId((prev) => {
        if (prev && data.agents.some((a) => a.id === prev && a.status !== 'retired')) return prev
        const active = data.agents
          .filter((a) => a.status !== 'retired')
          .sort((a, b) => (a.is_primary !== b.is_primary ? (a.is_primary ? -1 : 1) : 0))
        return active[0]?.id ?? null
      })
      return data
    } catch (err) {
      props.onError(err instanceof Error ? err.message : String(err))
      return null
    } finally {
      setLoading(false)
    }
  }, [props])

  useEffect(() => {
    void reload()
  }, [reload])

  const selectedAgent: PersistentAgent | null = useMemo(() => {
    if (!overview || !selectedAgentId) return null
    return overview.agents.find((a) => a.id === selectedAgentId) ?? null
  }, [overview, selectedAgentId])

  useEffect(() => {
    if (!selectedAgent) return
    setEditRole(selectedAgent.role_description)
    setEditInstructions(selectedAgent.instructions)
    setEditModel(selectedAgent.model ?? '')
    setEditSharedMemory(selectedAgent.use_shared_memory)
    setRenaming(false)
    setRenameDraft(selectedAgent.name)
    setAddingGoal(false)
  }, [selectedAgent])

  const mutate = useCallback(
    async (tag: string, fn: () => Promise<void>) => {
      setBusy(tag)
      setNotice(null)
      props.onError(null)
      try {
        await fn()
        await reload()
      } catch (err) {
        props.onError(err instanceof Error ? err.message : String(err))
      } finally {
        setBusy(null)
      }
    },
    [props, reload]
  )

  const restoreAgent = useCallback(
    (id: string) => {
      void mutate(`restore-${id}`, async () => {
        await transitionPersistentAgent(id, 'restore')
        setSelectedAgentId(id)
        setCreatingNew(false)
      })
    },
    [mutate]
  )

  useEffect(() => {
    props.onSidebarChange({
      overview,
      selectedAgentId,
      creatingNew,
      selectAgent: (id) => {
        setCreatingNew(false)
        setSelectedAgentId(id)
      },
      startNewAgent: () => {
        setCreatingNew(true)
      },
      restoreAgent
    })
  }, [overview, selectedAgentId, creatingNew, restoreAgent, props.onSidebarChange])

  useEffect(() => {
    return () => props.onSidebarChange(null)
  }, [props.onSidebarChange])

  if (loading && !overview) {
    return (
      <div className="chat" style={{ padding: 28 }}>
        <p className="model-help">Loading Zots…</p>
      </div>
    )
  }

  if (!overview) {
    return (
      <div className="chat" style={{ padding: 28 }}>
        <p className="model-help">Could not load Zots from the connected host.</p>
        <button type="button" className="chip-button" onClick={() => void reload()}>
          <RefreshCw size={14} /> Retry
        </button>
      </div>
    )
  }

  const tz = Intl.DateTimeFormat().resolvedOptions().timeZone || 'UTC'
  const offsetMinutes = -new Date().getTimezoneOffset()

  // Onboarding view when Zot is not enabled yet
  if (!overview.settings.persistent_agent_enabled) {
    return (
      <div className="chat" style={{ padding: 32, maxWidth: 640, margin: '0 auto' }}>
        <div className="settings-group" style={{ padding: 24 }}>
          <div style={{ display: 'flex', alignItems: 'center', gap: 10, marginBottom: 8 }}>
            <Sparkles size={22} />
            <h2 style={{ margin: 0 }}>Meet Zot</h2>
          </div>
          <p className="model-help" style={{ marginTop: 0 }}>
            Give your personal persistent agent ongoing responsibilities on{' '}
            <strong>{overview.host_name}</strong>. Zot checks in on a schedule, honors your host
            resource guards, and stays quiet when nothing has changed.
          </p>
          {overview.access.persistent_agent_allowed ? (
            <>
              <label style={{ display: 'block', marginTop: 14 }}>
                <span style={{ display: 'block', fontSize: 12, marginBottom: 4 }}>
                  Optional custom name for your primary Zot
                </span>
                <input
                  value={initialPrimaryName}
                  placeholder="Zot"
                  onChange={(e) => setInitialPrimaryName(e.target.value)}
                  style={{ width: '100%', maxWidth: 320 }}
                />
              </label>
              <div className="runtime-actions" style={{ marginTop: 16 }}>
                <button
                  type="button"
                  className="primary-action"
                  disabled={busy !== null}
                  onClick={() =>
                    void mutate('enable-zot', async () => {
                      await updateAutomationSettings({
                        enabled: true,
                        paused: false,
                        persistent_agent_enabled: true,
                        onboarding_completed: true,
                        timezone: tz,
                        utc_offset_minutes: offsetMinutes
                      })
                      const refreshed = await fetchAutomationsOverview()
                      const custom = initialPrimaryName.trim()
                      const primary = refreshed.agents.find(
                        (a) => a.is_primary && a.status !== 'retired'
                      )
                      if (custom && primary) {
                        await updatePersistentAgent(primary.id, { name: custom })
                      }
                    })
                  }
                >
                  Enable Zot on {overview.host_name}
                </button>
                <button
                  type="button"
                  className="chip-button subtle"
                  onClick={() => props.onOpenManage('automations')}
                >
                  <SlidersHorizontal size={14} /> Automations settings
                </button>
              </div>
            </>
          ) : (
            <p className="inline-warning">
              {overview.access.reason ??
                'An administrator has not enabled Zot persistent agents for this account.'}
            </p>
          )}
        </div>
      </div>
    )
  }

  // Create additional named Zot view
  if (creatingNew) {
    return (
      <div className="chat" style={{ padding: 28, maxWidth: 680, margin: '0 auto' }}>
        <div className="settings-group">
          <div className="section-label">Create named Zot</div>
          <p className="model-help" style={{ marginTop: 0 }}>
            {overview.access.available_additional_slots} of {overview.access.max_additional_agents}{' '}
            additional slots available on {overview.host_name}.
          </p>
          <div className="settings-grid">
            <label>
              <span>Name</span>
              <input
                value={newName}
                placeholder="Research Scout"
                onChange={(e) => setNewName(e.target.value)}
              />
            </label>
            <label>
              <span>Model</span>
              <select value={newModel} onChange={(e) => setNewModel(e.target.value)}>
                <option value="">Host default chat model</option>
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
                value={newRole}
                placeholder="Follows local AI papers and release notes"
                onChange={(e) => setNewRole(e.target.value)}
              />
            </label>
            <label className="span-2">
              <span>Standing instructions</span>
              <textarea
                rows={3}
                value={newInstructions}
                placeholder="Optional standing instructions"
                onChange={(e) => setNewInstructions(e.target.value)}
              />
            </label>
          </div>
          <label className="settings-toggle" style={{ marginTop: 10 }}>
            <input
              type="checkbox"
              checked={newSharedMemory}
              onChange={(e) => setNewSharedMemory(e.target.checked)}
            />
            <span>Allow access to shared chat memory</span>
          </label>
          <div className="runtime-actions" style={{ marginTop: 14 }}>
            <button
              type="button"
              className="primary-action"
              disabled={!newName.trim() || busy !== null}
              onClick={() =>
                void mutate('create-agent', async () => {
                  const created = await createPersistentAgent({
                    name: newName.trim(),
                    is_primary: false,
                    role_description: newRole.trim(),
                    instructions: newInstructions.trim(),
                    model: newModel || null,
                    use_shared_memory: newSharedMemory
                  })
                  setNewName('')
                  setNewRole('')
                  setNewInstructions('')
                  setNewModel('')
                  setSelectedAgentId(created.id)
                  setCreatingNew(false)
                })
              }
            >
              Create Zot
            </button>
            <button
              type="button"
              className="chip-button subtle"
              onClick={() => setCreatingNew(false)}
            >
              Cancel
            </button>
          </div>
        </div>
      </div>
    )
  }

  if (!selectedAgent) {
    return (
      <div className="chat" style={{ padding: 28 }}>
        <p className="model-help">Select a Zot in the sidebar to inspect or steer its work.</p>
      </div>
    )
  }

  const goals = overview.goals.filter((g) => g.agent_id === selectedAgent.id)
  const entries = overview.activity.filter((a) => a.agent_id === selectedAgent.id)
  const hostStopped = Boolean(overview.settings.stopped_at)

  return (
    <div className="chat" style={{ padding: 24, maxWidth: 860, margin: '0 auto', width: '100%' }}>
      {/* Header */}
      <div
        className="settings-group"
        style={{ display: 'flex', flexDirection: 'column', gap: 10 }}
      >
        <div
          className="runtime-actions"
          style={{ justifyContent: 'space-between', alignItems: 'center', flexWrap: 'wrap' }}
        >
          <div style={{ display: 'flex', alignItems: 'center', gap: 8, flexWrap: 'wrap' }}>
            {renaming ? (
              <>
                <input
                  value={renameDraft}
                  placeholder={selectedAgent.is_primary ? 'Zot' : 'Zot name'}
                  onChange={(e) => setRenameDraft(e.target.value)}
                />
                <button
                  type="button"
                  className="primary-action"
                  disabled={busy !== null}
                  onClick={() => {
                    const trimmed = renameDraft.trim()
                    const finalName = !trimmed && selectedAgent.is_primary ? 'Zot' : trimmed
                    if (!finalName) return
                    void mutate('rename-agent', async () => {
                      await updatePersistentAgent(selectedAgent.id, { name: finalName })
                      setRenaming(false)
                    })
                  }}
                >
                  Save
                </button>
                <button
                  type="button"
                  className="chip-button subtle"
                  onClick={() => setRenaming(false)}
                >
                  Cancel
                </button>
              </>
            ) : (
              <>
                <h2 style={{ margin: 0 }}>{selectedAgent.name}</h2>
                {selectedAgent.is_primary && <span className="installed-badge">Primary Zot</span>}
                <span className="installed-badge">{selectedAgent.status}</span>
              </>
            )}
          </div>
          <div style={{ display: 'flex', gap: 6, flexWrap: 'wrap' }}>
            {!renaming && (
              <button
                type="button"
                className="chip-button subtle"
                onClick={() => {
                  setRenameDraft(selectedAgent.name)
                  setRenaming(true)
                }}
              >
                <Pencil size={13} /> Rename
              </button>
            )}
            <button
              type="button"
              className="chip-button subtle"
              disabled={busy !== null}
              onClick={() =>
                void mutate('toggle-agent', async () => {
                  await transitionPersistentAgent(
                    selectedAgent.id,
                    selectedAgent.status === 'active' ? 'pause' : 'resume'
                  )
                })
              }
            >
              {selectedAgent.status === 'active' ? (
                <>
                  <Pause size={13} /> Pause
                </>
              ) : (
                <>
                  <Play size={13} /> Resume
                </>
              )}
            </button>
            {!selectedAgent.is_primary && (
              <button
                type="button"
                className="chip-button subtle danger-hover"
                disabled={busy !== null}
                onClick={() =>
                  void mutate('retire-agent', async () => {
                    await transitionPersistentAgent(selectedAgent.id, 'retire')
                  })
                }
              >
                Retire
              </button>
            )}
            <button
              type="button"
              className="chip-button subtle"
              onClick={() => props.onOpenManage('automations')}
            >
              <SlidersHorizontal size={13} /> Automations
            </button>
          </div>
        </div>

        {(!overview.settings.enabled || overview.settings.paused || hostStopped) && (
          <div
            className="inline-warning"
            style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 10 }}
          >
            <span>
              {hostStopped
                ? `All background work is stopped on ${overview.host_name}.`
                : overview.settings.paused
                  ? `Scheduled execution is paused on ${overview.host_name}.`
                  : `Background execution is turned off on ${overview.host_name}.`}
            </span>
            <button
              type="button"
              className="primary-action"
              disabled={busy !== null}
              onClick={() =>
                void mutate('resume-host', async () => {
                  await updateAutomationSettings({ enabled: true, paused: false })
                })
              }
            >
              Enable / Resume
            </button>
          </div>
        )}
        {overview.settings.enabled &&
          !overview.settings.paused &&
          !hostStopped &&
          overview.host_resources?.launch_blocked_reason && (
            <p className="inline-warning" style={{ margin: 0 }}>
              {overview.host_resources.launch_blocked_reason}
            </p>
          )}
        {notice && (
          <p className="model-help" style={{ margin: 0 }}>
            {notice}
          </p>
        )}
      </div>

      {/* Responsibilities / Goals */}
      <div className="settings-group" style={{ marginTop: 14 }}>
        <div
          className="runtime-actions"
          style={{ justifyContent: 'space-between', alignItems: 'center', marginBottom: 8 }}
        >
          <div className="section-label" style={{ margin: 0 }}>
            Responsibilities ({goals.length})
          </div>
          <button
            type="button"
            className="chip-button"
            onClick={() => setAddingGoal((open) => !open)}
          >
            <Plus size={13} /> {addingGoal ? 'Close' : 'Add responsibility'}
          </button>
        </div>

        {addingGoal && (
          <div className="settings-grid" style={{ marginBottom: 14 }}>
            <label>
              <span>Title</span>
              <input
                value={goalTitle}
                placeholder="Weekly release notes digest"
                onChange={(e) => setGoalTitle(e.target.value)}
              />
            </label>
            <label>
              <span>Review cadence (minutes)</span>
              <input
                type="number"
                min={15}
                max={10080}
                value={goalCadence}
                onChange={(e) => setGoalCadence(Math.max(15, Number(e.target.value) || 360))}
              />
            </label>
            <label className="span-2">
              <span>Instructions</span>
              <textarea
                rows={2}
                value={goalInstructions}
                placeholder="What should this Zot monitor or prepare?"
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
                type="button"
                className="primary-action"
                disabled={!goalTitle.trim() || busy !== null}
                onClick={() =>
                  void mutate('new-goal', async () => {
                    await createPersistentGoal(selectedAgent.id, {
                      title: goalTitle.trim(),
                      instructions: goalInstructions.trim(),
                      success_criteria: goalCriteria.trim(),
                      cadence_minutes: goalCadence
                    })
                    setGoalTitle('')
                    setGoalInstructions('')
                    setGoalCriteria('')
                    setAddingGoal(false)
                  })
                }
              >
                Add responsibility
              </button>
            </div>
          </div>
        )}

        {goals.length === 0 ? (
          <p className="model-help" style={{ margin: 0 }}>
            No ongoing responsibilities assigned to {selectedAgent.name} yet.
          </p>
        ) : (
          <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
            {goals.map((goal) => (
              <div
                key={goal.id}
                className="memory-row"
                style={{ flexDirection: 'column', alignItems: 'stretch', gap: 6 }}
              >
                <div className="runtime-actions" style={{ justifyContent: 'space-between' }}>
                  <div>
                    <strong>{goal.title}</strong>{' '}
                    <span className="installed-badge">{goal.status}</span>{' '}
                    <small className="model-help">Every {formatCadence(goal.cadence_minutes)}</small>
                  </div>
                  <div style={{ display: 'flex', gap: 6 }}>
                    <button
                      type="button"
                      className="chip-button subtle"
                      onClick={() => {
                        setSteeringId(steeringId === goal.id ? null : goal.id)
                        setSteeringNote(goal.steering_note ?? '')
                      }}
                    >
                      Steer
                    </button>
                    <button
                      type="button"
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
                      type="button"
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
                      type="button"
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
                {goal.instructions && (
                  <p className="model-help" style={{ margin: 0 }}>
                    {goal.instructions}
                  </p>
                )}
                {goal.progress_summary && (
                  <p style={{ margin: 0, fontSize: 13 }}>{goal.progress_summary}</p>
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
                      type="button"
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

      {/* Configuration */}
      <div className="settings-group" style={{ marginTop: 14 }}>
        <div className="section-label">Configuration</div>
        <div className="settings-grid">
          <label>
            <span>Role</span>
            <input
              value={editRole}
              placeholder="What this Zot focuses on"
              onChange={(e) => setEditRole(e.target.value)}
            />
          </label>
          <label>
            <span>Model</span>
            <select value={editModel} onChange={(e) => setEditModel(e.target.value)}>
              <option value="">Host default chat model</option>
              {chatModels.map((m) => (
                <option key={m.id} value={m.id}>
                  {modelDisplayName(m.id, m).title}
                </option>
              ))}
            </select>
          </label>
          <label className="span-2">
            <span>Standing instructions</span>
            <textarea
              rows={2}
              value={editInstructions}
              onChange={(e) => setEditInstructions(e.target.value)}
            />
          </label>
        </div>
        <label className="settings-toggle" style={{ marginTop: 8 }}>
          <input
            type="checkbox"
            checked={editSharedMemory}
            onChange={(e) => setEditSharedMemory(e.target.checked)}
          />
          <span>Allow reading shared chat memories</span>
        </label>
        <div
          className="runtime-actions"
          style={{ justifyContent: 'space-between', alignItems: 'center', marginTop: 10 }}
        >
          <small className="model-help">
            Resource policy: {policyLabel(overview.settings.model_selection_policy)}
          </small>
          <button
            type="button"
            className="primary-action"
            disabled={busy !== null}
            onClick={() =>
              void mutate('save-agent-config', async () => {
                await updatePersistentAgent(selectedAgent.id, {
                  role_description: editRole.trim(),
                  instructions: editInstructions.trim(),
                  model: editModel || null,
                  use_shared_memory: editSharedMemory
                })
                setNotice(`Saved ${selectedAgent.name} configuration.`)
              })
            }
          >
            Save changes
          </button>
        </div>
      </div>

      {/* Recent Updates */}
      <div className="settings-group" style={{ marginTop: 14 }}>
        <div
          className="runtime-actions"
          style={{ justifyContent: 'space-between', alignItems: 'center', marginBottom: 8 }}
        >
          <div className="section-label" style={{ margin: 0 }}>
            Recent updates
          </div>
          <button type="button" className="chip-button subtle" onClick={() => void reload()}>
            <RefreshCw size={13} /> Refresh
          </button>
        </div>
        {entries.length === 0 ? (
          <p className="model-help" style={{ margin: 0 }}>
            No updates from {selectedAgent.name} yet.
          </p>
        ) : (
          <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
            {entries.map((entry) => {
              const expanded = Boolean(expandedActivity[entry.id])
              return (
                <div
                  key={entry.id}
                  className="memory-row"
                  style={{ flexDirection: 'column', alignItems: 'stretch', gap: 4 }}
                >
                  <div className="runtime-actions" style={{ justifyContent: 'space-between' }}>
                    <div>
                      <strong>{entry.title}</strong>{' '}
                      <span className="installed-badge">{entry.status.replace('_', ' ')}</span>
                    </div>
                    <div style={{ display: 'flex', gap: 6 }}>
                      {entry.detail && (
                        <button
                          type="button"
                          className="chip-button subtle"
                          onClick={() =>
                            setExpandedActivity((prev) => ({ ...prev, [entry.id]: !expanded }))
                          }
                        >
                          {expanded ? 'Hide report' : 'View report'}
                        </button>
                      )}
                      {entry.status === 'running' && (
                        <button
                          type="button"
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
                  </div>
                  {entry.summary && (
                    <p className="model-help" style={{ margin: 0 }}>
                      {entry.summary}
                    </p>
                  )}
                  {expanded && entry.detail && (
                    <pre
                      style={{
                        margin: '4px 0 0',
                        padding: 10,
                        borderRadius: 6,
                        background: 'var(--bg-subtle, rgba(127,127,127,0.1))',
                        whiteSpace: 'pre-wrap',
                        fontSize: 12
                      }}
                    >
                      {entry.detail}
                    </pre>
                  )}
                  <small className="model-help">
                    {[
                      entry.model,
                      entry.tokens_used != null ? `${entry.tokens_used} tok` : null,
                      entry.elapsed_ms != null ? `${(entry.elapsed_ms / 1000).toFixed(1)}s` : null,
                      entry.created_at.slice(0, 16)
                    ]
                      .filter(Boolean)
                      .join(' · ')}
                  </small>
                </div>
              )
            })}
          </div>
        )}
      </div>
    </div>
  )
}
