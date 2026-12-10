import { connection, request } from './daemonClient'
import { daemonFetch } from './daemonAvailability'
import type { MemoryPreference } from './api'

export type AgentAccessDefaults = {
  persistent_agent_allowed: boolean
  additional_agents_allowed: boolean
  max_additional_agents: number
}

export type UserAgentAccessOverride = {
  user_id: string
  persistent_agent_allowed: boolean | null
  additional_agents_allowed: boolean | null
  max_additional_agents: number | null
}

export type EffectiveAgentAccess = {
  persistent_agent_allowed: boolean
  additional_agents_allowed: boolean
  max_additional_agents: number
  primary_agent_exists: boolean
  active_additional_agents: number
  available_additional_slots: number
  over_quota: boolean
  reason?: string | null
}

export type AdminUserAccessRow = {
  user_id: string
  user_name: string
  is_admin: boolean
  override_policy: UserAgentAccessOverride
  effective: EffectiveAgentAccess
  runs_today: number
}

export type AdminAccessSummary = {
  defaults: AgentAccessDefaults
  users: AdminUserAccessRow[]
}

export type ModelSelectionPolicy = 'configured_only' | 'prefer_loaded' | 'auto_fit_fallback'

export type HostResources = {
  total_memory_bytes: number | null
  available_memory_bytes: number | null
  on_ac_power: boolean | null
  battery_percent: number | null
  cpu_load_ratio: number | null
  logical_cpus: number
  loaded_chat_model: string | null
  loaded_chat_model_bytes: number | null
  launch_blocked_reason: string | null
}

export type AutomationSettings = {
  enabled: boolean
  paused: boolean
  stopped_at: string | null
  persistent_agent_enabled: boolean
  dream_model: string | null
  timezone: string
  utc_offset_minutes: number
  window_start_hour: number | null
  window_end_hour: number | null
  idle_only: boolean
  require_ac_power: boolean
  min_free_memory_mb?: number | null
  max_background_memory_mb?: number | null
  max_cpu_load_percent?: number | null
  model_selection_policy?: ModelSelectionPolicy
  fallback_model?: string | null
  max_concurrent_runs: number
  max_run_seconds: number
  max_daily_runs: number
  max_daily_tokens: number | null
  onboarding_completed: boolean
  memory_revision: number
  dream_source_cursor_ms: number
  dream_last_attempt_ms: number | null
  dream_last_success_ms: number | null
  notify_webhook_url?: string | null
}

export type UpdateAutomationSettings = Partial<AutomationSettings>

export type PersistentAgent = {
  id: string
  user_id: string
  name: string
  is_primary: boolean
  role_description: string
  instructions: string
  model: string | null
  status: 'active' | 'paused' | 'retired'
  use_shared_memory: boolean
  allowed_tools: string[]
  created_at: string
  updated_at: string
}

export type PersistentGoal = {
  id: string
  agent_id: string
  user_id: string
  title: string
  instructions: string
  success_criteria: string
  status: 'active' | 'paused' | 'completed' | 'needs_input'
  cadence_minutes: number
  next_review_at_ms: number | null
  last_review_at_ms: number | null
  progress_summary: string
  steering_note: string | null
  revision: number
  created_at: string
  updated_at: string
}

export type ScheduledJob = {
  id: string
  user_id: string
  agent_id: string | null
  name: string
  kind: 'agent_prompt' | 'dreaming'
  prompt: string
  model: string | null
  allowed_tools: string[]
  schedule_kind: 'interval' | 'daily' | 'once'
  interval_minutes: number | null
  daily_hour: number | null
  daily_minute: number | null
  run_at_ms: number | null
  next_run_at_ms: number | null
  missed_policy: 'coalesce' | 'skip'
  enabled: boolean
  last_run_at_ms: number | null
  last_status: string | null
  last_result: string | null
  defer_reason: string | null
  revision: number
  created_at: string
  updated_at: string
}

export type AutomationActivity = {
  id: string
  user_id: string
  agent_id: string | null
  goal_id: string | null
  job_id: string | null
  kind: string
  title: string
  status: string
  summary: string
  detail: string | null
  model: string | null
  tokens_used: number | null
  elapsed_ms: number | null
  created_at: string
  finished_at: string | null
}

export type DreamMemoryChange = {
  action: 'created' | 'updated' | 'deleted'
  memory_id: string
  before_text: string | null
  after_text: string | null
  tags: string[]
}

export type DreamRunRecord = {
  id: string
  user_id: string
  status: string
  model: string | null
  created_count: number
  updated_count: number
  deleted_count: number
  changes: DreamMemoryChange[]
  memory_revision_before: number
  memory_revision_after: number
  source_cursor_ms: number
  created_at: string
  reverted_at: string | null
}

export type PendingDreamRequest = {
  id: string
  user_id: string
  created_at: string
  reason: string
  source_count: number
}

export type ZotToolEvent = {
  name: string
  summary: string
  task_id?: string | null
  ok: boolean
}

export type ZotMessage = {
  id: string
  agent_id: string
  user_id: string
  role: 'user' | 'assistant'
  kind: 'chat' | 'proactive' | 'task_update' | 'needs_input'
  content: string
  goal_id: string | null
  activity_id: string | null
  tool_events: ZotToolEvent[]
  model: string | null
  read_at_ms: number | null
  created_at_ms: number
  created_at: string
}

export type SendZotMessageResponse = {
  user_message: ZotMessage
  assistant_message: ZotMessage
}

export type ZotChatStreamEvent =
  | { type: 'user_message'; message: ZotMessage }
  | { type: 'delta'; content: string }
  | { type: 'tool'; event: ZotToolEvent }
  | { type: 'assistant_message'; message: ZotMessage }
  | { type: 'error'; message: string }
  | { type: 'done' }

export type AutomationsOverview = {
  host_name: string
  host_instance_id: string
  daemon_version: string
  settings: AutomationSettings
  host_resources?: HostResources | null
  memory_preference: MemoryPreference
  access: EffectiveAgentAccess
  admin_access: AdminAccessSummary | null
  agents: PersistentAgent[]
  goals: PersistentGoal[]
  jobs: ScheduledJob[]
  pending_dream: PendingDreamRequest | null
  dream_history: DreamRunRecord[]
  activity: AutomationActivity[]
  usage_today: {
    runs_today: number
    tokens_today: number
    active_runs: number
  }
  unread_counts?: Record<string, number>
  default_dream_prompt?: string
}

export function fetchAutomationsOverview(): Promise<AutomationsOverview> {
  return request('/api/v1/automations/overview')
}

export function updateAutomationSettings(
  patch: UpdateAutomationSettings
): Promise<AutomationSettings> {
  return request('/api/v1/automations/settings', {
    method: 'PUT',
    body: JSON.stringify(patch)
  })
}

export function pauseAutomations(): Promise<AutomationSettings> {
  return request('/api/v1/automations/pause', { method: 'POST' })
}

export function resumeAutomations(): Promise<AutomationSettings> {
  return request('/api/v1/automations/resume', { method: 'POST' })
}

export function stopAllAutomations(): Promise<AutomationSettings> {
  return request('/api/v1/automations/stop', { method: 'POST' })
}

export function saveAgentAccessDefaults(
  defaults: AgentAccessDefaults
): Promise<AdminAccessSummary> {
  return request('/api/v1/automations/access/defaults', {
    method: 'PUT',
    body: JSON.stringify(defaults)
  })
}

export function updateUserAgentAccess(
  userId: string,
  body: {
    persistent_agent_allowed: boolean | null
    additional_agents_allowed: boolean | null
    max_additional_agents: number | null
    keep_agent_ids?: string[]
  }
): Promise<AdminAccessSummary> {
  return request(`/api/v1/automations/access/users/${encodeURIComponent(userId)}`, {
    method: 'PUT',
    body: JSON.stringify(body)
  })
}

export function createPersistentAgent(body: {
  name: string
  is_primary?: boolean
  role_description?: string
  instructions?: string
  model?: string | null
  use_shared_memory?: boolean
  allowed_tools?: string[]
}): Promise<PersistentAgent> {
  return request('/api/v1/automations/agents', {
    method: 'POST',
    body: JSON.stringify(body)
  })
}

export function updatePersistentAgent(
  agentId: string,
  patch: Partial<Pick<PersistentAgent, 'name' | 'role_description' | 'instructions' | 'model' | 'use_shared_memory' | 'allowed_tools'>>
): Promise<PersistentAgent> {
  return request(`/api/v1/automations/agents/${encodeURIComponent(agentId)}`, {
    method: 'PATCH',
    body: JSON.stringify(patch)
  })
}

export function transitionPersistentAgent(
  agentId: string,
  action: 'pause' | 'resume' | 'retire' | 'restore'
): Promise<PersistentAgent> {
  return request(`/api/v1/automations/agents/${encodeURIComponent(agentId)}/${action}`, {
    method: 'POST'
  })
}

export function createPersistentGoal(
  agentId: string,
  body: {
    title: string
    instructions?: string
    success_criteria?: string
    cadence_minutes?: number
  }
): Promise<PersistentGoal> {
  return request(`/api/v1/automations/agents/${encodeURIComponent(agentId)}/goals`, {
    method: 'POST',
    body: JSON.stringify(body)
  })
}

export function updatePersistentGoal(
  goalId: string,
  patch: Partial<Pick<PersistentGoal, 'title' | 'instructions' | 'success_criteria' | 'status' | 'cadence_minutes'>>
): Promise<PersistentGoal> {
  return request(`/api/v1/automations/goals/${encodeURIComponent(goalId)}`, {
    method: 'PATCH',
    body: JSON.stringify(patch)
  })
}

export function deletePersistentGoal(goalId: string): Promise<{ deleted: boolean }> {
  return request(`/api/v1/automations/goals/${encodeURIComponent(goalId)}`, {
    method: 'DELETE'
  })
}

export function steerPersistentGoal(goalId: string, note: string): Promise<PersistentGoal> {
  return request(`/api/v1/automations/goals/${encodeURIComponent(goalId)}/steer`, {
    method: 'POST',
    body: JSON.stringify({ note })
  })
}

export function runPersistentGoal(goalId: string): Promise<AutomationActivity> {
  return request(`/api/v1/automations/goals/${encodeURIComponent(goalId)}/run`, {
    method: 'POST'
  })
}

export function createScheduledJob(body: {
  name: string
  agent_id?: string | null
  kind?: 'agent_prompt' | 'dreaming'
  prompt: string
  model?: string | null
  schedule_kind: 'interval' | 'daily' | 'once'
  interval_minutes?: number | null
  daily_hour?: number | null
  daily_minute?: number | null
  run_at_ms?: number | null
  enabled?: boolean
}): Promise<ScheduledJob> {
  return request('/api/v1/automations/jobs', {
    method: 'POST',
    body: JSON.stringify(body)
  })
}

export function updateScheduledJob(
  jobId: string,
  patch: Partial<ScheduledJob>
): Promise<ScheduledJob> {
  return request(`/api/v1/automations/jobs/${encodeURIComponent(jobId)}`, {
    method: 'PATCH',
    body: JSON.stringify(patch)
  })
}

export function deleteScheduledJob(jobId: string): Promise<{ deleted: boolean }> {
  return request(`/api/v1/automations/jobs/${encodeURIComponent(jobId)}`, {
    method: 'DELETE'
  })
}

export function runScheduledJob(jobId: string): Promise<AutomationActivity> {
  return request(`/api/v1/automations/jobs/${encodeURIComponent(jobId)}/run`, {
    method: 'POST'
  })
}

export function runDaemonDream(): Promise<DreamRunRecord> {
  return request('/api/v1/automations/dream/run', { method: 'POST' })
}

export function approveDaemonDream(): Promise<DreamRunRecord> {
  return request('/api/v1/automations/dream/approve', { method: 'POST' })
}

export function declineDaemonDream(): Promise<{ declined: boolean }> {
  return request('/api/v1/automations/dream/decline', { method: 'POST' })
}

export function revertDreamRun(runId: string): Promise<DreamRunRecord> {
  return request(`/api/v1/automations/dream/history/${encodeURIComponent(runId)}/revert`, {
    method: 'POST'
  })
}

export function cancelAutomationActivity(activityId: string): Promise<{ cancelled: boolean }> {
  return request(`/api/v1/automations/activity/${encodeURIComponent(activityId)}/cancel`, {
    method: 'POST'
  })
}

export async function fetchZotMessages(agentId: string, limit = 120): Promise<ZotMessage[]> {
  const res = await request<{ data: ZotMessage[] }>(
    `/api/v1/automations/agents/${encodeURIComponent(agentId)}/messages?limit=${limit}`
  )
  return res.data
}

export function sendZotMessage(
  agentId: string,
  content: string,
  model?: string | null
): Promise<SendZotMessageResponse> {
  return request(`/api/v1/automations/agents/${encodeURIComponent(agentId)}/messages`, {
    method: 'POST',
    body: JSON.stringify({ content, model: model || undefined })
  })
}

export async function streamZotMessage(
  agentId: string,
  content: string,
  onEvent: (event: ZotChatStreamEvent) => void,
  options?: { model?: string | null; signal?: AbortSignal }
): Promise<void> {
  const daemon = await connection()
  const response = await daemonFetch(
    `${daemon.address}/api/v1/automations/agents/${encodeURIComponent(agentId)}/messages/stream`,
    {
      method: 'POST',
      headers: {
        'Content-Type': 'application/json',
        Accept: 'text/event-stream'
      },
      body: JSON.stringify({ content, model: options?.model || undefined }),
      signal: options?.signal
    }
  )
  if (!response.ok) {
    const text = await response.text().catch(() => '')
    let message = text || `Request failed (${response.status})`
    try {
      const parsed = JSON.parse(text) as { error?: { message?: string } | string }
      if (typeof parsed.error === 'string') message = parsed.error
      else if (parsed.error?.message) message = parsed.error.message
    } catch {
      // keep raw text
    }
    throw new Error(message)
  }
  const reader = response.body?.getReader()
  if (!reader) return
  const decoder = new TextDecoder()
  let buffer = ''
  while (true) {
    const { done, value } = await reader.read()
    if (done) break
    buffer += decoder.decode(value, { stream: true })
    let idx = buffer.indexOf('\n\n')
    while (idx !== -1) {
      const rawFrame = buffer.slice(0, idx)
      buffer = buffer.slice(idx + 2)
      const dataLines = rawFrame
        .split(/\r?\n/)
        .filter((line) => line.startsWith('data:'))
        .map((line) => line.slice(5).trimStart())
      if (dataLines.length > 0) {
        const joined = dataLines.join('\n')
        try {
          const parsed = JSON.parse(joined) as ZotChatStreamEvent
          onEvent(parsed)
        } catch {
          // ignore malformed keepalive frame
        }
      }
      idx = buffer.indexOf('\n\n')
    }
  }
}

export function markZotMessagesRead(agentId: string): Promise<{ marked_read: number }> {
  return request(`/api/v1/automations/agents/${encodeURIComponent(agentId)}/messages/read`, {
    method: 'POST'
  })
}

export function clearZotMessages(agentId: string): Promise<{ deleted: number }> {
  return request(`/api/v1/automations/agents/${encodeURIComponent(agentId)}/messages`, {
    method: 'DELETE'
  })
}
