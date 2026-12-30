/**
 * Application-owned Agent mode types.
 *
 * Nothing here references an agent framework. A runtime adapter (see
 * `../native/nativeRuntime.ts`) translates runtime messages, events, and tools
 * into these shapes, so swapping the runtime touches only the adapter.
 */

/** Where a tool call runs. */
export type AgentEnvironment = 'sandbox' | 'host'

/** How much damage a tool call can do. */
export type ToolRiskLevel = 'safe' | 'read' | 'write' | 'execute' | 'destructive'

export type AgentPermissionMode = 'ask' | 'approve-for-me' | 'sandbox-only' | 'skip-permissions'

export type AgentPermissionSettings = {
  auto_approve_sandboxed_actions: boolean
  auto_approve_host_actions: boolean
  /**
   * "Approve for me": before asking, the session's own model checks each
   * sandboxed, non-destructive approval against the user's instructions and
   * approves it when it is in scope. Anything else still reaches the user.
   */
  approve_for_me?: boolean
}

/** Durable snapshot of the daemon host that executes a sensitive action. */
export type ExecutionLocation = {
  kind: 'daemon'
  daemon_instance_id: string
  daemon_display_name: string
  platform: string
  arch: string
}

export type RequestedPathAccess = {
  path: string
  write?: boolean
}

/** Privileges the agent is asking for and does not currently hold. */
export type AgentElevationRequest = {
  reason: string
  proposed_command?: string
  requested_filesystem_paths?: RequestedPathAccess[]
  requested_network_access?: boolean
  requested_host_execution?: boolean
}

export type ApprovalScope = 'once' | 'session'

export type ApprovalStatus =
  | 'pending'
  | 'approved'
  | 'denied'
  | 'expired'
  | 'consumed'
  | 'cancelled'

/** Honest description of the isolation a call received. Never embellish this. */
export type SandboxDescription = {
  backend: string
  profile: string
  isolated: boolean
  network: boolean
  workspace_path?: string | null
  detail: string
}

export type AgentApproval = {
  id: string
  session_id: string
  tool: string
  arguments: Record<string, unknown>
  arguments_hash: string
  environment: AgentEnvironment
  risk: ToolRiskLevel
  scope_key: string
  /** False for destructive and host actions: those are always one-shot. */
  allow_session_scope: boolean
  elevation: AgentElevationRequest
  summary: string
  sandbox: SandboxDescription
  execution_location: ExecutionLocation
  status: ApprovalStatus
  scope?: ApprovalScope
  note?: string
  decided_at?: string
  decided_by_client_id?: string
  created_at: string
}

/** A tool the application can execute, as published by the daemon. */
export type AgentToolDefinition = {
  name: string
  label: string
  description: string
  inputSchema: Record<string, unknown>
  risk: ToolRiskLevel
  executes: boolean
  needsWorkspace: boolean
  defaultEnvironment: AgentEnvironment
  /** Optional "Heavy" mode surface. Light mode never exposes these. */
  powerTool?: boolean
  /** The pi-shaped core, plus `request_permission`: all Light mode offers. */
  lightTool?: boolean
  /** Off until the user turns it on for a session, in either mode. */
  optIn?: boolean
}

export type AgentModelReference = {
  /** Brazier model id, e.g. `gguf:owner/repo/file.gguf`. */
  id: string
  /** Display label for the UI. */
  name?: string
  contextWindow?: number
  maxTokens?: number
}

/**
 * What a model can be trusted to do. Weak local models need argument repair and
 * sequential execution; capable ones may run calls concurrently.
 */
export type AgentModelCapabilities = {
  nativeToolCalling: boolean
  parallelToolCalling: boolean
  supportsReasoningStream: boolean
  /** gpt-oss / OpenAI Harmony wire format (functions.* tool names). */
  harmony: boolean
  reliableJson: boolean
  /** @deprecated Calls are no longer truncated; retained for compatibility. */
  maxToolsPerTurn?: number
}

export type AgentRunStatus =
  | 'idle'
  | 'running'
  | 'completed'
  | 'cancelled'
  | 'failed'
  | 'awaiting-approval'

/** A tool call an assistant message asked for. */
export type AgentToolCallSummary = {
  id: string
  name: string
  arguments: Record<string, unknown>
}

/**
 * Runtime-neutral transcript entry. This is what gets persisted, so a session
 * survives a runtime upgrade or replacement.
 */
export type AgentMessage =
  /** `steerId` marks a message given to a run while it was working. */
  | { role: 'user'; text: string; timestamp: string; steerId?: string; images?: string[] }
  | {
      role: 'assistant'
      text: string
      reasoning?: string
      toolCalls?: AgentToolCallSummary[]
      timestamp: string
      error?: string
    }
  | {
      role: 'tool'
      toolCallId: string
      tool: string
      output: string
      isError: boolean
      timestamp: string
    }
  | { role: 'system'; text: string; timestamp: string }

/** One recorded tool execution, as the daemon stored it. */
export type ToolExecutionRecord = {
  id: string
  session_id: string
  run_id?: string
  tool_call_id?: string
  tool: string
  arguments: Record<string, unknown>
  environment: string
  risk: string
  status: string
  exit_code?: number | null
  output_preview?: string
  artifact_id?: string
  truncated: boolean
  changed_paths?: string[]
  sandbox?: SandboxDescription
  approval_id?: string
  execution_location?: ExecutionLocation
  decided_by_client_id?: string
  error?: string
  duration_ms?: number
  created_at: string
}

export type AgentCompactionState = {
  compactedAt: string
  removedMessages: number
  summary: string
  /**
   * Where the narrative half came from. `deterministic` means the model was not
   * asked or did not answer, and the summary is the machine-built digest alone —
   * worth recording, because the two read very differently and a session that
   * silently lost its reasoning should be explicable afterwards.
   */
  summarySource?: 'model' | 'deterministic'
}

/** Canonical session state. The application owns this, not the runtime. */
export type AgentSessionState = {
  id: string
  title: string
  workspacePath?: string | null
  model: AgentModelReference
  runtimeId: string
  messages: AgentMessage[]
  toolExecutions: ToolExecutionRecord[]
  permissionMode: AgentPermissionMode
  permissionSettings: AgentPermissionSettings
  enabledTools?: string[]
  createdAt: string
  updatedAt: string
  lastRunStatus: AgentRunStatus
  compactionState?: AgentCompactionState
  runtimeMetadata?: Record<string, unknown>
}

// --- Events -----------------------------------------------------------------

type EventBase = {
  sessionId: string
  runId: string
  timestamp: string
  sequence: number
}

export type AgentRunStartedEvent = EventBase & { type: 'run-started' }
export type AgentPrefillProgressEvent = EventBase & {
  type: 'prefill-progress'
  total: number
  cached: number
  processed: number
  elapsedMs: number
  contextTotal?: number | null
}
export type AgentTextDeltaEvent = EventBase & {
  type: 'text-delta'
  delta: string
  /** `reasoning` when the model is streaming its thinking. */
  channel: 'text' | 'reasoning'
}
export type AgentToolCallProposedEvent = EventBase & {
  type: 'tool-call-proposed'
  toolCallId: string
  tool: string
  args: Record<string, unknown>
  environment: AgentEnvironment
  risk: ToolRiskLevel
}
export type AgentApprovalRequiredEvent = EventBase & {
  type: 'approval-required'
  toolCallId: string
  approval: AgentApproval
}
/** "Approve for me" checking an approval request against the user's instructions. */
export type AgentApprovalReviewedEvent = EventBase & {
  type: 'approval-reviewed'
  toolCallId: string
  approvalId: string
  /** `declined` means the reviewer refused it and the call will not run; `escalated` asks the user. */
  phase: 'started' | 'approved' | 'declined' | 'escalated'
  reason?: string
}
/** An approval left the pending state, whoever or whatever decided it. */
export type AgentApprovalResolvedEvent = EventBase & {
  type: 'approval-resolved'
  toolCallId: string
  approvalId: string
  status: ApprovalStatus
  decidedBy: 'user' | 'model-review' | 'system'
}
export type AgentElevationRequestedEvent = EventBase & {
  type: 'elevation-requested'
  toolCallId: string
  approvalId: string
  request: AgentElevationRequest
}
export type AgentToolStartedEvent = EventBase & {
  type: 'tool-started'
  toolCallId: string
  tool: string
  args: Record<string, unknown>
  environment: AgentEnvironment
  sandbox: SandboxDescription
}
export type AgentToolOutputEvent = EventBase & {
  type: 'tool-output'
  toolCallId: string
  tool: string
  chunk: string
}
export type AgentToolCompletedEvent = EventBase & {
  type: 'tool-completed'
  toolCallId: string
  tool: string
  environment: AgentEnvironment
  sandbox: SandboxDescription
  output: string
  truncated: boolean
  artifactId?: string
  exitCode?: number | null
  changedPaths: string[]
  durationMs: number
  executionId?: string
}
export type AgentToolFailedEvent = EventBase & {
  type: 'tool-failed'
  toolCallId: string
  tool: string
  environment: AgentEnvironment
  sandbox: SandboxDescription
  error: string
  /** True when the user or the policy refused, rather than the tool erroring. */
  denied: boolean
  durationMs: number
}
export type AgentMessageCommittedEvent = EventBase & {
  type: 'message-committed'
  message: AgentMessage
}
export type AgentRunCompletedEvent = EventBase & {
  type: 'run-completed'
  summary: AgentRunSummary
}
export type AgentRunCancelledEvent = EventBase & { type: 'run-cancelled' }
export type AgentRunFailedEvent = EventBase & { type: 'run-failed'; error: string }
export type AgentCompactedEvent = EventBase & {
  type: 'compacted'
  state: AgentCompactionState
  keptMessages?: AgentMessage[]
}
export type Delegation = {
  name?: string
  childSessionId: string
  parentRunId: string
  childRunId?: string
  model?: string
  role?: string
  prompt?: string
  task?: string
  status: string
  recoveryState?: string
  worktreePath?: string | null
  toolCount?: number
  toolActivity?: { tool: string; status: string; error?: string | null }[]
  approvals?: { approvalId: string; summary: string }[]
  approvalId?: string | null
  summary?: string
  error?: string | null
  report?: {
    filesChanged?: string[]
    commandsRun?: string[]
    verification?: {command: string; status: string; exitCode?: number | null}[]
    failures?: string[]
    truncated?: boolean
  }
}
type ChildEvent = EventBase & Partial<Delegation> & { childSessionId: string }
export type AgentSubagentStartedEvent = ChildEvent & {
  type: 'subagent-started'
  /** Parent `spawn_subagent` tool call id. */
  toolCallId: string
  childSessionId: string
  model: string
  prompt: string
}
export type AgentSubagentCompletedEvent = ChildEvent & {
  type: 'subagent-completed'
  toolCallId: string
  childSessionId: string
  model: string
  status: 'completed' | 'failed' | 'cancelled'
  summary: string
}
export type AgentModelLoadingEvent = EventBase & {
  type: 'model-loading'
  phase: string
  message: string
}

/** Live nested work from a child session, for the parent timeline. */
export type AgentSubagentProgressEvent = ChildEvent & {
  type: 'subagent-progress'
  toolCallId: string
  childSessionId: string
  activity?: {
    id: string
    tool?: string
    args?: Record<string, unknown>
    status: 'running' | 'completed' | 'failed' | 'denied' | 'awaiting-approval'
    detail?: string
    environment?: AgentEnvironment
  }
}

/** A question the run waits on until someone answers it. */
export type AgentQuestion = { runId: string; questionId: string; question: string; options: string[] }

export type AgentEvent =
  | (EventBase & AgentQuestion & { type: 'question-asked' })
  | (EventBase & { type: 'question-answered'; questionId: string; answer: string })
  | AgentRunStartedEvent
  | (EventBase & { type: 'run-resumed' | 'run-interrupted' })
  | AgentModelLoadingEvent
  | AgentPrefillProgressEvent
  | AgentTextDeltaEvent
  | AgentToolCallProposedEvent
  | AgentApprovalRequiredEvent
  | AgentApprovalReviewedEvent
  | AgentApprovalResolvedEvent
  | AgentElevationRequestedEvent
  | AgentToolStartedEvent
  | AgentToolOutputEvent
  | AgentToolCompletedEvent
  | AgentToolFailedEvent
  | AgentMessageCommittedEvent
  | AgentRunCompletedEvent
  | AgentRunCancelledEvent
  | AgentRunFailedEvent
  | AgentCompactedEvent
  | AgentSubagentStartedEvent
  | AgentSubagentCompletedEvent
  | AgentSubagentProgressEvent
  | (ChildEvent & { type: 'subagent-queued' | 'subagent-recovery' })

/** End-of-run report the UI renders. */
export type AgentRunSummary = {
  filesChanged: string[]
  commandsRun: string[]
  toolCalls: number
  /** Defined only for a requested compaction. Zero means the recent turns all fit. */
  compactedMessages?: number
  failures: string[]
  hostActions: string[]
  approvalsRequested: number
  /** The latest decision for each approval in the host report. */
  approvals?: string[]
  /** Approvals "Approve for me" granted without asking. */
  approvalsAutoApproved?: number
  text: string
}

// --- Runtime contract -------------------------------------------------------

export type AgentUserInput = {
  text: string
  /** Caller-chosen run id, so the caller can match this run's events exactly. */
  runId?: string
  /** Data URLs for images the model can see, when it supports them. */
  images?: string[]
}

export type AgentRuntimeCapabilities = {
  streaming: boolean
  toolCalls: boolean
  compaction: boolean
  cancellation: boolean
  sessionRestore: boolean
}

export type AgentRuntimeDescriptor = {
  id: string
  name: string
  version: string
  capabilities: AgentRuntimeCapabilities
}

export type CreateAgentSessionOptions = {
  sessionId: string
  model: AgentModelReference
  systemPrompt: string
  tools: AgentToolDefinition[]
  /** Prior transcript, when resuming. */
  messages?: AgentMessage[]
  capabilities: AgentModelCapabilities
  /** llama-server KV slot. Parent sessions use 0; subagents use 1..N. */
  llamaSlot?: number
  /** Skip duplicate daemon fetches when the worker already loaded the session. */
  preloaded?: PreloadedAgentSession
  preloadedInference?: PreloadedInferenceSettings
}

/** Session metadata already fetched by the worker during open-session. */
export type PreloadedAgentSession = {
  session: {
    id: string
    title: string
    workspace_path?: string | null
    permission_mode: AgentPermissionMode
    permission_settings: AgentPermissionSettings
    enabled_tools?: string[] | null
    created_at: string
    updated_at: string
    runtime_id?: string
    runtime_metadata?: Record<string, unknown> | null
  }
  tool_executions: ToolExecutionRecord[]
  sandbox: SandboxDescription
}

export type PreloadedInferenceSettings = {
  context_size: number
  max_tokens?: number | null
  enable_reasoning?: boolean
  drop_reasoning_between_turns?: boolean
  max_tool_rounds?: number | null
}

export interface AgentSession {
  readonly id: string
  run(input: AgentUserInput): AsyncIterable<AgentEvent>
  /** True from `run()` until that run has reported an outcome. */
  isBusy(): boolean
  cancel(): Promise<void>
  compact(): Promise<AgentCompactionState>
  setModel(model: AgentModelReference): Promise<void>
  setEnabledTools(toolNames: string[]): Promise<void>
  /** Apply a permission-mode change to an already-open runtime session. */
  setPermissionMode(mode: AgentPermissionMode): Promise<void>
  getState(): AgentSessionState
  /**
   * Replace the in-memory transcript (and optional system prompt) with what the
   * daemon stored. Required when reopening a session so model context matches
   * the history shown in the UI.
   */
  rehydrate(messages: AgentMessage[], systemPrompt?: string): void
  /** Reload live inference prefs (e.g. drop_reasoning_between_turns) from the daemon. */
  refreshInferencePrefs(): Promise<void>
  /** True after {@link dispose}; the worker must not rehydrate disposed sessions. */
  isDisposed(): boolean
  dispose(): Promise<void>
}

export interface AgentRuntime {
  readonly descriptor: AgentRuntimeDescriptor
  createSession(options: CreateAgentSessionOptions): Promise<AgentSession>
  restoreSession(sessionId: string): Promise<AgentSession>
  dispose(): Promise<void>
}
