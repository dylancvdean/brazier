/**
 * Agent mode REST client.
 *
 * Session state, approvals, and the tool catalog live in the daemon, so the UI
 * reads them over the same authenticated loopback API the rest of the app uses.
 * Runs go through the worker bridge instead (see `window.brazier.agent`).
 */

import type {
  AgentApproval,
  AgentMessage,
  AgentPermissionMode,
  AgentPermissionSettings,
  ApprovalScope,
  ExecutionLocation,
  SandboxDescription,
  ToolExecutionRecord
} from '../../agent/core/types'
import { agentDaemonAddress, agentRequest as request } from './daemonClient'
import { daemonFetch } from './daemonAvailability'

export type AgentSandboxCapabilities = {
  backend: string
  isolated: boolean
  /** Whether this daemon can execute programs in an OS-enforced sandbox. */
  sandboxed_execution: boolean
  filesystem_scoping: boolean
  network_isolation: boolean
  process_isolation: boolean
  profiles: string[]
  detail: string
  program?: string | null
}

export type AgentRuntimeInfo = {
  id: string
  name: string
  /** Version of the adapter contract, not of the runtime package. */
  adapter_api_version: number
  available?: boolean
  /** `broker` for Pi. */
  trust?: 'broker' | 'privileged_harness' | string
  binary_path?: string | null
  unavailable_reason?: string | null
  capabilities: Record<string, boolean>
}

export type AgentCapabilities = {
  schema_version: number
  sandbox: AgentSandboxCapabilities
  permission_modes: AgentPermissionMode[]
  runtimes: AgentRuntimeInfo[]
  default_runtime_id?: string
  tool_output_limit_chars: number
}

export type AgentPreference = {
  default_runtime_id: string
  /** Power tools enabled for Powerful mode, by name. */
  power_tools?: string[]
}

export type AgentSessionSummary = {
  id: string
  title: string
  workspace_path?: string | null
  model: string
  runtime_id: string
  permission_mode: AgentPermissionMode
  permission_settings: AgentPermissionSettings
  enabled_tools?: string[] | null
  last_run_status: string
  created_at: string
  updated_at: string
  /** Includes worktree confinement metadata when the session is isolated. */
  runtime_metadata?: {
    worktree?: {
      source_path: string
      path: string
      branch: string
      last_applied_tree?: string
    }
    kind?: 'subagent'
    parent_session_id?: string
  } | null
}

export type AgentWorktreeInfo = {
  source_path: string
  path: string
  branch: string
}

/** Live inspection used before delete/unconfine confirmation. */
export type AgentWorktreeStatus = {
  source_path: string
  path: string
  branch: string
  exists: boolean
  dirty: boolean
  ahead_of_source: boolean
  has_discardable_changes: boolean
}

export type AgentSessionDetail = {
  session: AgentSessionSummary
  messages: Array<{
    id: string
    seq: number
    role: string
    payload: AgentMessage
    created_at?: string
  }>
  tool_executions: ToolExecutionRecord[]
  pending_approvals: AgentApproval[]
  grants: string[]
  sandbox: AgentSandboxCapabilities
}

export type AgentToolCatalogEntry = {
  name: string
  label: string
  description: string
  risk: string
  executes: boolean
  needs_workspace: boolean
  /** Optional "Powerful" mode surface. Simple mode never exposes these. */
  power_tool?: boolean
  /** The pi-shaped core, plus `request_permission`: all Simple mode offers. */
  simple_tool?: boolean
  /** Off until the user turns it on for a session, in either mode. */
  opt_in?: boolean
  /** Returns images, so it is offered only to a model with image input. */
  needs_vision?: boolean
}

export async function fetchAgentCapabilities(): Promise<AgentCapabilities> {
  return request('/api/v1/agent/capabilities')
}

export async function fetchAgentPreference(): Promise<AgentPreference> {
  return request('/api/v1/preferences/agent')
}

export async function saveAgentPreference(preference: AgentPreference): Promise<AgentPreference> {
  return request('/api/v1/preferences/agent', {
    method: 'PUT',
    body: JSON.stringify(preference)
  })
}

export async function fetchAgentTools(): Promise<AgentToolCatalogEntry[]> {
  const payload = await request<{ data: AgentToolCatalogEntry[] }>('/api/v1/agent/tools')
  return payload.data
}

export async function listAgentSessions(): Promise<AgentSessionSummary[]> {
  const payload = await request<{ data: AgentSessionSummary[] }>('/api/v1/agent/sessions')
  return payload.data
}

export async function createAgentSession(input: {
  title?: string
  workspace_path?: string | null
  model: string
  /** Agent framework adapter (`pi`). Defaults to the saved preference. */
  runtime_id?: string
  permission_mode?: AgentPermissionMode
  permission_settings?: AgentPermissionSettings
  enabled_tools?: string[]
  /** Isolate the session in a fresh git worktree of the workspace. */
  confine_to_worktree?: boolean
}): Promise<AgentSessionSummary> {
  const elevated =
    input.permission_mode === 'skip-permissions' ||
    Boolean(input.permission_settings?.auto_approve_host_actions)
  return request('/api/v1/agent/sessions', {
    method: 'POST',
    body: JSON.stringify({
      ...input,
      ...(elevated ? { confirm_elevated_permissions: true } : {})
    })
  })
}

export async function fetchAgentSession(id: string): Promise<AgentSessionDetail> {
  return request(`/api/v1/agent/sessions/${id}`)
}

export async function updateAgentSession(
  id: string,
  update: {
    title?: string
    workspace_path?: string | null
    model?: string
    permission_mode?: AgentPermissionMode
    permission_settings?: AgentPermissionSettings
    enabled_tools?: string[]
    confine_to_worktree?: boolean
    /** Only valid when confine_to_worktree is false. */
    discard_unapplied?: boolean
  }
): Promise<AgentSessionSummary> {
  const elevated =
    update.permission_mode === 'skip-permissions' ||
    Boolean(update.permission_settings?.auto_approve_host_actions)
  return request(`/api/v1/agent/sessions/${id}`, {
    method: 'PATCH',
    body: JSON.stringify({
      ...update,
      ...(elevated ? { confirm_elevated_permissions: true } : {})
    })
  })
}

/** A run writes to its session far more often than this while it is alive. */
const AGENT_RUN_QUIET_MS = 10 * 60_000

/**
 * A session the daemon still records as running although nothing is running
 * it: the app that ran it quit, crashed or updated mid-run. This app is not
 * running it, and it has been quiet too long to be a phone's or another
 * desktop's live run. Its run cannot resume.
 */
export function agentRunWasInterrupted(
  session: { id: string; last_run_status?: string | null; updated_at?: string | null },
  worker: { activeSessions?: string[] } | null,
  now = Date.now()
): boolean {
  if (session.last_run_status !== 'running' || !worker?.activeSessions) return false
  if (worker.activeSessions.includes(session.id)) return false
  // The daemon stores UTC as `YYYY-MM-DD HH:MM:SS`.
  const stamp = session.updated_at?.trim() ?? ''
  const updated = Date.parse(
    /[zZ]|[+-]\d\d:?\d\d$/.test(stamp) ? stamp : `${stamp.replace(' ', 'T')}Z`
  )
  return Number.isFinite(updated) && now - updated > AGENT_RUN_QUIET_MS
}

/** Records that a session's run ended without finishing, so it stops showing as running. */
export async function markAgentRunInterrupted(id: string): Promise<void> {
  await request(`/api/v1/agent/sessions/${id}`, {
    method: 'PATCH',
    body: JSON.stringify({
      last_run_status: 'failed',
      agent_note: 'The run was interrupted when Brazier closed. Send a message to continue.'
    })
  })
}

export async function deleteAgentSession(
  id: string,
  options?: { discard_unapplied?: boolean }
): Promise<void> {
  const params = new URLSearchParams()
  if (options?.discard_unapplied) params.set('discard_unapplied', 'true')
  const query = params.toString()
  await request(`/api/v1/agent/sessions/${id}${query ? `?${query}` : ''}`, {
    method: 'DELETE'
  })
}

export async function fetchAgentWorktreeStatus(
  id: string
): Promise<AgentWorktreeStatus | null> {
  const payload = await request<{ worktree: AgentWorktreeStatus | null }>(
    `/api/v1/agent/sessions/${id}/worktree`
  )
  return payload.worktree
}

export async function applyAgentWorktree(id: string): Promise<{
  session: AgentSessionSummary
  changed_paths: string[]
  already_up_to_date: boolean
}> {
  return request(`/api/v1/agent/sessions/${id}/apply-worktree`, {
    method: 'POST',
    body: JSON.stringify({})
  })
}

export async function decideAgentApproval(
  approvalId: string,
  decision: 'approve' | 'deny',
  scope?: ApprovalScope,
  note?: string,
  expectedExecutionLocation?: ExecutionLocation
): Promise<AgentApproval> {
  return request(`/api/v1/agent/approvals/${approvalId}`, {
    method: 'POST',
    body: JSON.stringify({
      decision,
      scope,
      note,
      expected_execution_location: expectedExecutionLocation
    })
  })
}

export async function validateAgentWorkspace(path: string): Promise<{
  path: string
  git_repository: boolean
  sandbox: AgentSandboxCapabilities
}> {
  return request('/api/v1/agent/workspace', {
    method: 'POST',
    body: JSON.stringify({ path })
  })
}

export type AgentWorkspacePrompt = {
  workspace_path: string
  /** Editable template. Known `{shortcut}` values are expanded at run time. */
  system_prompt: string
  resolved_prompt: string
  components: AgentPromptComponent[]
  customized: boolean
}

export type AgentPromptComponent = {
  name: string
  placeholder: string
  content: string
}

export async function fetchAgentWorkspacePrompt(
  workspacePath: string,
  sessionId?: string
): Promise<AgentWorkspacePrompt> {
  const query = new URLSearchParams({ workspace_path: workspacePath })
  if (sessionId) query.set('session_id', sessionId)
  return request(`/api/v1/agent/workspaces/prompt?${query.toString()}`)
}

export async function saveAgentWorkspacePrompt(
  workspacePath: string,
  systemPrompt: string | null
): Promise<AgentWorkspacePrompt> {
  return request('/api/v1/agent/workspaces/prompt', {
    method: 'PUT',
    body: JSON.stringify({ workspace_path: workspacePath, system_prompt: systemPrompt })
  })
}

/** Full text of a truncated tool output. */
export async function fetchAgentArtifact(artifactId: string): Promise<string> {
  const address = await agentDaemonAddress()
  const headers = new Headers()
  const response = await daemonFetch(`${address}/api/v1/agent/artifacts/${artifactId}`, {
    headers
  })
  if (!response.ok) throw new Error(`Could not load artifact ${artifactId}.`)
  return response.text()
}

/**
 * Sandbox badge text derived from what the daemon actually applied. Only the
 * three fields the badge needs are required, so both the capability report and
 * a per-call description can be passed in.
 */
export function sandboxBadge(sandbox: Pick<SandboxDescription, 'backend' | 'isolated' | 'detail'>): {
  label: string
  tone: 'sandboxed' | 'unsandboxed'
  detail: string
} {
  if (sandbox.isolated) {
    return {
      label: `Sandboxed · ${sandbox.backend}`,
      tone: 'sandboxed',
      detail: sandbox.detail
    }
  }
  return {
    label: 'No sandbox',
    tone: 'unsandboxed',
    detail: sandbox.detail
  }
}
