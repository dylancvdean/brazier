import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import {
  CheckCircle2,
  Pause,
  Pencil,
  Play,
  Plus,
  RefreshCw,
  RotateCcw,
  Send,
  SlidersHorizontal,
  Sparkles,
  Square,
  Trash2,
  XCircle
} from 'lucide-react'
import { listTools, type BundledTool, type LocalModel } from '../api'
import {
  cancelAutomationActivity,
  clearZotMessages,
  createPersistentAgent,
  createPersistentGoal,
  deletePersistentGoal,
  fetchAutomationsOverview,
  fetchZotMessages,
  markZotMessagesRead,
  runPersistentGoal,
  steerPersistentGoal,
  streamZotMessage,
  transitionPersistentAgent,
  updateAutomationSettings,
  updatePersistentAgent,
  updatePersistentGoal,
  type AutomationsOverview,
  type PersistentAgent,
  type ZotMessage,
  type ZotToolEvent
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

type Pane = 'chat' | 'tasks' | 'settings'

const DEFAULT_ZOT_TOOLS = ['web_search', 'fetch_url', 'get_current_time', 'calculator']
const DEFAULT_CADENCE_MINUTES = 720
const CADENCE_SLOTS = [
  240, 360, 480, 600, 720,
  960, 1200, 1440,
  2880, 4320, 5760, 7200, 8640, 10080,
  20160, 30240, 40320
]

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
            const unread = overview.unread_counts?.[agent.id] ?? 0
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
                    <span
                      className="conversation-title"
                      style={{ flex: 1, fontWeight: unread > 0 ? 600 : undefined }}
                    >
                      {agent.name}
                    </span>
                    {agent.is_primary && (
                      <span className="installed-badge" style={{ fontSize: 10, padding: '1px 5px' }}>
                        Primary
                      </span>
                    )}
                    {unread > 0 && (
                      <span
                        style={{
                          fontSize: 10,
                          fontWeight: 600,
                          padding: '1px 6px',
                          borderRadius: 999,
                          background: 'var(--accent)',
                          color: 'var(--on-accent)'
                        }}
                      >
                        {unread}
                      </span>
                    )}
                  </span>
                  <small className="model-help" style={{ paddingLeft: 13 }}>
                    {goalCount === 0
                      ? agent.status === 'paused'
                        ? 'Paused'
                        : 'Ready to chat'
                      : `${goalCount} active ${goalCount === 1 ? 'task' : 'tasks'}`}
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
  const [availableTools, setAvailableTools] = useState<BundledTool[]>([])
  const [loading, setLoading] = useState(true)
  const [busy, setBusy] = useState<string | null>(null)
  const [notice, setNotice] = useState<string | null>(null)
  const [selectedAgentId, setSelectedAgentId] = useState<string | null>(null)
  const [creatingNew, setCreatingNew] = useState(false)
  const [pane, setPane] = useState<Pane>('chat')

  // Chat state for the selected Zot
  const [messages, setMessages] = useState<ZotMessage[]>([])
  const [draft, setDraft] = useState('')
  const [sending, setSending] = useState(false)
  const [streamingText, setStreamingText] = useState('')
  const [streamingTools, setStreamingTools] = useState<ZotToolEvent[]>([])
  const abortRef = useRef<AbortController | null>(null)
  const chatEndRef = useRef<HTMLDivElement | null>(null)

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
  const [editAllowedTools, setEditAllowedTools] = useState<string[]>([])

  // Task creation & steering
  const [addingGoal, setAddingGoal] = useState(false)
  const [goalTitle, setGoalTitle] = useState('')
  const [goalInstructions, setGoalInstructions] = useState('')
  const [goalCriteria, setGoalCriteria] = useState('')
  const [goalCadence, setGoalCadence] = useState(DEFAULT_CADENCE_MINUTES)
  const [steeringId, setSteeringId] = useState<string | null>(null)
  const [steeringNote, setSteeringNote] = useState('')
  const [respondingMsgId, setRespondingMsgId] = useState<string | null>(null)
  const [respondingNote, setRespondingNote] = useState('')
  const [showQuietReviews, setShowQuietReviews] = useState(false)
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

  const loadMessages = useCallback(
    async (agentId: string | null, markRead: boolean) => {
      if (!agentId) {
        setMessages([])
        return
      }
      try {
        const fetched = await fetchZotMessages(agentId, 120)
        setMessages(fetched)
        if (markRead && fetched.some((m) => m.role === 'assistant' && m.read_at_ms === null)) {
          await markZotMessagesRead(agentId)
          const refreshed = await fetchAutomationsOverview()
          setOverview(refreshed)
        }
      } catch {
        // best effort on background poll
      }
    },
    []
  )

  useEffect(() => {
    void reload()
    void listTools()
      .then((tools) => setAvailableTools(tools))
      .catch(() => undefined)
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
    setEditAllowedTools(selectedAgent.allowed_tools ?? [])
    setRenaming(false)
    setRenameDraft(selectedAgent.name)
    setAddingGoal(false)
    void loadMessages(selectedAgent.id, pane === 'chat')
  }, [selectedAgent, pane, loadMessages])

  // Poll lightly so proactive background messages appear live in the chat window.
  useEffect(() => {
    if (!selectedAgentId) return
    const timer = window.setInterval(() => {
      if (sending) return
      void fetchAutomationsOverview()
        .then((data) => setOverview(data))
        .catch(() => undefined)
      void loadMessages(selectedAgentId, pane === 'chat')
    }, 8_000)
    return () => window.clearInterval(timer)
  }, [selectedAgentId, pane, sending, loadMessages])

  useEffect(() => {
    chatEndRef.current?.scrollIntoView({ behavior: 'smooth' })
  }, [messages.length, streamingText])

  useEffect(() => {
    return () => {
      abortRef.current?.abort()
    }
  }, [])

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

  const sendMessage = useCallback(
    async (agent: PersistentAgent, rawText?: string) => {
      const text = (rawText ?? draft).trim()
      if (!text || sending) return
      setDraft('')
      setNotice(null)
      props.onError(null)
      setSending(true)
      setStreamingText('')
      setStreamingTools([])

      abortRef.current?.abort()
      const controller = new AbortController()
      abortRef.current = controller
      let sawTool = false

      try {
        await streamZotMessage(
          agent.id,
          text,
          (ev) => {
            switch (ev.type) {
              case 'user_message':
                setMessages((prev) =>
                  prev.some((m) => m.id === ev.message.id) ? prev : [...prev, ev.message]
                )
                break
              case 'delta':
                setStreamingText((prev) => prev + ev.content)
                break
              case 'tool':
                sawTool = true
                setStreamingTools((prev) => [...prev, ev.event])
                break
              case 'assistant_message':
                setMessages((prev) =>
                  prev.some((m) => m.id === ev.message.id) ? prev : [...prev, ev.message]
                )
                break
              case 'error':
                props.onError(ev.message)
                break
              case 'done':
                break
            }
          },
          { signal: controller.signal }
        )
        if (sawTool) {
          await reload()
        }
      } catch (err) {
        if (!(err instanceof DOMException && err.name === 'AbortError')) {
          props.onError(err instanceof Error ? err.message : String(err))
        }
      } finally {
        setSending(false)
        setStreamingText('')
        setStreamingTools([])
        abortRef.current = null
      }
    },
    [draft, sending, props, reload]
  )

  const restoreAgent = useCallback(
    (id: string) => {
      void mutate(`restore-${id}`, async () => {
        await transitionPersistentAgent(id, 'restore')
        setSelectedAgentId(id)
        setCreatingNew(false)
        setPane('chat')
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
            Chat directly with your personal persistent agent on{' '}
            <strong>{overview.host_name}</strong>. Ask Zot to track ongoing tasks, and it will post
            proactive updates right in its chat window whenever something matters.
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
                    use_shared_memory: newSharedMemory,
                    allowed_tools: DEFAULT_ZOT_TOOLS
                  })
                  setNewName('')
                  setNewRole('')
                  setNewInstructions('')
                  setNewModel('')
                  setSelectedAgentId(created.id)
                  setCreatingNew(false)
                  setPane('chat')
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
        <p className="model-help">Select a Zot in the sidebar to start chatting.</p>
      </div>
    )
  }

  const goals = overview.goals.filter((g) => g.agent_id === selectedAgent.id)
  const activeGoalCount = goals.filter(
    (g) => g.status === 'active' || g.status === 'needs_input'
  ).length
  const entries = overview.activity.filter(
    (a) => a.agent_id === selectedAgent.id && (showQuietReviews || a.status !== 'no_change')
  )
  const hostStopped = Boolean(overview.settings.stopped_at)
  const hostBanner = hostStopped
    ? `All background work is stopped on ${overview.host_name}. You can still chat, or re-enable to resume proactive tasks.`
    : overview.settings.paused
      ? `Scheduled execution is paused on ${overview.host_name}.`
      : !overview.settings.enabled
        ? `Background execution is turned off on ${overview.host_name}. Enable it so ${selectedAgent.name} can run tasks proactively.`
        : (overview.host_resources?.launch_blocked_reason ?? null)

  return (
    <div
      style={{
        display: 'flex',
        flexDirection: 'column',
        flex: 1,
        minHeight: 0,
        overflow: 'hidden'
      }}
    >
      {/* Compact Header with Chat | Tasks | Settings tabs */}
      <div
        style={{
          display: 'flex',
          alignItems: 'center',
          justifyContent: 'space-between',
          gap: 12,
          padding: '10px 18px',
          borderBottom: '1px solid var(--border, rgba(127,127,127,0.2))',
          flexShrink: 0,
          flexWrap: 'wrap'
        }}
      >
        <div style={{ display: 'flex', alignItems: 'center', gap: 8, minWidth: 0 }}>
          <span
            style={{
              width: 9,
              height: 9,
              borderRadius: '50%',
              flexShrink: 0,
              background:
                selectedAgent.status === 'active'
                  ? 'var(--ok, #22c55e)'
                  : 'var(--warn, #f59e0b)'
            }}
          />
          <strong style={{ fontSize: 15 }}>{selectedAgent.name}</strong>
          {selectedAgent.is_primary && <span className="installed-badge">Primary</span>}
          {selectedAgent.status !== 'active' && (
            <span className="installed-badge">{selectedAgent.status}</span>
          )}
        </div>

        <div className="mode-switch" role="tablist" aria-label="Zot view">
          <button
            type="button"
            role="tab"
            className={pane === 'chat' ? 'active' : ''}
            aria-selected={pane === 'chat'}
            onClick={() => setPane('chat')}
          >
            Chat
          </button>
          <button
            type="button"
            role="tab"
            className={pane === 'tasks' ? 'active' : ''}
            aria-selected={pane === 'tasks'}
            onClick={() => setPane('tasks')}
          >
            {activeGoalCount > 0 ? `Tasks (${activeGoalCount})` : 'Tasks'}
          </button>
          <button
            type="button"
            role="tab"
            className={pane === 'settings' ? 'active' : ''}
            aria-selected={pane === 'settings'}
            onClick={() => setPane('settings')}
          >
            Settings
          </button>
        </div>
      </div>

      {/* Host status / resource guard strip */}
      {hostBanner && (
        <div
          className="inline-warning"
          style={{
            margin: 0,
            borderRadius: 0,
            padding: '7px 18px',
            display: 'flex',
            justifyContent: 'space-between',
            alignItems: 'center',
            gap: 10,
            fontSize: 12,
            flexShrink: 0
          }}
        >
          <span>{hostBanner}</span>
          {!overview.settings.enabled || overview.settings.paused || hostStopped ? (
            <button
              type="button"
              className="chip-button"
              disabled={busy !== null}
              onClick={() =>
                void mutate('resume-host', async () => {
                  await updateAutomationSettings({ enabled: true, paused: false })
                })
              }
            >
              Enable / Resume
            </button>
          ) : (
            <button
              type="button"
              className="chip-button subtle"
              onClick={() => props.onOpenManage('automations')}
            >
              Automations
            </button>
          )}
        </div>
      )}

      {/* Prompt to enable web access for older Zots created with empty tools */}
      {selectedAgent.allowed_tools.length === 0 && pane !== 'settings' && (
        <div
          style={{
            padding: '7px 18px',
            display: 'flex',
            justifyContent: 'space-between',
            alignItems: 'center',
            gap: 10,
            fontSize: 12,
            background: 'color-mix(in srgb, var(--accent) 10%, transparent)',
            borderBottom: '1px solid var(--border, rgba(127,127,127,0.2))',
            flexShrink: 0
          }}
        >
          <span>
            {selectedAgent.name} has no web or host tools enabled yet, so it cannot search the
            internet.
          </span>
          <div style={{ display: 'flex', gap: 6 }}>
            <button
              type="button"
              className="primary-action"
              disabled={busy !== null}
              onClick={() =>
                void mutate('grant-web-tools', async () => {
                  await updatePersistentAgent(selectedAgent.id, {
                    allowed_tools: DEFAULT_ZOT_TOOLS
                  })
                  setNotice(`Enabled web search & fetch for ${selectedAgent.name}.`)
                })
              }
            >
              Enable web access
            </button>
            <button
              type="button"
              className="chip-button subtle"
              onClick={() => setPane('settings')}
            >
              Choose tools
            </button>
          </div>
        </div>
      )}

      {/* Primary Pane: Chat */}
      {pane === 'chat' && (
        <>
          <div
            className="chat"
            style={{
              flex: 1,
              overflowY: 'auto',
              padding: '18px 20px',
              display: 'flex',
              flexDirection: 'column',
              gap: 14,
              maxWidth: 860,
              width: '100%',
              margin: '0 auto'
            }}
          >
            {messages.length === 0 && !sending ? (
              <div
                style={{
                  textAlign: 'center',
                  padding: '48px 16px',
                  display: 'flex',
                  flexDirection: 'column',
                  alignItems: 'center',
                  gap: 10
                }}
              >
                <Sparkles size={32} />
                <h3 style={{ margin: 0 }}>Chat with {selectedAgent.name}</h3>
                <p className="model-help" style={{ maxWidth: 440, margin: 0 }}>
                  Message {selectedAgent.name} directly, ask it to add or update ongoing tasks, and
                  receive proactive updates right here whenever something changes.
                </p>
                <div style={{ display: 'flex', flexDirection: 'column', gap: 8, marginTop: 8 }}>
                  <button
                    type="button"
                    className="chip-button"
                    onClick={() =>
                      void sendMessage(
                        selectedAgent,
                        'Add a daily task to prepare a morning briefing on my active goals'
                      )
                    }
                  >
                    Add a daily task to prepare a morning briefing on my active goals
                  </button>
                  <button
                    type="button"
                    className="chip-button"
                    onClick={() =>
                      void sendMessage(
                        selectedAgent,
                        goals.length === 0
                          ? 'Help me set up my first ongoing task'
                          : 'Summarize the tasks you are currently tracking'
                      )
                    }
                  >
                    {goals.length === 0
                      ? 'Help me set up my first ongoing task'
                      : 'Summarize the tasks you are currently tracking'}
                  </button>
                </div>
              </div>
            ) : (
              <>
                {messages.map((msg) => {
                  const isUser = msg.role === 'user'
                  const isProactive =
                    msg.kind === 'proactive' ||
                    msg.kind === 'needs_input' ||
                    msg.kind === 'task_update'
                  const linkedGoal = msg.goal_id
                    ? (goals.find((g) => g.id === msg.goal_id) ?? null)
                    : null
                  const isPendingInput =
                    msg.kind === 'needs_input' && linkedGoal?.status === 'needs_input'
                  const isResolvedInput = msg.kind === 'needs_input' && !isPendingInput
                  return (
                    <div
                      key={msg.id}
                      style={{
                        display: 'flex',
                        flexDirection: 'column',
                        alignItems: isUser ? 'flex-end' : 'flex-start',
                        gap: 4
                      }}
                    >
                      {!isUser && (
                        <div style={{ display: 'flex', alignItems: 'center', gap: 6, fontSize: 12 }}>
                          <strong>{selectedAgent.name}</strong>
                          {isPendingInput && (
                            <span
                              className="installed-badge"
                              style={{
                                background: 'rgba(245,158,11,0.18)',
                                color: 'var(--warn, #f59e0b)'
                              }}
                            >
                              Needs your input
                            </span>
                          )}
                          {isResolvedInput && (
                            <span className="installed-badge" style={{ opacity: 0.7 }}>
                              Input resolved
                            </span>
                          )}
                          {isProactive && msg.kind !== 'needs_input' && (
                            <span className="installed-badge">Proactive update</span>
                          )}
                        </div>
                      )}

                      {msg.tool_events.length > 0 && (
                        <div style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
                          {msg.tool_events.map((ev, i) => (
                            <div
                              key={`${msg.id}-tool-${i}`}
                              style={{
                                display: 'inline-flex',
                                alignItems: 'center',
                                gap: 5,
                                fontSize: 12,
                                padding: '4px 8px',
                                borderRadius: 6,
                                background: 'var(--bg-subtle, rgba(127,127,127,0.12))'
                              }}
                            >
                              {ev.ok ? <CheckCircle2 size={13} /> : <XCircle size={13} />}
                              <span>{ev.summary}</span>
                            </div>
                          ))}
                        </div>
                      )}

                      <div
                        style={{
                          maxWidth: '82%',
                          padding: '10px 13px',
                          borderRadius: 12,
                          whiteSpace: 'pre-wrap',
                          fontSize: 14,
                          lineHeight: 1.5,
                          background: isUser
                            ? 'color-mix(in srgb, var(--accent) 18%, transparent)'
                            : isPendingInput
                              ? 'rgba(245,158,11,0.1)'
                              : isProactive
                                ? 'color-mix(in srgb, var(--accent) 9%, transparent)'
                                : 'var(--bg-subtle, rgba(127,127,127,0.1))',
                          border: isPendingInput
                            ? '1px solid var(--warn, #f59e0b)'
                            : isResolvedInput
                              ? '1px solid var(--border, rgba(127,127,127,0.25))'
                              : isProactive
                                ? '1px solid var(--accent)'
                                : '1px solid transparent'
                        }}
                      >
                        {msg.content}
                      </div>

                      {isPendingInput && linkedGoal && (
                        <div style={{ display: 'flex', flexDirection: 'column', gap: 6, maxWidth: '82%' }}>
                          <div style={{ display: 'flex', flexWrap: 'wrap', gap: 6 }}>
                            <button
                              type="button"
                              className="primary-action"
                              disabled={busy !== null}
                              onClick={() => {
                                setRespondingMsgId(respondingMsgId === msg.id ? null : msg.id)
                                setRespondingNote(linkedGoal.steering_note ?? '')
                              }}
                            >
                              {respondingMsgId === msg.id ? 'Cancel' : 'Respond & resume'}
                            </button>
                            <button
                              type="button"
                              className="chip-button"
                              disabled={busy !== null}
                              onClick={() =>
                                void mutate(`resume-run-${linkedGoal.id}`, async () => {
                                  await updatePersistentGoal(linkedGoal.id, { status: 'active' })
                                  await runPersistentGoal(linkedGoal.id)
                                  await loadMessages(selectedAgent.id, true)
                                })
                              }
                            >
                              Resume &amp; run now
                            </button>
                            <button
                              type="button"
                              className="chip-button subtle"
                              onClick={() => setPane('settings')}
                            >
                              Open settings
                            </button>
                          </div>
                          {respondingMsgId === msg.id && (
                            <div style={{ display: 'flex', gap: 6 }}>
                              <input
                                style={{ flex: 1, minWidth: 220 }}
                                placeholder="Reply to resume this task…"
                                value={respondingNote}
                                onChange={(e) => setRespondingNote(e.target.value)}
                                onKeyDown={(e) => {
                                  if (e.key === 'Enter' && respondingNote.trim()) {
                                    e.preventDefault()
                                    void mutate(`respond-${linkedGoal.id}`, async () => {
                                      await steerPersistentGoal(linkedGoal.id, respondingNote.trim())
                                      setRespondingMsgId(null)
                                      setRespondingNote('')
                                      setNotice(`Resumed ${linkedGoal.title} with your response.`)
                                    })
                                  }
                                }}
                              />
                              <button
                                type="button"
                                className="primary-action"
                                disabled={!respondingNote.trim() || busy !== null}
                                onClick={() =>
                                  void mutate(`respond-${linkedGoal.id}`, async () => {
                                    await steerPersistentGoal(linkedGoal.id, respondingNote.trim())
                                    setRespondingMsgId(null)
                                    setRespondingNote('')
                                    setNotice(`Resumed ${linkedGoal.title} with your response.`)
                                  })
                                }
                              >
                                Send &amp; resume
                              </button>
                            </div>
                          )}
                        </div>
                      )}

                      <small className="model-help" style={{ fontSize: 11 }}>
                        {[msg.model, formatLocalTimestamp(msg.created_at_ms)]
                          .filter(Boolean)
                          .join(' · ')}
                      </small>
                    </div>
                  )
                })}

                {sending && (
                  <div style={{ display: 'flex', flexDirection: 'column', alignItems: 'flex-start', gap: 6 }}>
                    <small className="model-help">
                      <strong>{selectedAgent.name}</strong> is replying…
                    </small>
                    {streamingTools.map((ev, i) => (
                      <div
                        key={`live-tool-${i}`}
                        style={{
                          display: 'inline-flex',
                          alignItems: 'center',
                          gap: 5,
                          fontSize: 12,
                          padding: '4px 8px',
                          borderRadius: 6,
                          background: 'var(--bg-subtle, rgba(127,127,127,0.12))'
                        }}
                      >
                        {ev.ok ? <CheckCircle2 size={13} /> : <XCircle size={13} />}
                        <span>{ev.summary}</span>
                      </div>
                    ))}
                    {streamingText && (
                      <div
                        style={{
                          maxWidth: '82%',
                          padding: '10px 13px',
                          borderRadius: 12,
                          whiteSpace: 'pre-wrap',
                          fontSize: 14,
                          lineHeight: 1.5,
                          background: 'var(--bg-subtle, rgba(127,127,127,0.1))'
                        }}
                      >
                        {streamingText}
                      </div>
                    )}
                  </div>
                )}
                <div ref={chatEndRef} />
              </>
            )}
          </div>

          {/* Chat Composer */}
          <form
            style={{
              display: 'flex',
              alignItems: 'flex-end',
              gap: 10,
              padding: '12px 18px',
              borderTop: '1px solid var(--border, rgba(127,127,127,0.2))',
              flexShrink: 0,
              maxWidth: 860,
              width: '100%',
              margin: '0 auto'
            }}
            onSubmit={(e) => {
              e.preventDefault()
              void sendMessage(selectedAgent)
            }}
          >
            <textarea
              rows={1}
              style={{ flex: 1, resize: 'none', padding: '10px 12px', borderRadius: 10 }}
              placeholder={`Message ${selectedAgent.name}… (ask to add, modify, or remove tasks)`}
              value={draft}
              onChange={(e) => setDraft(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === 'Enter' && !e.shiftKey) {
                  e.preventDefault()
                  void sendMessage(selectedAgent)
                }
              }}
            />
            {sending ? (
              <button
                type="button"
                className="chip-button danger-hover"
                onClick={() => abortRef.current?.abort()}
              >
                <Square size={14} /> Stop
              </button>
            ) : (
              <button
                type="submit"
                className="primary-action"
                disabled={!draft.trim()}
              >
                <Send size={14} /> Send
              </button>
            )}
          </form>
        </>
      )}

      {/* Tasks Pane */}
      {pane === 'tasks' && (
        <div
          className="chat"
          style={{
            flex: 1,
            overflowY: 'auto',
            padding: 24,
            maxWidth: 860,
            width: '100%',
            margin: '0 auto'
          }}
        >
          {notice && (
            <p className="model-help" style={{ marginTop: 0 }}>
              {notice}
            </p>
          )}
          <div className="settings-group">
            <div
              className="runtime-actions"
              style={{ justifyContent: 'space-between', alignItems: 'center', marginBottom: 8 }}
            >
              <div className="section-label" style={{ margin: 0 }}>
                Tasks ({goals.length})
              </div>
              <button
                type="button"
                className="chip-button"
                onClick={() => setAddingGoal((open) => !open)}
              >
                <Plus size={13} /> {addingGoal ? 'Close' : 'Add task'}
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
                  <span>Review cadence</span>
                  <select
                    value={goalCadence}
                    onChange={(e) => setGoalCadence(Number(e.target.value) || DEFAULT_CADENCE_MINUTES)}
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
                    placeholder="What should this Zot monitor or prepare?"
                    onChange={(e) => setGoalInstructions(e.target.value)}
                  />
                </label>
                <label className="span-2">
                  <span>Success criteria (optional)</span>
                  <input
                    value={goalCriteria}
                    placeholder="What should trigger an update? For example, a new stable release"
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
                    Add task
                  </button>
                </div>
              </div>
            )}

            {goals.length === 0 ? (
              <p className="model-help" style={{ margin: 0 }}>
                No ongoing tasks assigned yet. Add one here, or ask {selectedAgent.name} in Chat to
                add one for itself.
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
                        <small className="model-help">
                          Every {formatCadence(goal.cadence_minutes)}
                          {goal.status === 'active' && goal.next_review_at_ms != null &&
                            (goal.next_review_at_ms <= Date.now()
                              ? ' · Review due'
                              : ` · Next review ${formatLocalTimestamp(goal.next_review_at_ms)}`)}
                        </small>
                      </div>
                      <div style={{ display: 'flex', gap: 6 }}>
                        <button
                          type="button"
                          className={
                            goal.status === 'needs_input' ? 'primary-action' : 'chip-button subtle'
                          }
                          onClick={() => {
                            setSteeringId(steeringId === goal.id ? null : goal.id)
                            setSteeringNote(goal.steering_note ?? '')
                          }}
                        >
                          {goal.status === 'needs_input' ? 'Respond & resume' : 'Steer'}
                        </button>
                        <button
                          type="button"
                          className="chip-button"
                          disabled={busy !== null}
                          onClick={() =>
                            void mutate(`run-goal-${goal.id}`, async () => {
                              const res = await runPersistentGoal(goal.id)
                              setNotice(res.summary)
                              await loadMessages(selectedAgent.id, false)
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
                                status:
                                  goal.status === 'paused' || goal.status === 'needs_input'
                                    ? 'active'
                                    : 'paused'
                              })
                            })
                          }
                        >
                          {goal.status === 'paused' || goal.status === 'needs_input'
                            ? 'Resume'
                            : 'Pause'}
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

          <div className="settings-group" style={{ marginTop: 14 }}>
            <div
              className="runtime-actions"
              style={{ justifyContent: 'space-between', alignItems: 'center', marginBottom: 8 }}
            >
              <div className="section-label" style={{ margin: 0 }}>
                Background activity
              </div>
              <label className="model-help">
                <input
                  type="checkbox"
                  checked={showQuietReviews}
                  onChange={(event) => setShowQuietReviews(event.target.checked)}
                /> Show quiet checks
              </label>
              <button type="button" className="chip-button subtle" onClick={() => void reload()}>
                <RefreshCw size={13} /> Refresh
              </button>
            </div>
            {entries.length === 0 ? (
              <p className="model-help" style={{ margin: 0 }}>
                No recent activity to show.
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
                          formatLocalTimestamp(entry.created_at)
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
      )}

      {/* Settings Pane */}
      {pane === 'settings' && (
        <div
          className="chat"
          style={{
            flex: 1,
            overflowY: 'auto',
            padding: 24,
            maxWidth: 860,
            width: '100%',
            margin: '0 auto'
          }}
        >
          {notice && (
            <p className="model-help" style={{ marginTop: 0 }}>
              {notice}
            </p>
          )}
          <div className="settings-group">
            <div className="section-label">Identity &amp; model</div>
            <div style={{ display: 'flex', alignItems: 'center', gap: 8, marginBottom: 12 }}>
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
                  <span>
                    Name: <strong>{selectedAgent.name}</strong>
                  </span>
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
                </>
              )}
            </div>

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
                  rows={3}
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
              style={{ justifyContent: 'space-between', alignItems: 'center', marginTop: 12 }}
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
                      use_shared_memory: editSharedMemory,
                      allowed_tools: editAllowedTools
                    })
                    setNotice(`Saved ${selectedAgent.name} settings.`)
                  })
                }
              >
                Save changes
              </button>
            </div>
          </div>

          <div className="settings-group" style={{ marginTop: 14 }}>
            <div
              className="runtime-actions"
              style={{ justifyContent: 'space-between', alignItems: 'center', marginBottom: 8 }}
            >
              <div className="section-label" style={{ margin: 0 }}>
                Allowed tools ({editAllowedTools.length})
              </div>
              <div style={{ display: 'flex', gap: 6 }}>
                <button
                  type="button"
                  className="chip-button"
                  disabled={busy !== null}
                  onClick={() => {
                    const merged = Array.from(new Set([...editAllowedTools, ...DEFAULT_ZOT_TOOLS])).sort()
                    setEditAllowedTools(merged)
                    void mutate('enable-web-tools', async () => {
                      await updatePersistentAgent(selectedAgent.id, { allowed_tools: merged })
                      setNotice(`Enabled web search & fetch for ${selectedAgent.name}.`)
                    })
                  }}
                >
                  Enable web access
                </button>
                {editAllowedTools.length > 0 && (
                  <button
                    type="button"
                    className="chip-button subtle"
                    disabled={busy !== null}
                    onClick={() => {
                      setEditAllowedTools([])
                      void mutate('clear-tools', async () => {
                        await updatePersistentAgent(selectedAgent.id, { allowed_tools: [] })
                      })
                    }}
                  >
                    Clear all
                  </button>
                )}
              </div>
            </div>
            <p className="model-help" style={{ marginTop: 0 }}>
              Tools {selectedAgent.name} may call during chat and background task reviews (in
              addition to its own task management tools).
            </p>
            {availableTools.length === 0 ? (
              <p className="model-help" style={{ margin: 0 }}>
                No host tools reported by {overview.host_name}.
              </p>
            ) : (
              <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
                {availableTools.map((tool) => {
                  const checked = editAllowedTools.includes(tool.name)
                  return (
                    <label key={tool.name} className="settings-toggle">
                      <input
                        type="checkbox"
                        checked={checked}
                        disabled={busy !== null}
                        onChange={(e) => {
                          const next = e.target.checked
                            ? Array.from(new Set([...editAllowedTools, tool.name])).sort()
                            : editAllowedTools.filter((t) => t !== tool.name)
                          setEditAllowedTools(next)
                          void mutate(`tool-${tool.name}`, async () => {
                            await updatePersistentAgent(selectedAgent.id, { allowed_tools: next })
                          })
                        }}
                      />
                      <span>
                        <strong>{tool.title || tool.name}</strong>{' '}
                        {tool.network && <span className="installed-badge">Web</span>}{' '}
                        {tool.source === 'mcp' && (
                          <span className="installed-badge">
                            MCP · {tool.server_name || 'server'}
                          </span>
                        )}
                        {tool.description && <small>{tool.description}</small>}
                      </span>
                    </label>
                  )
                })}
              </div>
            )}
          </div>

          <div className="settings-group" style={{ marginTop: 14 }}>
            <div className="section-label">Lifecycle &amp; host controls</div>
            <div className="runtime-actions" style={{ flexWrap: 'wrap', gap: 8 }}>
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
                    <Pause size={13} /> Pause {selectedAgent.name}
                  </>
                ) : (
                  <>
                    <Play size={13} /> Resume {selectedAgent.name}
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
                  Retire {selectedAgent.name}
                </button>
              )}
              <button
                type="button"
                className="chip-button subtle danger-hover"
                disabled={busy !== null}
                onClick={() =>
                  void mutate('clear-chat', async () => {
                    await clearZotMessages(selectedAgent.id)
                    setMessages([])
                    setNotice(`Cleared chat history with ${selectedAgent.name}.`)
                  })
                }
              >
                <Trash2 size={13} /> Clear chat history
              </button>
              <button
                type="button"
                className="chip-button subtle"
                onClick={() => props.onOpenManage('automations')}
              >
                <SlidersHorizontal size={13} /> Host Automations &amp; Resource Policy
              </button>
            </div>
          </div>
        </div>
      )}
    </div>
  )
}
