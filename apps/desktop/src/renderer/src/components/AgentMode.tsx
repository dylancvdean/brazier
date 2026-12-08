import {
  AlertTriangle,
  Bot,
  Check,
  ChevronDown,
  FolderOpen,
  GitBranch,
  Layers,
  LoaderCircle,
  Lock,
  ShieldAlert,
  ShieldCheck,
  Terminal,
  Wrench,
  X
} from 'lucide-react'
import { createBottomFollower } from '../stickToBottom'
import { AgentWorkerBanner } from './AgentWorkerBanner'
import { useCallback, useEffect, useId, useMemo, useRef, useState } from 'react'

import type {
  AgentApproval,
  AgentEvent,
  AgentMessage,
  AgentPermissionMode,
  AgentRunSummary,
  ExecutionLocation,
  SandboxDescription,
  ToolExecutionRecord
} from '../../../agent/core/types'
import type { WorkerMessage } from '../../../agent/core/protocol'
import {
  agentRunWasInterrupted,
  applyAgentWorktree,
  createAgentSession,
  decideAgentApproval,
  deleteAgentSession,
  fetchAgentArtifact,
  fetchAgentCapabilities,
  fetchAgentPreference,
  fetchAgentSession,
  fetchAgentTools,
  fetchAgentWorktreeStatus,
  fetchAgentWorkspacePrompt,
  listAgentSessions,
  markAgentRunInterrupted,
  sandboxBadge,
  saveAgentWorkspacePrompt,
  updateAgentSession,
  validateAgentWorkspace,
  type AgentCapabilities,
  type AgentPromptComponent,
  type AgentSessionSummary,
  type AgentToolCatalogEntry,
  type AgentWorktreeStatus
} from '../agentApi'
import { prefillProgressLabel, type LocalModel, type PrefillProgress } from '../api'
import { AGENT_SLASH_SUGGESTIONS } from '../composerCompletions'
import { useDialogOverlay } from '../hooks/useDialogOverlay'
import { isComputerUseModel, modelDisplayName } from '../model-utils'
import { agentComputerWithoutAsking } from '../agentComputerUse'
import { InlineCode } from './InlineCode'
import { Markdown } from './Markdown'
import { ReasoningDisclosure } from './ReasoningDisclosure'
import { ToolsMenu } from './ToolsMenu'
import { agentHostProfile, daemonPathLabel, useConnectionProfile } from '../connectionProfile'
import { assertDaemonMutationAllowed } from '../daemonAvailability'
import { errorText } from '../errorText'

/**
 * What the shared composer needs to drive a run. Agent mode has no input of its
 * own: the one composer at the bottom of the window serves every mode, so this
 * is how the agent's submit, stop, and readiness reach it.
 */
/** Whether a message sent mid-run waits its turn or stops the running one. */
export type AgentSendMode = 'queue' | 'interrupt'

export type AgentComposerControls = {
  send: (text: string, mode?: AgentSendMode) => Promise<void>
  stop: () => Promise<void>
  running: boolean
  /** Empty when a run can start; otherwise why it cannot. */
  blockedReason: string
  placeholder: string
  /** Runtime-specific prompt words that the shared shell can complete. */
  suggestions?: Array<{ value: string; description: string }>
}

/**
 * Session list for the app sidebar while Agent mode is active. Replaces the
 * conversation list so tasks live where chats normally do, grouped by folder.
 */
export type AgentSidebarControls = {
  sessions: AgentSessionSummary[]
  activeId: string | null
  select: (id: string) => void
  remove: (id: string) => void
  newTask: () => void
}

type Props = {
  /** Chat model chosen in the top bar; the agent uses the same picker. */
  modelId: string
  models: LocalModel[]
  /** Publish the controls upward; called with null when Agent mode unmounts. */
  onComposerChange?: (controls: AgentComposerControls | null) => void
  /** Publish the session list for the app sidebar; null on unmount. */
  onSidebarChange?: (controls: AgentSidebarControls | null) => void
  /** Put a suggested task into the shared composer for the user to edit. */
  onSuggestPrompt?: (text: string) => void
  /**
   * Bind the selected agent session to the open conversation, so voice and text
   * turns in that conversation reach this session instead of opening their own.
   * Null unbinds.
   */
  onSessionBound?: (agentSessionId: string | null) => void | Promise<void>
  /** Route the turn through the shared coordinator so voice and this view cannot double-run. */
  onSubmitTurn?: (text: string, options?: { interrupt?: boolean }) => Promise<string | null>
  onCancelTurn?: () => Promise<void>
  /** Drop follow-ups that are waiting behind the running turn. */
  onClearQueue?: () => Promise<void>
  onOpenModelMenu?: () => void
  onError: (message: string | null) => void
}

/** One row of the activity timeline. */
type SubagentActivity = {
  id: string
  tool?: string
  args?: Record<string, unknown>
  status: 'running' | 'completed' | 'failed' | 'denied' | 'awaiting-approval'
  detail?: string
  environment?: 'sandbox' | 'host'
}

type TimelineEntry = {
  toolCallId: string
  tool: string
  args: Record<string, unknown>
  environment: 'sandbox' | 'host'
  status: 'running' | 'reviewing' | 'awaiting-approval' | 'completed' | 'failed' | 'denied'
  /** Set while "Approve for me" is checking or has allowed this call. */
  reviewNote?: string
  sandbox?: SandboxDescription
  output?: string
  error?: string
  exitCode?: number | null
  changedPaths?: string[]
  truncated?: boolean
  artifactId?: string
  durationMs?: number
  executionLocation?: ExecutionLocation
  decidedByClientId?: string
  /** When the tool call started, for interleaving with messages. */
  timestamp: string
  /** Set when this row tracks a `spawn_subagent` child. */
  subagent?: {
    childSessionId: string
    model: string
    status: 'running' | 'completed' | 'failed' | 'cancelled'
    prompt: string
    activity: SubagentActivity[]
  }
}

/**
 * Per-workspace memory of whether the last task ran in an isolated worktree or
 * in the folder itself. Keyed by the source workspace path.
 */
const WORKTREE_PREFERENCE_KEY = 'brazier.agent.worktreePreference:'

function preferredWorktree(path: string | null | undefined, isGit: boolean): boolean {
  if (!path || !isGit) return false
  try {
    const stored = window.localStorage.getItem(WORKTREE_PREFERENCE_KEY + path)
    if (stored === 'worktree') return true
    if (stored === 'folder') return false
  } catch {
    // Storage unavailable: fall back to isolation.
  }
  return true
}

function rememberWorktreePreference(path: string, worktree: boolean): void {
  try {
    window.localStorage.setItem(WORKTREE_PREFERENCE_KEY + path, worktree ? 'worktree' : 'folder')
  } catch {
    // Ignore quota / privacy mode failures.
  }
}

/** Remembers which agent task was open across Agent ↔ Chat mode switches. */
const LAST_AGENT_SESSION_KEY = 'brazier.agent.lastSessionId'

const PERMISSION_LABELS: Record<AgentPermissionMode, { title: string; detail: string }> = {
  ask: {
    title: 'Ask first',
    detail: 'Approve writes, commands, network use, and anything outside the workspace.'
  },
  'approve-for-me': {
    title: 'Approve for me',
    detail:
      "The task's model approves sandboxed actions that stay within your instructions. Host and destructive actions still ask you."
  },
  'sandbox-only': {
    title: 'Sandbox only',
    detail: 'Sandboxed work runs without prompts. Host access is refused outright.'
  },
  'skip-permissions': {
    title: 'Skip permissions',
    detail: 'No prompts for sandboxed work. Host actions still need the separate opt-in.'
  }
}

function reviewNoteFor(event: Extract<AgentEvent, { type: 'approval-reviewed' }>): string {
  if (event.phase === 'started') return 'Checking against your instructions…'
  if (event.phase === 'approved') {
    return event.reason ? `Approved for you: ${event.reason}` : 'Approved for you'
  }
  return event.reason ?? 'Needs your approval'
}

function shortPath(path: string | null | undefined): string {
  if (!path) return 'No workspace'
  const parts = path.split('/').filter(Boolean)
  return parts.length <= 2 ? path : `…/${parts.slice(-2).join('/')}`
}

/**
 * Directory a session belongs under in the sidebar. Worktree sessions group
 * with their source checkout so every task for a project sits together.
 */
export function sessionDirectory(session: AgentSessionSummary): string {
  return (
    session.runtime_metadata?.worktree?.source_path ??
    session.workspace_path ??
    ''
  )
}

export type AgentSessionGroup = {
  path: string
  label: string
  sessions: AgentSessionSummary[]
}

/** Group sessions by project directory, newest activity first. */
export function groupAgentSessionsByDirectory(
  sessions: AgentSessionSummary[]
): AgentSessionGroup[] {
  const buckets = new Map<string, AgentSessionSummary[]>()
  for (const session of sessions) {
    const key = sessionDirectory(session)
    const list = buckets.get(key)
    if (list) list.push(session)
    else buckets.set(key, [session])
  }
  const groups: AgentSessionGroup[] = [...buckets.entries()].map(([path, entries]) => ({
    path,
    label: shortPath(path || null),
    sessions: [...entries].sort((a, b) => b.updated_at.localeCompare(a.updated_at))
  }))
  groups.sort((a, b) => {
    const aLatest = a.sessions[0]?.updated_at ?? ''
    const bLatest = b.sessions[0]?.updated_at ?? ''
    return bLatest.localeCompare(aLatest)
  })
  return groups
}

function argsPreview(tool: string, args: Record<string, unknown>): string {
  if (tool === 'spawn_subagent') {
    if (typeof args.prompt === 'string') {
      const prompt = args.prompt.trim()
      return prompt.length > 80 ? `${prompt.slice(0, 80)}…` : prompt
    }
    if (Array.isArray(args.prompts) && args.prompts.length > 0) {
      return `${args.prompts.length} tasks`
    }
  }
  if (typeof args.command === 'string') return args.command
  if (typeof args.path === 'string') return args.path
  if (typeof args.from === 'string' && typeof args.to === 'string') {
    return `${args.from} → ${args.to}`
  }
  if (typeof args.query === 'string') return `“${args.query}”`
  if (typeof args.process_id === 'string') return args.process_id
  const json = JSON.stringify(args)
  return json === '{}' ? tool : json.slice(0, 120)
}

function activityPreview(activity: SubagentActivity): string {
  if (activity.tool && activity.args) {
    return `${activity.tool} · ${argsPreview(activity.tool, activity.args)}`
  }
  if (activity.tool) return activity.tool
  if (activity.detail) {
    return activity.detail.length > 100 ? `${activity.detail.slice(0, 100)}…` : activity.detail
  }
  return activity.status
}

/** Timeline rows rebuilt from what the daemon persisted, for a restored session. */
function timelineFromRecords(records: ToolExecutionRecord[]): TimelineEntry[] {
  return records.map((record) => ({
    toolCallId: record.tool_call_id ?? record.id,
    tool: record.tool,
    args: record.arguments ?? {},
    environment: record.environment === 'host' ? 'host' : 'sandbox',
    status:
      record.status === 'completed'
        ? 'completed'
        : record.status === 'denied'
          ? 'denied'
          : record.status === 'awaiting-approval'
            ? 'awaiting-approval'
            : 'failed',
    sandbox: record.sandbox,
    output: record.output_preview,
    error: record.error ?? undefined,
    exitCode: record.exit_code ?? null,
    changedPaths: record.changed_paths ?? [],
    truncated: record.truncated,
    artifactId: record.artifact_id,
    durationMs: record.duration_ms,
    executionLocation: record.execution_location,
    decidedByClientId: record.decided_by_client_id,
    timestamp: record.created_at
  }))
}

/** A single row in the interleaved transcript: either a message or a tool call. */
type TranscriptRow =
  | { kind: 'message'; message: AgentMessage; index: number }
  | { kind: 'tool'; entry: TimelineEntry; index: number }

/**
 * Visible assistant text. Empty tool-only turns and the literal "null" that
 * weak models (or a null text part coerced through String) sometimes produce
 * are treated as blank so they do not render as a bubble.
 */
function displayableAssistantText(text: unknown): string {
  if (typeof text !== 'string') return ''
  const trimmed = text.trim()
  if (!trimmed || trimmed === 'null' || trimmed === 'undefined') return ''
  return text
}

/** Whether a committed message should appear in the transcript UI. */
function shouldShowMessage(message: AgentMessage): boolean {
  if (message.role === 'tool') return false
  if (message.role === 'assistant') {
    const text = displayableAssistantText(message.text)
    const reasoning = message.reasoning?.trim()
    const error = message.error?.trim()
    // Tool-only turns: the timeline row already shows the call.
    return Boolean(text || reasoning || error)
  }
  return true
}

/**
 * Merge committed messages and tool-call timeline entries into a single
 * timestamp-ordered list, so tool calls appear between the messages they
 * happened during rather than stacked at the bottom.
 *
 * Tool-role messages and empty assistant tool-only turns are omitted: their
 * details are shown by the matching timeline entry instead. Equal timestamps
 * keep messages before tools, then fall back to original index so the order
 * stays stable.
 */
function buildTranscriptRows(messages: AgentMessage[], timeline: TimelineEntry[]): TranscriptRow[] {
  const rows: TranscriptRow[] = []
  for (const [index, message] of messages.entries()) {
    if (!shouldShowMessage(message)) continue
    rows.push({ kind: 'message', message, index })
  }
  for (const [index, entry] of timeline.entries()) {
    rows.push({ kind: 'tool', entry, index })
  }
  rows.sort((a, b) => {
    const ta = a.kind === 'message' ? a.message.timestamp : a.entry.timestamp
    const tb = b.kind === 'message' ? b.message.timestamp : b.entry.timestamp
    const byTime = ta.localeCompare(tb)
    if (byTime !== 0) return byTime
    // Same instant: show the assistant/user text that introduced a tool before
    // the tool row itself.
    if (a.kind !== b.kind) return a.kind === 'message' ? -1 : 1
    return a.index - b.index
  })
  return rows
}

/** Worktree metadata stored on the session, when confinement is active. */
function sessionWorktree(
  session: AgentSessionSummary | null
): { source_path: string; path: string; branch: string } | null {
  return session?.runtime_metadata?.worktree ?? null
}

function describeWorktreeStatus(status: AgentWorktreeStatus): string {
  const lines = [
    `Worktree: ${status.path}`,
    `Branch: ${status.branch} (kept after cleanup)`,
    `Source: ${status.source_path}`
  ]
  if (!status.exists) {
    lines.push('The worktree directory is already gone.')
  } else if (status.has_discardable_changes) {
    lines.push(
      'It has uncommitted changes that have not been applied to the source checkout. Removing it discards those changes.'
    )
  } else if (status.dirty) {
    lines.push(
      'It has local changes that already match the last apply to the source checkout.'
    )
  } else if (status.ahead_of_source) {
    lines.push(
      'It has commits not yet applied to the source checkout. Those commits stay on the branch.'
    )
  } else {
    lines.push('It is clean and already applied to the source checkout.')
  }
  return lines.join('\n')
}

type ConfirmPromptOptions = {
  title: string
  detail: string
  confirmLabel: string
  danger?: boolean
}

/**
 * Ask before deleting a task or turning confinement off. Returns whether to
 * proceed, and whether the user accepted discarding unapplied work.
 */
async function confirmWorktreeCleanup(
  sessionId: string,
  action: 'delete' | 'unconfine',
  title: string,
  askConfirm: (options: ConfirmPromptOptions) => Promise<boolean>
): Promise<{ proceed: boolean; discardUnapplied: boolean }> {
  let status: AgentWorktreeStatus | null = null
  try {
    status = await fetchAgentWorktreeStatus(sessionId)
  } catch {
    status = null
  }
  if (!status) {
    const proceed = await askConfirm({
      title:
        action === 'delete'
          ? `Delete task “${title}”?`
          : `Stop isolating task “${title}”?`,
      detail:
        action === 'delete'
          ? 'This cannot be undone.'
          : 'The worktree could not be inspected; uncommitted unapplied changes will not be discarded automatically.',
      confirmLabel: action === 'delete' ? 'Delete task' : 'Remove worktree',
      danger: true
    })
    return { proceed, discardUnapplied: false }
  }
  const verb =
    action === 'delete'
      ? `Delete task “${title}” and remove its worktree?`
      : 'Stop isolating this task and remove its worktree?'
  const proceed = await askConfirm({
    title: verb,
    detail: describeWorktreeStatus(status),
    confirmLabel: action === 'delete' ? 'Delete task' : 'Remove worktree',
    danger: true
  })
  if (!proceed) {
    return { proceed: false, discardUnapplied: false }
  }
  return {
    proceed: true,
    discardUnapplied: status.has_discardable_changes
  }
}

/**
 * Sandbox status, with the explanation its help cursor promises.
 *
 * The explanation is a real popover rather than a `title`: the badge answers a
 * question the user is right to ask before letting a model run commands, and a
 * native tooltip is too easy to miss to be the only answer.
 */
function capitalize(text: string): string {
  return text ? text[0].toUpperCase() + text.slice(1) : text
}

function SandboxBadge({
  sandbox
}: {
  sandbox: { isolated: boolean; backend: string; detail: string }
}): React.JSX.Element {
  const badge = sandboxBadge(sandbox)
  const tipId = useId()
  return (
    <span className="agent-sandbox-status">
      <span
        className={`agent-sandbox-badge ${badge.tone}`}
        tabIndex={0}
        aria-describedby={tipId}
        title={badge.detail}
      >
        {badge.tone === 'sandboxed' ? <ShieldCheck size={13} /> : <ShieldAlert size={13} />}
        {badge.label}
      </span>
      <span className="agent-sandbox-tip" role="tooltip" id={tipId}>
        <strong>
          {badge.tone === 'sandboxed'
            ? 'Commands the agent runs are confined by the operating system.'
            : 'Commands the agent runs are not confined by the operating system.'}
        </strong>
        <span>{badge.detail}</span>
        <span className="agent-sandbox-tip-note">
          {badge.tone === 'sandboxed'
            ? 'Anything reaching outside the workspace is treated as a host action and asks first.'
            : 'Every action is held for approval, and sandbox-only mode refuses to run at all.'}
        </span>
      </span>
    </span>
  )
}

function ApprovalCard({
  approval,
  onDecide,
  busy
}: {
  approval: AgentApproval
  onDecide: (
    approval: AgentApproval,
    decision: 'approve' | 'deny',
    scope?: 'once' | 'session',
    note?: string
  ) => void
  busy: boolean
}): React.JSX.Element {
  const [note, setNote] = useState('')
  const elevation = approval.elevation
  const computer = approval.tool === 'computer_use'
  const host = approval.environment === 'host' || elevation.requested_host_execution
  const paths = elevation.requested_filesystem_paths ?? []
  const location = approval.execution_location
  return (
    <div className={`agent-approval ${host ? 'host' : ''}`}>
      <div className="agent-approval-head">
        {host ? <ShieldAlert size={16} /> : <Lock size={16} />}
        <div>
          <strong>{approval.summary}</strong>
          <span>{elevation.reason}</span>
        </div>
      </div>
      <dl className="agent-approval-facts">
        <div>
          <dt>Tool</dt>
          <dd>
            {approval.tool} · {approval.risk}
          </dd>
        </div>
        <div>
          <dt>Environment</dt>
          <dd className={host ? 'warn' : ''}>
            {host ? 'Host — no sandbox, full user privileges' : `Sandbox · ${approval.sandbox.backend}`}
          </dd>
        </div>
        <div className="wide">
          <dt>Runs on</dt>
          <dd className="warn">
            {location.daemon_display_name} · {location.platform}/{location.arch} · daemon{' '}
            <code>{location.daemon_instance_id}</code>
          </dd>
        </div>
        {elevation.proposed_command && (
          <div className="wide">
            <dt>Command</dt>
            <dd>
              <code>{elevation.proposed_command}</code>
            </dd>
          </div>
        )}
        <div className="wide">
          <dt>Filesystem</dt>
          <dd className={paths.length > 0 ? 'warn' : ''}>
            {paths.length === 0
              ? 'Inside the workspace only'
              : paths
                  .map((entry) => `${entry.path}${entry.write ? ' (write)' : ' (read)'}`)
                  .join(', ')}
          </dd>
        </div>
        <div>
          <dt>Network</dt>
          <dd className={elevation.requested_network_access ? 'warn' : ''}>
            {elevation.requested_network_access ? 'Outbound access requested' : 'Blocked'}
          </dd>
        </div>
        <div>
          <dt>Host execution</dt>
          <dd className={elevation.requested_host_execution ? 'warn' : ''}>
            {elevation.requested_host_execution ? 'Yes' : 'No'}
          </dd>
        </div>
      </dl>
      {!approval.sandbox.isolated && (
        <p className="agent-approval-caveat">
          <AlertTriangle size={13} /> {approval.sandbox.detail}
        </p>
      )}
      <input
        className="agent-approval-note"
        placeholder="Optional note for the agent (shown when you deny)…"
        value={note}
        onChange={(event) => setNote(event.target.value)}
      />
      <div className="agent-approval-actions">
        <button
          type="button"
          className="agent-deny"
          disabled={busy}
          onClick={() => onDecide(approval, 'deny', undefined, note.trim() || undefined)}
        >
          <X size={14} /> Deny
        </button>
        {approval.allow_session_scope && (
          <button
            type="button"
            className="agent-approve-session"
            disabled={busy}
            onClick={() => onDecide(approval, 'approve', 'session')}
            title={
              computer
                ? 'Allow every computer use action for the rest of this task'
                : `Allow ${approval.scope_key} for the rest of this session`
            }
          >
            {computer ? 'Allow for this session' : 'Allow for session'}
          </button>
        )}
        <button
          type="button"
          className="agent-approve"
          disabled={busy}
          onClick={() => onDecide(approval, 'approve', 'once')}
        >
          <Check size={14} /> {computer ? 'Allow this action' : 'Allow once'}
        </button>
      </div>
    </div>
  )
}

function TimelineRow({
  entry,
  onShowFull
}: {
  entry: TimelineEntry
  onShowFull: (artifactId: string) => void
}): React.JSX.Element {
  const statusLabel =
    entry.subagent
      ? entry.subagent.status === 'running'
        ? 'running'
        : entry.subagent.status
      : entry.status === 'running'
        ? 'running'
        : entry.status === 'reviewing'
        ? 'checking your instructions'
        : entry.status === 'awaiting-approval'
          ? 'waiting for you'
          : entry.status === 'denied'
            ? 'refused'
            : entry.status
  const title = entry.subagent
    ? `Subagent · ${shortModelLabel(entry.subagent.model)}`
    : entry.tool
  const preview = entry.subagent
    ? entry.subagent.prompt.length > 80
      ? `${entry.subagent.prompt.slice(0, 80)}…`
      : entry.subagent.prompt
    : argsPreview(entry.tool, entry.args)
  return (
    <details className={`agent-tool ${entry.status}${entry.subagent ? ' agent-tool-subagent' : ''}`}>
      <summary>
        {entry.status === 'running' ||
        entry.status === 'reviewing' ||
        entry.subagent?.status === 'running' ? (
          <LoaderCircle className="spin" size={13} />
        ) : entry.status === 'awaiting-approval' ? (
          <Lock size={13} />
        ) : entry.status === 'completed' || entry.subagent?.status === 'completed' ? (
          <Check size={13} />
        ) : (
          <X size={13} />
        )}
        <strong>{title}</strong>
        <span className="agent-tool-args">{preview}</span>
        <span className={`agent-env ${entry.environment}`}>
          {entry.environment === 'host' ? 'host' : 'sandbox'}
        </span>
        <span className="agent-tool-status">{statusLabel}</span>
        {entry.reviewNote ? <span className="agent-tool-review">{entry.reviewNote}</span> : null}
      </summary>
      <div className="agent-tool-body">
        {entry.subagent && entry.subagent.activity.length > 0 ? (
          <ul className="agent-subagent-activity">
            {entry.subagent.activity.map((item) => (
              <li key={item.id} className={`agent-subagent-activity-item ${item.status}`}>
                <span className="agent-subagent-activity-status">{item.status}</span>
                <span className="agent-subagent-activity-preview">{activityPreview(item)}</span>
                {item.detail && item.tool ? (
                  <pre className="agent-subagent-activity-detail">{item.detail}</pre>
                ) : null}
              </li>
            ))}
          </ul>
        ) : null}
        {entry.sandbox && !entry.sandbox.isolated && entry.status !== 'awaiting-approval' && (
          <p className="agent-tool-caveat">
            <AlertTriangle size={12} /> Ran without OS isolation. {entry.sandbox.detail}
          </p>
        )}
        {entry.changedPaths && entry.changedPaths.length > 0 && (
          <p className="agent-tool-changed">Changed: {entry.changedPaths.join(', ')}</p>
        )}
        {entry.executionLocation ? (
          <p className="agent-tool-location">
            Ran on {entry.executionLocation.daemon_display_name} ·{' '}
            {entry.executionLocation.platform}/{entry.executionLocation.arch} · daemon{' '}
            <code>{entry.executionLocation.daemon_instance_id}</code>
            {entry.decidedByClientId ? ` · approved by ${entry.decidedByClientId}` : ''}
          </p>
        ) : null}
        <pre>{entry.error ?? entry.output ?? (entry.subagent ? '(working…)' : '(no output yet)')}</pre>
        {entry.truncated && entry.artifactId && (
          <button type="button" onClick={() => onShowFull(entry.artifactId!)}>
            Show full output
          </button>
        )}
        <div className="agent-tool-meta">
          {typeof entry.exitCode === 'number' && <span>exit {entry.exitCode}</span>}
          {typeof entry.durationMs === 'number' && <span>{entry.durationMs} ms</span>}
        </div>
      </div>
    </details>
  )
}

function shortModelLabel(modelId: string): string {
  const leaf = modelId.split('/').at(-1) ?? modelId
  return leaf.length > 28 ? `${leaf.slice(0, 28)}…` : leaf
}

export function AgentMode(props: Props): React.JSX.Element {
  // Paths, pickers and the file manager follow the machine that runs the agent.
  const connectionProfile = agentHostProfile(useConnectionProfile())
  const lastAgentSessionKey = `${LAST_AGENT_SESSION_KEY}.${encodeURIComponent(connectionProfile.id)}`
  const { onError, onSessionBound } = props
  const [capabilities, setCapabilities] = useState<AgentCapabilities | null>(null)
  const [defaultRuntimeId, setDefaultRuntimeId] = useState('simple')
  const [tools, setTools] = useState<AgentToolCatalogEntry[]>([])
  const [sessions, setSessions] = useState<AgentSessionSummary[]>([])
  const [session, setSession] = useState<AgentSessionSummary | null>(null)
  const [messages, setMessages] = useState<AgentMessage[]>([])
  const [timeline, setTimeline] = useState<TimelineEntry[]>([])
  const [approvals, setApprovals] = useState<AgentApproval[]>([])
  const [grants, setGrants] = useState<string[]>([])
  const [streaming, setStreaming] = useState('')
  const [reasoning, setReasoning] = useState('')
  const [prefill, setPrefill] = useState<PrefillProgress | null>(null)
  const [promptEditorOpen, setPromptEditorOpen] = useState(false)
  const [promptDraft, setPromptDraft] = useState('')
  const [promptComponents, setPromptComponents] = useState<AgentPromptComponent[]>([])
  const [promptCustomized, setPromptCustomized] = useState(false)
  const [promptLoading, setPromptLoading] = useState(false)
  const [promptSaving, setPromptSaving] = useState(false)
  const [pendingEnabledTools, setPendingEnabledTools] = useState<string[] | null>(null)
  /** Permission mode for the next task, until a session exists to own it. */
  const [pendingPermissionMode, setPendingPermissionMode] =
    useState<AgentPermissionMode>('ask')
  /** "Approve for me" for the next task, until a session exists to own it. */
  /** Follow-ups sent mid-run, oldest first, shown until their run starts. */
  const [queuedTurns, setQueuedTurns] = useState<Array<{ id: string; text: string }>>([])
  /** Sends that start a run directly and have not seen `run-started` yet. */
  const directStartsRef = useRef(0)
  const sendChainRef = useRef<Promise<void>>(Promise.resolve())
  /** Prompt size of the previous request, to explain when it shrinks. */
  const lastPromptTotalRef = useRef<number | null>(null)
  const [toolsMenuOpen, setToolsMenuOpen] = useState(false)
  const [toolDraft, setToolDraft] = useState<string[]>([])
  const [toolsSaving, setToolsSaving] = useState(false)
  const [running, setRunning] = useState(false)
  const [summary, setSummary] = useState<AgentRunSummary | null>(null)
  const [pendingWorkspace, setPendingWorkspace] = useState<string | null>(null)
  /** When set before the first run, the new session is created inside a worktree. */
  const [pendingConfineToWorktree, setPendingConfineToWorktree] = useState(false)
  const [workspaceIsGit, setWorkspaceIsGit] = useState(false)
  const [applyingWorktree, setApplyingWorktree] = useState(false)
  const [worktreeNotice, setWorktreeNotice] = useState<string | null>(null)
  const [deciding, setDeciding] = useState(false)
  const [modeMenuOpen, setModeMenuOpen] = useState(false)
  const [remoteWorkspaceOpen, setRemoteWorkspaceOpen] = useState(false)
  const [remoteWorkspaceDraft, setRemoteWorkspaceDraft] = useState('')
  const [confirmDialog, setConfirmDialog] = useState<
    (ConfirmPromptOptions & { resolve: (confirmed: boolean) => void }) | null
  >(null)
  const [artifact, setArtifact] = useState<{ id: string; text: string } | null>(null)
  const artifactOverlayRef = useDialogOverlay(Boolean(artifact), () => setArtifact(null))
  const promptEditorOverlayRef = useDialogOverlay(promptEditorOpen, () =>
    setPromptEditorOpen(false)
  )
  const closeConfirmDialog = useCallback((confirmed: boolean): void => {
    setConfirmDialog((current) => {
      current?.resolve(confirmed)
      return null
    })
  }, [])
  const confirmOverlayRef = useDialogOverlay(Boolean(confirmDialog), () =>
    closeConfirmDialog(false)
  )
  const askConfirm = useCallback(
    (options: ConfirmPromptOptions): Promise<boolean> =>
      new Promise<boolean>((resolve) => {
        setConfirmDialog((previous) => {
          previous?.resolve(false)
          return { ...options, resolve }
        })
      }),
    []
  )
  const scrollAnchor = useRef<HTMLDivElement>(null)
  const sessionIdRef = useRef<string | null>(null)
  const runningRef = useRef(false)

  const workspace = session?.workspace_path ?? pendingWorkspace
  const worktree = sessionWorktree(session)
  const workspaceSettingsPath = worktree?.source_path ?? workspace
  const confinedToWorktree = Boolean(worktree) || (!session && pendingConfineToWorktree)
  const permissionMode: AgentPermissionMode =
    session?.permission_mode ?? pendingPermissionMode
  const activeRuntimeId = session?.runtime_id ?? defaultRuntimeId
  const powerfulMode = activeRuntimeId === 'powerful'
  /**
   * Tools this mode exposes. Simple sessions get the pi-shaped core and MCP
   * tools, plus whatever an older session already has enabled. A daemon from
   * before the core was marked hides only the power tools.
   */
  const modelSeesImages = useMemo(
    () => isComputerUseModel(props.models.find((candidate) => candidate.id === props.modelId)),
    [props.models, props.modelId]
  )
  const visibleTools = useMemo(() => {
    const offered = tools.filter((tool) => tool.needs_vision !== true || modelSeesImages)
    if (powerfulMode) return offered
    if (!offered.some((tool) => tool.simple_tool === true)) {
      return offered.filter((tool) => tool.power_tool !== true)
    }
    return offered.filter(
      (tool) =>
        tool.simple_tool === true ||
        tool.opt_in === true ||
        tool.name.startsWith('mcp/') ||
        (session?.enabled_tools?.includes(tool.name) ?? false)
    )
  }, [tools, powerfulMode, session?.enabled_tools, modelSeesImages])
  const availableToolNames = useMemo(() => visibleTools.map((tool) => tool.name), [visibleTools])
  const enabledToolNames = useMemo(() => {
    const selected =
      session?.enabled_tools ??
      pendingEnabledTools ??
      visibleTools.filter((tool) => tool.opt_in !== true).map((tool) => tool.name)
    const available = new Set(availableToolNames)
    return selected.filter((name) => available.has(name))
  }, [session?.enabled_tools, pendingEnabledTools, availableToolNames, visibleTools])
  const modelLabel = useMemo(() => {
    const model = props.models.find((candidate) => candidate.id === props.modelId)
    return props.modelId ? modelDisplayName(props.modelId, model).title : 'No model selected'
  }, [props.modelId, props.models])

  useEffect(() => {
    sessionIdRef.current = session?.id ?? null
  }, [session?.id])
  runningRef.current = running

  useEffect(() => {
    void fetchAgentCapabilities()
      .then((caps) => {
        setCapabilities(caps)
        if (caps.default_runtime_id) setDefaultRuntimeId(caps.default_runtime_id)
      })
      .catch((cause: unknown) => onError(errorText(cause)))
    void fetchAgentPreference()
      .then((preference) => setDefaultRuntimeId(preference.default_runtime_id || 'simple'))
      .catch(() => undefined)
    void fetchAgentTools().then(setTools).catch(() => setTools([]))
    void listAgentSessions()
      .then((entries) =>
        setSessions(entries.filter((entry) => entry.runtime_metadata?.kind !== 'subagent'))
      )
      .catch(() => setSessions([]))
  }, [onError])

  /**
   * Messages and tool calls merged into timestamp order, so tool calls appear
   * between the messages they happened during instead of stacked at the bottom.
   */
  const transcriptRows = useMemo(() => buildTranscriptRows(messages, timeline), [messages, timeline])

  const follower = useRef(createBottomFollower()).current
  const lastRow = transcriptRows.at(-1)
  const ownMessage = lastRow?.kind === 'message' && lastRow.message.role === 'user' ? lastRow.message.timestamp : null
  useEffect(() => {
    // The reader's own message brings the transcript back to the end.
    if (ownMessage) follower.follow()
  }, [follower, ownMessage])
  useEffect(() => {
    if (!follower.following()) return
    scrollAnchor.current?.scrollIntoView({ behavior: streaming || reasoning ? 'auto' : 'smooth' })
  }, [follower, transcriptRows.length, streaming, reasoning])

  /** Reduce one worker event into the view. */
  const applyEvent = useCallback((event: AgentEvent) => {
    switch (event.type) {
      case 'run-started': {
        if (directStartsRef.current > 0) {
          directStartsRef.current -= 1
        } else {
          // A queued follow-up just started: it joins the transcript now.
          setQueuedTurns((current) => {
            const [next, ...rest] = current
            if (next) {
              setMessages((messages) => [
                ...messages,
                { role: 'user', text: next.text, timestamp: event.timestamp }
              ])
            }
            return rest
          })
        }
        setRunning(true)
        setSummary(null)
        setStreaming('')
        setPromptEditorOpen(false)
        setReasoning('')
        setPrefill(null)
        return
      }
      case 'prefill-progress': {
        const previousTotal = lastPromptTotalRef.current
        lastPromptTotalRef.current = event.total
        setPrefill({
          previous_total: previousTotal,
          total: event.total,
          cached: event.cached,
          processed: event.processed,
          elapsed_ms: event.elapsedMs,
          context_total: event.contextTotal
        })
        return
      }
      case 'text-delta': {
        setPrefill(null)
        if (event.channel === 'reasoning') setReasoning((current) => current + event.delta)
        else setStreaming((current) => current + event.delta)
        return
      }
      case 'tool-started': {
        // Individual child pills come from subagent-started; skip the aggregate
        // spawn_subagent row so "2 tasks" never collapses into one pill.
        if (event.tool === 'spawn_subagent') return
        setTimeline((current) => [
          ...current.filter((entry) => entry.toolCallId !== event.toolCallId),
          {
            toolCallId: event.toolCallId,
            tool: event.tool,
            args: event.args,
            environment: event.environment,
            status: 'running',
            sandbox: event.sandbox,
            timestamp: event.timestamp
          }
        ])
        return
      }
      case 'tool-output': {
        setTimeline((current) =>
          current.map((entry) =>
            entry.toolCallId === event.toolCallId
              ? { ...entry, output: (entry.output ?? '') + event.chunk }
              : entry
          )
        )
        return
      }
      case 'approval-reviewed': {
        const note = reviewNoteFor(event)
        const status =
          event.phase === 'started'
            ? 'reviewing'
            : event.phase === 'approved'
              ? 'running'
              : 'awaiting-approval'
        setTimeline((current) =>
          current.map((entry) => {
            if (entry.toolCallId === event.toolCallId) {
              return { ...entry, status, reviewNote: note }
            }
            if (!entry.subagent) return entry
            const hit = entry.subagent.activity.some((item) => item.id === event.toolCallId)
            if (!hit) return entry
            return {
              ...entry,
              status: event.phase === 'escalated' ? 'awaiting-approval' : entry.status,
              subagent: {
                ...entry.subagent,
                activity: entry.subagent.activity.map((item) =>
                  item.id === event.toolCallId
                    ? {
                        ...item,
                        status:
                          event.phase === 'escalated'
                            ? ('awaiting-approval' as const)
                            : item.status,
                        detail: note
                      }
                    : item
                )
              }
            }
          })
        )
        return
      }
      case 'approval-resolved': {
        setApprovals((current) => current.filter((entry) => entry.id !== event.approvalId))
        return
      }
      case 'approval-required': {
        if (event.approval.tool === 'computer_use' && agentComputerWithoutAsking()) {
          // "Allow without asking": answer for the user, this action only.
          void decideAgentApproval(
            event.approval.id,
            'approve',
            'once',
            undefined,
            event.approval.execution_location
          ).catch((cause: unknown) => onError(errorText(cause)))
          return
        }
        setApprovals((current) =>
          current.some((entry) => entry.id === event.approval.id)
            ? current
            : [...current, event.approval]
        )
        setTimeline((current) =>
          current.map((entry) => {
            if (entry.toolCallId === event.toolCallId) {
              return {
                ...entry,
                status: 'awaiting-approval',
                environment: event.approval.environment
              }
            }
            if (!entry.subagent) return entry
            const activity = entry.subagent.activity
            const hit = activity.some((item) => item.id === event.toolCallId)
            if (!hit) return entry
            return {
              ...entry,
              status: 'awaiting-approval',
              subagent: {
                ...entry.subagent,
                activity: activity.map((item) =>
                  item.id === event.toolCallId
                    ? { ...item, status: 'awaiting-approval' as const }
                    : item
                )
              }
            }
          })
        )
        return
      }
      case 'tool-completed': {
        if (event.tool === 'spawn_subagent') return
        setTimeline((current) =>
          current.map((entry) =>
            entry.toolCallId === event.toolCallId
              ? {
                  ...entry,
                  status: 'completed',
                  environment: event.environment,
                  sandbox: event.sandbox,
                  output: event.output,
                  exitCode: event.exitCode,
                  changedPaths: event.changedPaths,
                  truncated: event.truncated,
                  artifactId: event.artifactId,
                  durationMs: event.durationMs
                }
              : entry
          )
        )
        return
      }
      case 'tool-failed': {
        if (event.tool === 'spawn_subagent') return
        setTimeline((current) =>
          current.map((entry) =>
            entry.toolCallId === event.toolCallId
              ? {
                  ...entry,
                  status: event.denied ? 'denied' : 'failed',
                  environment: event.environment,
                  sandbox: event.sandbox,
                  error: event.error,
                  durationMs: event.durationMs
                }
              : entry
          )
        )
        return
      }
      case 'subagent-started': {
        setTimeline((current) => [
          ...current.filter(
            (entry) =>
              entry.toolCallId !== event.childSessionId &&
              !(entry.tool === 'spawn_subagent' && !entry.subagent && entry.toolCallId === event.toolCallId)
          ),
          {
            toolCallId: event.childSessionId,
            tool: 'spawn_subagent',
            args: { prompt: event.prompt },
            environment: 'sandbox',
            status: 'running',
            timestamp: event.timestamp,
            subagent: {
              childSessionId: event.childSessionId,
              model: event.model,
              status: 'running',
              prompt: event.prompt,
              activity: []
            }
          }
        ])
        return
      }
      case 'subagent-progress': {
        setTimeline((current) =>
          current.map((entry) => {
            if (entry.subagent?.childSessionId !== event.childSessionId) return entry
            const activity = [...entry.subagent.activity]
            const index = activity.findIndex((item) => item.id === event.activity.id)
            if (index >= 0) activity[index] = { ...activity[index], ...event.activity }
            else activity.push(event.activity)
            const waiting = event.activity.status === 'awaiting-approval'
            const nextStatus = waiting
              ? 'awaiting-approval'
              : entry.status === 'awaiting-approval'
                ? 'running'
                : entry.status
            return {
              ...entry,
              status: nextStatus,
              subagent: { ...entry.subagent, activity }
            }
          })
        )
        return
      }
      case 'subagent-completed': {
        setTimeline((current) =>
          current.map((entry) =>
            entry.subagent?.childSessionId === event.childSessionId
              ? {
                  ...entry,
                  status:
                    event.status === 'completed'
                      ? 'completed'
                      : event.status === 'cancelled'
                        ? 'denied'
                        : 'failed',
                  output: event.summary,
                  error: event.status === 'completed' ? undefined : event.summary,
                  subagent: {
                    ...entry.subagent,
                    model: event.model,
                    status: event.status
                  }
                }
              : entry
          )
        )
        return
      }
      case 'message-committed': {
        // The composer already showed the user's own turn; echoing the
        // committed copy would duplicate it.
        if (event.message.role === 'user') return
        if (event.message.role === 'assistant') {
          setStreaming('')
          setReasoning('')
          // Tool-only turns have nothing to show: the timeline row covers them.
          if (!shouldShowMessage(event.message)) return
        }
        setMessages((current) => [...current, event.message])
        return
      }
      case 'run-completed': {
        setRunning(false)
        setSummary(event.summary)
        setStreaming('')
        setApprovals([])
        setPrefill(null)
        reconcileActiveSession()
        return
      }
      case 'run-cancelled': {
        setRunning(false)
        setStreaming('')
        setReasoning('')
        setApprovals([])
        setPrefill(null)
        reconcileActiveSession()
        return
      }
      case 'run-failed': {
        setRunning(false)
        setStreaming('')
        setReasoning('')
        setApprovals([])
        setPrefill(null)
        onError(event.error)
        reconcileActiveSession()
        return
      }
      case 'compacted': {
        lastPromptTotalRef.current = null
        const kept = (event as { keptMessages?: AgentMessage[] }).keptMessages
        setMessages((current) => [
          { role: 'system', text: event.state.summary, timestamp: event.state.compactedAt },
          ...(Array.isArray(kept) ? kept : current.slice(-6))
        ])
        return
      }
      default:
        return
    }
  }, [onError])

  useEffect(() => {
    const unsubscribe = window.brazier.agent.onMessage((message: WorkerMessage) => {
      if (message.type === 'event') {
        if (message.sessionId !== sessionIdRef.current) return
        applyEvent(message.event)
        return
      }
      if (message.type === 'log' && message.level === 'error') {
        onError(`Agent worker: ${message.message}`)
      }
    })
    return unsubscribe
  }, [applyEvent, onError])

  const loadGenRef = useRef(0)
  const submittingRef = useRef(false)

  const reconcileActiveSession = useCallback((): void => {
    const activeId = sessionIdRef.current
    if (!activeId) return
    void fetchAgentSession(activeId)
      .then((detail) => {
        if (sessionIdRef.current !== activeId) return
        setTimeline((current) => {
          const records = timelineFromRecords(detail.tool_executions)
          const subagents = current.filter((entry) => entry.subagent != null)
          const merged = records.map((record) => {
            const existing = current.find((entry) => entry.toolCallId === record.toolCallId)
            return existing ? { ...record, timestamp: existing.timestamp } : record
          })
          const seenIds = new Set(merged.map((entry) => entry.toolCallId))
          for (const sub of subagents) {
            if (!seenIds.has(sub.toolCallId)) merged.push(sub)
          }
          return merged
        })
        setGrants(detail.grants)
        setSession(detail.session)
        setSessions((current) =>
          current.map((entry) => (entry.id === detail.session.id ? detail.session : entry))
        )
      })
      .catch(() => undefined)
  }, [])

  const stopBeforeLeavingRef = useRef<(action: string) => Promise<boolean>>(async () => false)
  const loadSession = useCallback(
    async (id: string): Promise<void> => {
      try {
        if (
          runningRef.current &&
          sessionIdRef.current &&
          sessionIdRef.current !== id &&
          !(await stopBeforeLeavingRef.current('switch tasks'))
        ) {
          return
        }
        const loadGen = ++loadGenRef.current
        const detail = await fetchAgentSession(id)
        if (loadGen !== loadGenRef.current) return
        follower.follow()
        await onSessionBound?.(detail.session.id)
        if (loadGen !== loadGenRef.current) return
        sessionIdRef.current = detail.session.id
        setSession(detail.session)
        try {
          window.sessionStorage.setItem(lastAgentSessionKey, detail.session.id)
        } catch {
          // Ignore quota / privacy mode failures.
        }
        // Prefer the daemon's created_at for sorting so messages and tool
        // executions share one clock format after restore.
        setMessages(
          detail.messages.map((record) => {
            const payload = record.payload
            return { ...payload, timestamp: record.created_at ?? payload.timestamp }
          })
        )
        setTimeline(timelineFromRecords(detail.tool_executions))
        setApprovals(detail.pending_approvals)
        setGrants(detail.grants)
        setSummary(null)
        setStreaming('')
        setQueuedTurns([])
        lastPromptTotalRef.current = null
        setPendingConfineToWorktree(false)
        const path = detail.session.workspace_path
        if (path) {
          void validateAgentWorkspace(path)
            .then((validated) => {
              if (loadGen === loadGenRef.current) setWorkspaceIsGit(validated.git_repository)
            })
            .catch(() => {
              if (loadGen === loadGenRef.current) {
                setWorkspaceIsGit(Boolean(detail.session.runtime_metadata?.worktree))
              }
            })
        } else {
          setWorkspaceIsGit(false)
        }
        // Leaving this view must not cancel the worker. Restore running so Stop
        // is available after a remount; openSession skips rehydrate mid-run.
        // A run this app is not carrying out was cut off by a quit, crash or
        // update; showing it as running would leave a spinner that never ends.
        const worker = await window.brazier.agent.status().catch(() => null)
        const interrupted = agentRunWasInterrupted(detail.session, worker)
        setRunning(detail.session.last_run_status === 'running' && !interrupted)
        if (interrupted) {
          void markAgentRunInterrupted(id).catch(() => undefined)
        }
        await window.brazier.agent.openSession(id)
      } catch (cause) {
        onError(errorText(cause))
      }
    },
    [onError, onSessionBound]
  )

  // After remount (chat → agent), reselect the last task so its history is on
  // screen and rehydrated into the worker before the next prompt.
  useEffect(() => {
    if (sessionIdRef.current) return
    let cancelled = false
    void listAgentSessions()
      .then((entries) => {
        if (cancelled) return
        const tasks = entries.filter((entry) => entry.runtime_metadata?.kind !== 'subagent')
        let lastId: string | null = null
        try {
          lastId = window.sessionStorage.getItem(lastAgentSessionKey)
        } catch {
          lastId = null
        }
        if (lastId && tasks.some((entry) => entry.id === lastId)) {
          void loadSession(lastId)
        }
      })
      .catch(() => undefined)
    return () => {
      cancelled = true
    }
  }, [loadSession])

  async function applySelectedWorkspace(selected: string): Promise<void> {
    try {
      const validated = await validateAgentWorkspace(selected)
      setWorkspaceIsGit(validated.git_repository)
      if (session) {
        onError('A task keeps the workspace it started with. Start a new task to use another folder.')
      } else {
        setPendingWorkspace(validated.path)
        // Git tasks follow what the last task in this workspace used, isolated
        // by default. An existing task never moves behind the user's back.
        setPendingConfineToWorktree(
          preferredWorktree(validated.path, validated.git_repository)
        )
      }
      setRemoteWorkspaceOpen(false)
    } catch (cause) {
      onError(errorText(cause))
    }
  }

  async function chooseWorkspace(): Promise<void> {
    onError(null)
    if (connectionProfile.kind === 'remote') {
      if (session) {
        onError('A task keeps the workspace it started with. Start a new task to use another folder.')
        return
      }
      setRemoteWorkspaceDraft(workspace ?? '')
      setRemoteWorkspaceOpen(true)
      return
    }
    const selected = await window.brazier.selectWorkspace()
    if (!selected) return
    await applySelectedWorkspace(selected)
  }

  async function toggleWorktreeConfinement(): Promise<void> {
    onError(null)
    if (!workspaceIsGit && !worktree) {
      onError('Worktree confinement needs a git repository workspace.')
      return
    }
    if (!session) {
      setPendingConfineToWorktree((current) => !current)
      return
    }
    if (running) {
      onError('Stop the agent before changing worktree confinement.')
      return
    }
    if (worktree) {
      const confirmation = await confirmWorktreeCleanup(
        session.id,
        'unconfine',
        session.title,
        askConfirm
      )
      if (!confirmation.proceed) return
      try {
        const updated = await updateAgentSession(session.id, {
          confine_to_worktree: false,
          discard_unapplied: confirmation.discardUnapplied
        })
        setSession(updated)
        setPendingConfineToWorktree(false)
        setSessions((current) =>
          current.map((entry) => (entry.id === updated.id ? updated : entry))
        )
        setWorktreeNotice('Switched back to the source checkout. Task branch was kept.')
      } catch (cause) {
        onError(errorText(cause))
      }
      return
    }
    try {
      const updated = await updateAgentSession(session.id, { confine_to_worktree: true })
      setSession(updated)
      setPendingConfineToWorktree(true)
      setSessions((current) =>
        current.map((entry) => (entry.id === updated.id ? updated : entry))
      )
      setWorktreeNotice('Isolated this task in a fresh worktree.')
    } catch (cause) {
      onError(errorText(cause))
    }
  }

  async function changePermissionMode(mode: AgentPermissionMode): Promise<void> {
    setModeMenuOpen(false)
    if (mode === 'sandbox-only' && !capabilities?.sandbox.sandboxed_execution) {
      onError('Sandbox-only mode is unavailable because this host has no OS sandbox for agent commands.')
      return
    }
    if (!session) {
      setPendingPermissionMode(mode)
      return
    }
    try {
      assertDaemonMutationAllowed({ method: 'POST' })
      await window.brazier.agent.setPermissionMode(session.id, mode)
      const updated = (await fetchAgentSession(session.id)).session
      setSession(updated)
      setPendingPermissionMode(mode)
      setSessions((current) =>
        current.map((entry) => (entry.id === updated.id ? updated : entry))
      )
    } catch (cause) {
      onError(errorText(cause))
    }
  }

  async function decide(
    approval: AgentApproval,
    decision: 'approve' | 'deny',
    scope?: 'once' | 'session',
    note?: string
  ): Promise<void> {
    setDeciding(true)
    try {
      await decideAgentApproval(
        approval.id,
        decision,
        scope,
        note,
        approval.execution_location
      )
      setApprovals((current) => current.filter((entry) => entry.id !== approval.id))
      if (decision === 'approve' && scope === 'session') {
        setGrants((current) => [...current, `${approval.environment}:${approval.scope_key}`])
      }
    } catch (cause) {
      onError(errorText(cause))
    } finally {
      setDeciding(false)
    }
  }

  /**
   * Sends are serialized so a message typed while the previous one is still
   * being submitted waits for it instead of being dropped.
   */
  function send(input: string, mode: AgentSendMode = 'queue'): Promise<void> {
    const next = sendChainRef.current.then(() => sendNow(input, mode))
    sendChainRef.current = next.catch(() => undefined)
    return next
  }

  async function sendNow(input: string, mode: AgentSendMode): Promise<void> {
    const text = input.trim()
    if (!text) return
    onError(null)

    const lower = text.toLowerCase()
    if (runningRef.current && !lower.startsWith('/')) {
      await sendFollowUp(text, mode)
      return
    }
    if (runningRef.current) {
      onError('Stop the running task before using a command.')
      return
    }

    if (lower === '/compact') {
      if (!session) {
        onError('Start an agent task before compacting.')
        return
      }
      await compact()
      return
    }
    if (lower === '/new') {
      await startNewTask()
      return
    }
    if (lower === '/worktree') {
      await toggleWorktreeConfinement()
      return
    }
    if (lower === '/prompt') {
      if (!workspaceSettingsPath) {
        onError('Choose a workspace folder first to edit its system prompt.')
        return
      }
      await openPromptEditor()
      return
    }
    if (lower === '/ask') {
      await changePermissionMode('ask')
      return
    }
    if (lower === '/approve') {
      await changePermissionMode('approve-for-me')
      return
    }
    if (lower === '/sandbox') {
      await changePermissionMode('sandbox-only')
      return
    }
    if (lower === '/skip') {
      await changePermissionMode('skip-permissions')
      return
    }

    if (!props.modelId) {
      onError('Choose a model in the top bar before starting an agent task.')
      return
    }
    if (!workspace) {
      onError('Choose a workspace folder first. The agent works inside it.')
      return
    }
    if (submittingRef.current) return
    submittingRef.current = true
    runningRef.current = true
    setRunning(true)
    try {
      assertDaemonMutationAllowed({ method: 'POST' })
      setWorktreeNotice(null)
      let active = session
      if (!active) {
        const requestedWorktree = pendingConfineToWorktree
        active = await createAgentSession({
          title: text.slice(0, 60),
          workspace_path: workspace,
          model: props.modelId,
          runtime_id: defaultRuntimeId,
          permission_mode: pendingPermissionMode,
          permission_settings: {
            auto_approve_sandboxed_actions: true,
            auto_approve_host_actions: false
          },
          ...(pendingEnabledTools ? { enabled_tools: pendingEnabledTools } : {}),
          confine_to_worktree: requestedWorktree
        })
        setSession(active)
        sessionIdRef.current = active.id
        try {
          window.sessionStorage.setItem(lastAgentSessionKey, active.id)
        } catch {
          // Ignore.
        }
        setSessions((current) => [active as AgentSessionSummary, ...current])
        if (workspaceIsGit) rememberWorktreePreference(workspace, requestedWorktree)
        setPendingWorkspace(null)
        setPendingConfineToWorktree(false)
        setPendingEnabledTools(null)
        await onSessionBound?.(active.id)
        // Never silently start in the source checkout after the user selected
        // confinement. The returned session metadata is the daemon's receipt
        // that the worktree was actually created and applied.
        if (requestedWorktree && !sessionWorktree(active)) {
          throw new Error(
            'Worktree confinement could not be verified. The task was not started.'
          )
        }
      } else if (active.model !== props.modelId) {
        // Model changes only take effect between runs.
        await window.brazier.agent.setModel(active.id, { id: props.modelId })
        const updated = await updateAgentSession(active.id, { model: props.modelId })
        setSession(updated)
        active = updated
      }
      const submittedAt = new Date().toISOString()
      if (props.onSubmitTurn) {
        directStartsRef.current += 1
        const correlationId = await props.onSubmitTurn(text)
        if (!correlationId) {
          directStartsRef.current = Math.max(0, directStartsRef.current - 1)
          runningRef.current = false
          setRunning(false)
          onError('Could not start that agent turn. Try again.')
          return
        }
        setMessages((current) => [
          ...current,
          { role: 'user', text, timestamp: submittedAt }
        ])
      } else {
        setMessages((current) => [
          ...current,
          { role: 'user', text, timestamp: submittedAt }
        ])
        directStartsRef.current += 1
        await window.brazier.agent.run(active.id, { text })
        reconcileActiveSession()
      }
    } catch (cause) {
      directStartsRef.current = 0
      runningRef.current = false
      setRunning(false)
      onError(errorText(cause))
    } finally {
      submittingRef.current = false
    }
  }

  /** A message sent while the agent works: queue it, or interrupt with it. */
  async function sendFollowUp(text: string, mode: AgentSendMode): Promise<void> {
    if (!session || !props.onSubmitTurn) {
      onError('Stop the running task before sending something else.')
      return
    }
    try {
      assertDaemonMutationAllowed({ method: 'POST' })
      const correlationId = await props.onSubmitTurn(text, { interrupt: mode === 'interrupt' })
      if (!correlationId) {
        onError('Could not queue that message. Try again.')
        return
      }
      const entry = { id: correlationId, text }
      setQueuedTurns((current) =>
        mode === 'interrupt' ? [entry, ...current] : [...current, entry]
      )
    } catch (cause) {
      onError(errorText(cause))
    }
  }

  async function stop(): Promise<boolean> {
    if (!session) return false
    try {
      assertDaemonMutationAllowed({ method: 'POST' })
      // Stop means stop: queued follow-ups would otherwise start right away.
      await props.onClearQueue?.()
      setQueuedTurns([])
      if (props.onCancelTurn) {
        await props.onCancelTurn()
      } else {
        await window.brazier.agent.cancel(session.id)
      }
      runningRef.current = false
      setRunning(false)
      setApprovals([])
      return true
    } catch (cause) {
      onError(errorText(cause))
      return false
    }
  }

  /** Offer to stop a running task instead of refusing the action outright. */
  async function stopBeforeLeaving(action: string): Promise<boolean> {
    const proceed = await askConfirm({
      title: 'Stop the running task?',
      detail: `The agent is still working. Stop it to ${action}; you can continue the task later.`,
      confirmLabel: 'Stop agent'
    })
    return proceed && (await stop())
  }
  stopBeforeLeavingRef.current = stopBeforeLeaving

  async function compact(): Promise<void> {
    if (!session) return
    try {
      assertDaemonMutationAllowed({ method: 'POST' })
      await window.brazier.agent.compact(session.id)
    } catch (cause) {
      onError(errorText(cause))
    }
  }

  async function openPromptEditor(): Promise<void> {
    if (!workspaceSettingsPath) return
    setPromptEditorOpen(true)
    setPromptLoading(true)
    try {
      const prompt = await fetchAgentWorkspacePrompt(workspaceSettingsPath, session?.id)
      setPromptDraft(prompt.system_prompt)
      setPromptComponents(prompt.components)
      setPromptCustomized(prompt.customized)
    } catch (cause) {
      setPromptEditorOpen(false)
      onError(errorText(cause))
    } finally {
      setPromptLoading(false)
    }
  }

  async function refreshWorkerPrompt(): Promise<void> {
    if (!session) return
    assertDaemonMutationAllowed({ method: 'POST' })
    await window.brazier.agent.closeSession(session.id)
    await window.brazier.agent.openSession(session.id)
  }

  function openToolsMenu(): void {
    setToolDraft(enabledToolNames)
    setToolsMenuOpen(true)
  }

  async function closeToolsMenu(): Promise<void> {
    if (toolsSaving) return
    setToolsMenuOpen(false)
    const unchanged =
      toolDraft.length === enabledToolNames.length &&
      toolDraft.every((name) => enabledToolNames.includes(name))
    if (unchanged) return
    if (!session) {
      setPendingEnabledTools(toolDraft)
      return
    }
    setToolsSaving(true)
    try {
      const updated = await updateAgentSession(session.id, { enabled_tools: toolDraft })
      setSession(updated)
      setSessions((current) =>
        current.map((entry) => (entry.id === updated.id ? updated : entry))
      )
      await window.brazier.agent.closeSession(session.id)
      await window.brazier.agent.openSession(session.id)
    } catch (cause) {
      onError(errorText(cause))
    } finally {
      setToolsSaving(false)
    }
  }

  async function savePrompt(): Promise<void> {
    if (!workspaceSettingsPath) return
    setPromptSaving(true)
    try {
      const saved = await saveAgentWorkspacePrompt(workspaceSettingsPath, promptDraft)
      setPromptDraft(saved.system_prompt)
      setPromptComponents(saved.components)
      setPromptCustomized(true)
      await refreshWorkerPrompt()
      setPromptEditorOpen(false)
    } catch (cause) {
      onError(errorText(cause))
    } finally {
      setPromptSaving(false)
    }
  }

  async function resetPrompt(): Promise<void> {
    if (!workspaceSettingsPath) return
    setPromptSaving(true)
    try {
      await saveAgentWorkspacePrompt(workspaceSettingsPath, null)
      const reset = await fetchAgentWorkspacePrompt(workspaceSettingsPath, session?.id)
      setPromptDraft(reset.system_prompt)
      setPromptComponents(reset.components)
      setPromptCustomized(false)
      await refreshWorkerPrompt()
    } catch (cause) {
      onError(errorText(cause))
    } finally {
      setPromptSaving(false)
    }
  }

  async function startNewTask(): Promise<void> {
    if (runningRef.current && !(await stopBeforeLeaving('start a new task'))) return
    loadGenRef.current += 1
    const previousWorktree = sessionWorktree(session)
    const nextWorkspace =
      previousWorktree?.source_path ?? session?.workspace_path ?? pendingWorkspace
    const nextWorkspaceIsGit = Boolean(nextWorkspace && (previousWorktree || workspaceIsGit))
    const nextEnabledTools = session?.enabled_tools ?? pendingEnabledTools
    const nextPermissionMode = session?.permission_mode ?? pendingPermissionMode
    if (session) {
      await window.brazier.agent.closeSession(session.id).catch(() => undefined)
    }
    setRunning(false)
    setPrefill(null)
    setSession(null)
    sessionIdRef.current = null
    try {
      window.sessionStorage.removeItem(lastAgentSessionKey)
    } catch {
      // Ignore.
    }
    // Nothing is bound until the next task exists, so a voice turn falls back
    // to an ordinary chat answer rather than reaching a closed session.
    await onSessionBound?.(null)
    setMessages([])
    setTimeline([])
    setApprovals([])
    setGrants([])
    setSummary(null)
    setStreaming('')
    setReasoning('')
    setPromptEditorOpen(false)
    // New tasks stay in the same project and use isolation by default, matching
    // the task-per-worktree flow of mature coding-agent tools.
    setPendingWorkspace(nextWorkspace ?? null)
    setWorkspaceIsGit(nextWorkspaceIsGit)
    // Computer use is turned on per task, so a new task starts without it.
    const optIn = new Set(tools.filter((tool) => tool.opt_in === true).map((tool) => tool.name))
    setPendingEnabledTools(
      nextEnabledTools ? nextEnabledTools.filter((name) => !optIn.has(name)) : null
    )
    setPendingPermissionMode(nextPermissionMode)
    setPendingConfineToWorktree(preferredWorktree(nextWorkspace, nextWorkspaceIsGit))
    setQueuedTurns([])
    lastPromptTotalRef.current = null
  }

  async function removeSession(id: string): Promise<void> {
    if (
      runningRef.current &&
      sessionIdRef.current === id &&
      !(await stopBeforeLeaving('delete this task'))
    ) {
      return
    }
    onError(null)
    const entry =
      sessions.find((sessionEntry) => sessionEntry.id === id) ??
      (session?.id === id ? session : null)
    const title = entry?.title ?? 'this task'
    const hasWorktree = Boolean(entry?.runtime_metadata?.worktree)
    const confirmation = hasWorktree
      ? await confirmWorktreeCleanup(id, 'delete', title, askConfirm)
      : {
          proceed: await askConfirm({
            title: `Delete task “${title}”?`,
            detail: 'This cannot be undone.',
            confirmLabel: 'Delete task',
            danger: true
          }),
          discardUnapplied: false
        }
    if (!confirmation.proceed) return
    try {
      await deleteAgentSession(id, {
        discard_unapplied: confirmation.discardUnapplied
      })
      setSessions((current) => current.filter((sessionEntry) => sessionEntry.id !== id))
      if (session?.id === id) await startNewTask()
    } catch (cause) {
      onError(errorText(cause))
    }
  }

  async function applyWorktree(): Promise<void> {
    if (!session || !worktree || running || applyingWorktree) return
    onError(null)
    setApplyingWorktree(true)
    try {
      const result = await applyAgentWorktree(session.id)
      setSession(result.session)
      setSessions((current) =>
        current.map((entry) => (entry.id === result.session.id ? result.session : entry))
      )
      setWorktreeNotice(
        result.already_up_to_date
          ? 'Source checkout is already up to date.'
          : `Applied ${result.changed_paths.length} changed ${
              result.changed_paths.length === 1 ? 'file' : 'files'
            } to the source checkout.`
      )
    } catch (cause) {
      onError(errorText(cause))
    } finally {
      setApplyingWorktree(false)
    }
  }

  async function showArtifact(artifactId: string): Promise<void> {
    try {
      const text = await fetchAgentArtifact(artifactId)
      setArtifact({ id: artifactId, text })
    } catch (cause) {
      onError(errorText(cause))
    }
  }

  const sandbox = capabilities?.sandbox
  // Keep the shared composer in step with what the agent can currently do.
  const { onComposerChange, onSidebarChange } = props
  const blockedReason = !props.modelId
    ? 'Choose a model in the top bar'
    : !workspace
      ? 'Choose a workspace folder…'
      : ''
  // The parent keeps these controls between child renders. Route actions
  // through a ref so a UI-only state change (notably the pre-session worktree
  // toggle) can never leave the shared composer holding an older `send`.
  const composerActionsRef = useRef({ send, stop })
  composerActionsRef.current = { send, stop }
  useEffect(() => {
    onComposerChange?.({
      send: (text, mode) => composerActionsRef.current.send(text, mode),
      stop: async () => {
        await composerActionsRef.current.stop()
      },
      running,
      blockedReason,
      placeholder: blockedReason
        ? blockedReason
        : running
          ? 'The agent is working. Enter queues a follow-up; Ctrl+Enter interrupts with it…'
          : `Ask ${modelLabel} to do something in ${shortPath(workspace)}…`,
      suggestions: AGENT_SLASH_SUGGESTIONS
    })
    return () => onComposerChange?.(null)
  }, [onComposerChange, running, blockedReason, modelLabel, workspace])

  // Same pattern for the app sidebar: Agent mode replaces conversations with
  // directory-grouped tasks, so the list and its actions live up there.
  const sidebarActionsRef = useRef({ loadSession, removeSession, startNewTask })
  sidebarActionsRef.current = { loadSession, removeSession, startNewTask }
  useEffect(() => {
    onSidebarChange?.({
      sessions,
      activeId: session?.id ?? null,
      select: (id) => void sidebarActionsRef.current.loadSession(id),
      remove: (id) => void sidebarActionsRef.current.removeSession(id),
      newTask: () => void sidebarActionsRef.current.startNewTask()
    })
    return () => onSidebarChange?.(null)
  }, [onSidebarChange, sessions, session?.id])

  return (
    <div className="agent-mode">
      <AgentWorkerBanner onError={onError} />
      <header className="agent-header">
        <button
          className="agent-workspace"
          type="button"
          disabled={Boolean(session && connectionProfile.kind === 'remote')}
          title={
            session && connectionProfile.kind === 'remote'
              ? `${daemonPathLabel(connectionProfile)}; reveal is unavailable from this desktop.`
              : session
                ? 'Show this task workspace in the file manager.'
                : connectionProfile.kind === 'remote'
                  ? `Enter a workspace path on ${connectionProfile.name}.`
                  : 'Choose a workspace'
          }
          onClick={() => {
            if (session && workspace && connectionProfile.kind === 'local') {
              void window.brazier.revealFile(workspace)
            }
            else void chooseWorkspace()
          }}
        >
          <FolderOpen size={15} />
          <span>
            <strong>{shortPath(workspace)}</strong>
            <small>
              {worktree
                ? `Worktree · ${worktree.branch}`
                : workspace
                  ? daemonPathLabel(connectionProfile)
                  : connectionProfile.kind === 'remote'
                    ? `Choose a path on ${connectionProfile.name}`
                    : 'Choose a folder'}
            </small>
          </span>
        </button>
        {(workspaceIsGit || worktree || pendingConfineToWorktree) && (
          <button
            className={`chip-button subtle${confinedToWorktree ? ' active' : ''}`}
            type="button"
            disabled={running}
            title={
              worktree
                ? `Isolated in ${worktree.path} on ${worktree.branch}. Click to return to ${worktree.source_path} and remove the worktree.`
                : session
                  ? 'This task uses the source checkout. Click to isolate it in a fresh worktree.'
                  : confinedToWorktree
                    ? 'This task will start in a fresh git worktree.'
                    : 'Run this task in the source checkout.'
            }
            onClick={() => void toggleWorktreeConfinement()}
          >
            <GitBranch size={13} />
            {confinedToWorktree ? 'Isolated worktree' : 'Source checkout'}
          </button>
        )}
        {worktree && (
          <button
            className="chip-button subtle"
            type="button"
            disabled={running || applyingWorktree}
            title="Copy this task's changes into a clean source checkout for testing or committing."
            onClick={() => void applyWorktree()}
          >
            {applyingWorktree ? (
              <LoaderCircle className="spin" size={13} />
            ) : (
              <Check size={13} />
            )}
            {applyingWorktree ? 'Applying…' : 'Apply to checkout'}
          </button>
        )}
        {worktreeNotice && (
          <span className="agent-worktree-notice" role="status">
            {worktreeNotice}
          </span>
        )}
        <button
          className="chip-button subtle"
          type="button"
          disabled={!workspaceSettingsPath || running}
          title="Edit the system prompt shared by agent tasks in this workspace."
          onClick={() => void openPromptEditor()}
        >
          <Layers size={13} />
          System prompt
        </button>
        <div className="tool-menu-anchor agent-tool-menu-anchor">
          <button
            className={enabledToolNames.length > 0 ? 'chip-button subtle tools-on' : 'chip-button subtle'}
            type="button"
            disabled={running || toolsSaving}
            title={`${enabledToolNames.length} of ${visibleTools.length} tools exposed to the agent`}
            onClick={() => (toolsMenuOpen ? void closeToolsMenu() : openToolsMenu())}
          >
            {toolsSaving ? <LoaderCircle className="spin" size={13} /> : <Wrench size={13} />}
            Tools
            <span className="agent-tool-count">
              {enabledToolNames.length}/{visibleTools.length}
            </span>
          </button>
          {toolsMenuOpen && (
            <ToolsMenu
              tools={visibleTools}
              enabled={toolDraft}
              disabled={toolsSaving}
              placement="below"
              onToggle={(name, on) =>
                setToolDraft((current) =>
                  on
                    ? Array.from(new Set([...current, name]))
                    : current.filter((entry) => entry !== name)
                )
              }
              onSetAll={(names, on) =>
                setToolDraft((current) =>
                  on
                    ? Array.from(new Set([...current, ...names]))
                    : current.filter((entry) => !names.includes(entry))
                )
              }
              onClose={() => void closeToolsMenu()}
            />
          )}
        </div>
        <span
          className="agent-runtime-badge"
          title="Brazier agent with broker tools and OS sandbox. Change the mode under Manage → Agent."
        >
          <Bot size={13} />
          {activeRuntimeId === 'powerful' ? 'Powerful' : 'Simple'}
        </span>
        {sandbox && <SandboxBadge sandbox={sandbox} />}
        <div className="agent-mode-select">
          <button
            type="button"
            onClick={() => setModeMenuOpen((open) => !open)}
            title={
              session
                ? 'Permission mode for this task'
                : 'Permission mode for the next task'
            }
          >
            <ShieldCheck size={14} />
            {PERMISSION_LABELS[permissionMode].title}
            <ChevronDown size={13} />
          </button>
          {modeMenuOpen && (
            <div className="agent-mode-menu">
              {(Object.keys(PERMISSION_LABELS) as AgentPermissionMode[]).map((mode) => {
                const sandboxUnavailable =
                  mode === 'sandbox-only' && !sandbox?.sandboxed_execution
                return (
                <button
                  key={mode}
                  type="button"
                  className={mode === permissionMode ? 'active' : ''}
                  disabled={sandboxUnavailable}
                  title={
                    mode === 'sandbox-only' && !sandbox?.sandboxed_execution
                    ? 'Unavailable: this host has no OS sandbox for agent commands.'
                    : undefined
                  }
                  onClick={() => void changePermissionMode(mode)}
                >
                  <strong>{PERMISSION_LABELS[mode].title}</strong>
                  <span>
                    {mode === 'sandbox-only' && !sandbox?.sandboxed_execution
                      ? 'Unavailable on this host: agent commands would have full user privileges.'
                      : PERMISSION_LABELS[mode].detail}
                  </span>
                </button>
                )
              })}
            </div>
          )}
        </div>
        <div className="agent-header-spacer" />
        {grants.length > 0 && (
          <span className="agent-grants" title={grants.join('\n')}>
            {grants.length} standing grant{grants.length === 1 ? '' : 's'}
          </span>
        )}
        {session && messages.length > 0 ? (
          <button
            className="chip-button subtle"
            type="button"
            disabled={running}
            title="Summarize earlier turns to free up context"
            onClick={() => void compact()}
          >
            Compact
          </button>
        ) : null}
      </header>

      {remoteWorkspaceOpen && connectionProfile.kind === 'remote' && !session && (
        <form
          className="inline-path-form agent-inline-path-form"
          onSubmit={(event) => {
            event.preventDefault()
            const trimmed = remoteWorkspaceDraft.trim()
            if (!trimmed) return
            void applySelectedWorkspace(trimmed)
          }}
        >
          <input
            autoFocus
            value={remoteWorkspaceDraft}
            onChange={(event) => setRemoteWorkspaceDraft(event.target.value)}
            onKeyDown={(event) => {
              if (event.key === 'Escape') {
                event.preventDefault()
                event.stopPropagation()
                setRemoteWorkspaceOpen(false)
              }
            }}
            placeholder={`Workspace path on ${connectionProfile.name} (${connectionProfile.hostLabel})`}
            aria-label={`Workspace path on ${connectionProfile.name}`}
          />
          <button
            type="submit"
            className="chip-button"
            disabled={!remoteWorkspaceDraft.trim()}
          >
            Set workspace
          </button>
          <button
            type="button"
            className="chip-button subtle"
            onClick={() => setRemoteWorkspaceOpen(false)}
          >
            Cancel
          </button>
        </form>
      )}

      {sandbox &&
      !sandbox.isolated && (
        <div className="agent-warning">
          <AlertTriangle size={15} />
          <span>
            Commands run unsandboxed with your privileges, so each one asks first.{' '}
            <InlineCode text={capitalize(sandbox.detail.replace(/^no sandbox:\s*/i, ''))} />
          </span>
        </div>
      )}

      <div className="agent-transcript" onScroll={(event) => follower.scrolled(event.currentTarget)}>
        {messages.length === 0 && !streaming && (
          <div className="agent-empty">
            <div className="agent-empty-mark">
              <Terminal size={26} />
            </div>
            <h2>Give the agent a task</h2>
            <p>
              It can read, edit, and run commands in{' '}
              {workspace ? shortPath(workspace) : 'a folder you choose'}.
            </p>
            {(!props.modelId || !workspace) && (
              <div className="mode-empty-actions">
                {!props.modelId && props.onOpenModelMenu ? (
                  <button
                    type="button"
                    className="primary-action"
                    onClick={() => props.onOpenModelMenu?.()}
                  >
                    Choose a model
                  </button>
                ) : null}
                {!workspace ? (
                  <button
                    type="button"
                    className={props.modelId ? 'primary-action' : 'secondary-action'}
                    onClick={() => void chooseWorkspace()}
                  >
                    <FolderOpen size={14} /> Choose workspace folder
                  </button>
                ) : null}
              </div>
            )}
            <div className="agent-suggestions">
              <button type="button" onClick={() => props.onSuggestPrompt?.('Summarize this repository: layout, build commands, and test entry points.')}>
                Explore the repository
              </button>
              <button type="button" onClick={() => props.onSuggestPrompt?.('Run the test suite and report what fails.')}>
                Run the tests
              </button>
              <button type="button" onClick={() => props.onSuggestPrompt?.('Show me the uncommitted changes and explain them.')}>
                Review my changes
              </button>
            </div>
          </div>
        )}

        {transcriptRows.map((row) => {
          if (row.kind === 'tool') {
            return (
              <TimelineRow
                key={`tool-${row.entry.toolCallId}-${row.index}`}
                entry={row.entry}
                onShowFull={(id) => void showArtifact(id)}
              />
            )
          }
          const { message, index } = row
          if (message.role === 'system') {
            return (
              <article className="agent-message system" key={`system-${index}`}>
                <Layers size={14} />
                <div>
                  <strong>Context compacted</strong>
                  <pre>{message.text}</pre>
                </div>
              </article>
            )
          }
          const bodyText =
            message.role === 'assistant'
              ? displayableAssistantText(message.text)
              : message.role === 'user'
                ? message.text
                : ''
          return (
            <article className={`agent-message ${message.role}`} key={`${message.role}-${index}`}>
              <div className="avatar">{message.role === 'assistant' ? <Bot size={16} /> : 'You'}</div>
              <div className="agent-message-body">
                {message.role === 'assistant' && message.reasoning ? (
                  <ReasoningDisclosure text={message.reasoning} />
                ) : null}
                {bodyText ? <Markdown>{bodyText}</Markdown> : null}
                {message.role === 'assistant' && message.error && (
                  <p className="agent-message-error">{message.error}</p>
                )}
              </div>
            </article>
          )
        })}

        {approvals.map((approval) => (
          <ApprovalCard key={approval.id} approval={approval} onDecide={(...args) => void decide(...args)} busy={deciding} />
        ))}

        {running && prefill && !streaming && !reasoning && (
          <div className="runtime-notice model-prepare-notice agent-prefill-notice" role="status">
            <LoaderCircle className="spin" size={16} />
            <span>{prefillProgressLabel(prefill)}</span>
          </div>
        )}

        {running && !prefill && !streaming && !reasoning && (
          <div className="runtime-notice model-prepare-notice agent-prefill-notice" role="status">
            <LoaderCircle className="spin" size={16} />
            <span>Thinking…</span>
          </div>
        )}

        {(streaming || reasoning) && (
          <article className="agent-message assistant streaming">
            <div className="avatar">
              <Bot size={16} />
            </div>
            <div className="agent-message-body">
              <ReasoningDisclosure text={reasoning} defaultOpen />
              {streaming ? <Markdown>{streaming}</Markdown> : null}
            </div>
          </article>
        )}

        {summary && (
          <section className="agent-summary">
            <div className="section-label">Run summary</div>
            <ul>
              <li>{summary.toolCalls} tool call{summary.toolCalls === 1 ? '' : 's'}</li>
              {summary.filesChanged.length > 0 && (
                <li>Files changed: {summary.filesChanged.join(', ')}</li>
              )}
              {summary.commandsRun.length > 0 && (
                <li>
                  Commands: {summary.commandsRun.map((command, index) => (
                  <code key={`${command}-${index}`}>{command}</code>
                ))}
                </li>
              )}
              {summary.approvalsRequested > 0 && (
                <li>{summary.approvalsRequested} approval request(s)</li>
              )}
              {(summary.approvalsAutoApproved ?? 0) > 0 && (
                <li>
                  {summary.approvalsAutoApproved} approval
                  {summary.approvalsAutoApproved === 1 ? '' : 's'} checked and allowed for you
                </li>
              )}
              {summary.hostActions.length > 0 && (
                <li className="warn">Outside the sandbox: {summary.hostActions.join(', ')}</li>
              )}
              {summary.failures.length > 0 ? (
                <li className="warn">Failures: {summary.failures.join('; ')}</li>
              ) : (
                <li>No failures reported</li>
              )}
            </ul>
          </section>
        )}
        {queuedTurns.map((turn) => (
          <article key={turn.id} className="agent-message user queued" title="Waits for the running turn">
            <div className="avatar">You</div>
            <div className="agent-message-body">
              <Markdown>{turn.text}</Markdown>
              <p className="agent-queued-label">Queued</p>
            </div>
          </article>
        ))}
        <div ref={scrollAnchor} />
      </div>

      {/* No composer here: the window has one, at the bottom, for every mode. */}

      {artifact && (
        <div
          className="agent-artifact-overlay"
          role="dialog"
          aria-modal="true"
          ref={artifactOverlayRef}
        >
          <div className="agent-artifact">
            <header>
              <strong>Full tool output</strong>
              <button type="button" onClick={() => setArtifact(null)}>
                <X size={15} />
              </button>
            </header>
            <pre>{artifact.text}</pre>
          </div>
        </div>
      )}

      {promptEditorOpen && (
        <div
          className="agent-artifact-overlay"
          role="dialog"
          aria-modal="true"
          ref={promptEditorOverlayRef}
        >
          <div className="agent-artifact agent-prompt-editor">
            <header>
              <div>
                <strong>Workspace system prompt</strong>
                <small>{workspaceSettingsPath}</small>
              </div>
              <button
                type="button"
                disabled={promptSaving}
                onClick={() => setPromptEditorOpen(false)}
              >
                <X size={15} />
              </button>
            </header>
            {promptLoading ? (
              <div className="agent-prompt-loading">
                <LoaderCircle className="spin" size={16} />
                Loading prompt…
              </div>
            ) : (
              <>
                <p>
                  This template is shared by Agent tasks in this workspace. Shortcuts are replaced
                  with live session details when a task starts.
                </p>
                <textarea
                  value={promptDraft}
                  disabled={promptSaving}
                  spellCheck={false}
                  onChange={(event) => setPromptDraft(event.target.value)}
                  aria-label="Workspace agent system prompt"
                />
                <section className="agent-prompt-components" aria-label="Prompt shortcuts">
                  <strong>Generated shortcuts</strong>
                  <span>Use these anywhere in the prompt. Expand one to inspect its current value.</span>
                  <div>
                    {promptComponents.map((component, index) => (
                      <details key={`${component.name}-${component.placeholder ?? index}`}>
                        <summary>
                          <code>{component.placeholder}</code>
                        </summary>
                        <pre>{component.content}</pre>
                      </details>
                    ))}
                  </div>
                </section>
                <footer>
                  <span>{promptCustomized ? 'Workspace override' : 'Using generated default'}</span>
                  <button
                    type="button"
                    className="chip-button subtle"
                    disabled={promptSaving || !promptCustomized}
                    onClick={() => void resetPrompt()}
                  >
                    Reset to default
                  </button>
                  <button
                    type="button"
                    className="chip-button"
                    disabled={promptSaving}
                    onClick={() => void savePrompt()}
                  >
                    {promptSaving ? <LoaderCircle className="spin" size={13} /> : <Check size={13} />}
                    Save for workspace
                  </button>
                </footer>
              </>
            )}
          </div>
        </div>
      )}
      {confirmDialog && (
        <div
          className="agent-artifact-overlay"
          role="dialog"
          aria-modal="true"
          aria-label={confirmDialog.title}
          ref={confirmOverlayRef}
          onMouseDown={() => closeConfirmDialog(false)}
        >
          <div
            className="agent-artifact confirm-dialog"
            onMouseDown={(event) => event.stopPropagation()}
          >
            <header>
              <strong>{confirmDialog.title}</strong>
              <button
                type="button"
                aria-label="Close"
                onClick={() => closeConfirmDialog(false)}
              >
                <X size={15} />
              </button>
            </header>
            <p className="confirm-dialog-detail">{confirmDialog.detail}</p>
            <footer>
              <button
                type="button"
                className="chip-button subtle"
                onClick={() => closeConfirmDialog(false)}
              >
                Cancel
              </button>
              <button
                type="button"
                data-autofocus
                className={confirmDialog.danger ? 'chip-button danger' : 'chip-button'}
                onClick={() => closeConfirmDialog(true)}
              >
                {confirmDialog.confirmLabel}
              </button>
            </footer>
          </div>
        </div>
      )}
    </div>
  )
}
