/**
 * The Agent screen's view of one session, as a pure reduction of the events the
 * agent core emits.
 */
import { runStatusLabel } from '../errors.ts';
import type {
  AgentApproval, AgentEvent, AgentMessage, AgentPermissionMode, AgentPermissionSettings, AgentRunSummary,
  AgentQuestion, Delegation, ExecutionLocation, SandboxDescription, ToolExecutionRecord,
} from './core/types';

export type { AgentApproval, AgentEvent, AgentMessage, AgentPermissionMode, AgentRunSummary, Delegation };

export type AgentSessionSummary = {
  runtime_metadata?: {
    kind?: string; parent_session_id?: string;
    worktree?: { source_path?: string; branch?: string; path?: string } | null;
    /** Turns whose file changes can be undone or restored. Absent on hosts without undo. */
    undo?: unknown[]; redo?: unknown[];
  } | null;
  id: string; title: string; workspace_path?: string | null; model: string; runtime_id: string;
  permission_mode: AgentPermissionMode; permission_settings: AgentPermissionSettings;
  enabled_tools?: string[] | null; last_run_status: string; created_at: string; updated_at: string;
};

/** Group a checkout with its source, without changing where a running session works. */
export function taskFolder(session: AgentSessionSummary): string {
  return session.runtime_metadata?.worktree?.source_path || session.workspace_path || '';
}

/** Match every word, including the status shown on the phone and a worktree's branch or source folder. */
export function filterTasks(
  sessions: readonly AgentSessionSummary[], query: string,
  status = (session: AgentSessionSummary) => runStatusLabel(session.last_run_status),
): readonly AgentSessionSummary[] {
  const search = query.trim().toLowerCase();
  if (!search) return sessions;
  const terms = search.split(/\s+/);
  return sessions.filter(session => {
    const tree = session.runtime_metadata?.worktree;
    const text = [session.title, session.model, session.runtime_id, session.last_run_status, status(session),
      session.workspace_path || 'No folder', tree?.source_path, tree?.path, tree?.branch].join(' ').toLowerCase();
    return terms.every(term => text.includes(term));
  });
}

export type AgentSessionDetail = {
  delegations?: Delegation[];
  session: AgentSessionSummary;
  messages: { payload: AgentMessage; created_at?: string }[];
  tool_executions: ToolExecutionRecord[];
  pending_approvals: AgentApproval[];
  /** Absent on hosts from before agents could ask questions. */
  pending_question?: AgentQuestion | null;
};
export type AgentTool = {
  name: string; label: string; description: string; risk: string; needs_workspace: boolean; power_tool?: boolean;
  /** The pi-shaped core: all a Light session offers, besides MCP tools. */
  light_tool?: boolean;
  /** Legacy alias returned by older daemons before Simple was renamed to Light. */
  simple_tool?: boolean;
};
export type AgentCapabilities = {
  delegation_controls?: boolean;
  runtimes?: { id: string; available: boolean }[];
  sandbox: { backend: string; isolated: boolean; sandboxed_execution: boolean; detail: string };
  permission_modes: AgentPermissionMode[];
  /** The mode a new task gets. Absent on hosts from before modes had different tool sets. */
  default_runtime_id?: string;
};

export type TimelineStatus = 'running' | 'reviewing' | 'awaiting-approval' | 'completed' | 'failed' | 'denied';
export type TimelineEntry = {
  runId?: string;
  approvalId?: string;
  toolCallId: string; tool: string; args: Record<string, unknown>; environment: 'sandbox' | 'host';
  status: TimelineStatus; timestamp: string;
  /** Set while "Approve for me" is checking or has allowed this call. */
  reviewNote?: string;
  sandbox?: SandboxDescription; output?: string; error?: string; exitCode?: number | null;
  changedPaths?: string[]; truncated?: boolean; durationMs?: number;
};

export type AgentView = {
  delegations: Delegation[];
  messages: AgentMessage[];
  timeline: TimelineEntry[];
  approvals: AgentApproval[];
  question: AgentQuestion | null;
  /** Assistant text and reasoning of the turn being generated. */
  streaming: string;
  reasoning: string;
  running: boolean;
  /** What the host is doing before the first token: loading the model or reading the prompt. */
  progress: string;
  summary: AgentRunSummary | null;
  error: string;
};

export const emptyView: AgentView = {
  delegations: [],
  messages: [], timeline: [], approvals: [], question: null, streaming: '', reasoning: '', running: false, progress: '',
  summary: null, error: '',
};

/** Modes a paired device may choose. `skip-permissions` needs proof from the host's own desktop. */
export const REMOTE_PERMISSION_MODES: readonly AgentPermissionMode[] = ['ask', 'approve-for-me', 'sandbox-only'];

export const PERMISSION_LABELS: Record<AgentPermissionMode, { title: string; detail: string }> = {
  ask: { title: 'Ask first', detail: 'Approve writes, commands, network use, and anything outside the workspace.' },
  'approve-for-me': {
    title: 'Approve for me',
    detail: "The task's model approves sandboxed actions that stay within your instructions. You can approve or deny any action while it checks; otherwise a refusal is final.",
  },
  'sandbox-only': { title: 'Sandbox only', detail: 'Sandboxed work runs without prompts. Host access is refused outright.' },
  'skip-permissions': { title: 'Skip permissions', detail: 'Only available from the host itself.' },
};

/** The modes this device can pick on this host, in the desktop's order. */
export function permissionModesFor(capabilities: AgentCapabilities | null): AgentPermissionMode[] {
  return REMOTE_PERMISSION_MODES.filter((mode) => !capabilities || (capabilities.permission_modes.includes(mode) &&
    (mode !== 'sandbox-only' || capabilities.sandbox.sandboxed_execution)));
}

/**
 * Tools a session can toggle: what its mode offers, plus anything the host already enabled for it.
 * Light mode offers the core and MCP tools; Heavy offers everything but the power tools, which
 * only the host turns on. An older host marks no core, so every mode gets the Heavy rule there.
 */
export function selectableTools(
  catalog: readonly AgentTool[], enabled: readonly string[] | null | undefined, runtimeId?: string,
): AgentTool[] {
  const isLightTool = (tool: AgentTool) => tool.light_tool === true || tool.simple_tool === true;
  const light = (runtimeId === 'light' || runtimeId === 'simple') && catalog.some(isLightTool);
  // The host grants these together with spawn_subagent.
  return catalog.filter((tool) => !['list_agents', 'wait_agent', 'send_message', 'stop_agent'].includes(tool.name)
    && (enabled?.includes(tool.name)
      || (light ? isLightTool(tool) || tool.name.startsWith('mcp/') : !tool.power_tool)));
}

/** Daemon refusals a paired device cannot fix by itself, said in terms of what to do on the host. */
export function agentErrorText(message: string): string {
  if (message.includes('owner must authorize this workspace')) {
    return 'This folder has not been opened on the host yet. Open it once in Agent mode in Brazier on the host, then try again.';
  }
  if (message.includes('local desktop')) return 'That permission level can only be granted from the host itself.';
  return message;
}

export function argsPreview(tool: string, args: Record<string, unknown>): string {
  if (tool === 'spawn_subagent') return Array.isArray(args.prompts) ? 'Delegate ' + args.prompts.length + ' tasks' : 'Delegate task';
  if (typeof args.command === 'string') return args.command;
  if (typeof args.path === 'string') return args.path;
  if (typeof args.from === 'string' && typeof args.to === 'string') return `${args.from} → ${args.to}`;
  if (typeof args.query === 'string') return `“${args.query}”`;
  if (typeof args.process_id === 'string') return args.process_id;
  const json = JSON.stringify(args);
  return json === '{}' ? tool : json.slice(0, 120);
}

function timelineFromRecords(records: readonly ToolExecutionRecord[]): TimelineEntry[] {
  return records.map((record) => ({
    runId: record.run_id, toolCallId: record.tool_call_id ?? record.id, tool: record.tool, args: record.arguments ?? {},
    environment: record.environment === 'host' ? 'host' : 'sandbox',
    status: record.status === 'running' || record.status === 'reviewing' || record.status === 'completed' ||
      record.status === 'denied' || record.status === 'awaiting-approval'
      ? record.status : 'failed',
    sandbox: record.sandbox, output: record.output_preview, error: record.error ?? undefined,
    exitCode: record.exit_code ?? null, changedPaths: record.changed_paths ?? [], truncated: record.truncated,
    durationMs: record.duration_ms, timestamp: record.created_at,
  }));
}

/** Another client may own a live run; only the host can report that it was interrupted. */
export function runWasInterrupted(status: string): boolean {
  return status === 'interrupted';
}

export function runIsActive(status: string): boolean {
  return status === 'running' || status === 'awaiting-approval';
}

/** Only a local stop can leave an intentional replacement in the queue. */
export function canSendFollowup(status: string, stopping: boolean): boolean {
  return status === 'completed' || (status === 'cancelled' && stopping);
}

/** A task sent while the agent works. The host reads it at the next step; `id` keeps it from arriving twice. */
export type QueuedTask = { id: string; text: string };

export const queuedTask = (text: string): QueuedTask =>
  ({ id: `phone-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 12)}`, text });

/** What is still waiting once the host's transcript is known. */
export function stillQueued(queue: readonly QueuedTask[], messages: readonly AgentMessage[]): QueuedTask[] {
  const read = new Set(messages.flatMap((message) => message.role === 'user' && message.steerId ? [message.steerId] : []));
  return queue.filter(({ id }) => !read.has(id));
}

function promptCount(text: string, messages: readonly AgentMessage[]): number {
  return messages.reduce((count, message) => message.role === 'user' && message.text === text ? count + 1 : count, 0);
}

/**
 * A paired agent may keep running after switching tasks. Only a return to that
 * same run can restore a live queue. Otherwise return unread instructions as
 * editable text, dropping any that the host already committed while we were away.
 */
export function createTaskDrafts() {
  type Draft = { text: string; queued: readonly QueuedTask[]; run?: string };
  const drafts = new Map<string | null, Draft>();
  const pending = new Map<string, { task: QueuedTask; priorCopies: number }>();
  return {
    // A network error can happen after the host committed a task. Keep the
    // request ID when switching sessions, even if there is no draft text.
    unconfirmed(id: string, task: QueuedTask, before: readonly AgentMessage[]) {
      pending.set(id, { task, priorCopies: promptCount(task.text, before) });
    },
    needsCheck(id: string) { return pending.has(id); },
    checkStart(id: string, stored: readonly AgentMessage[], runs: readonly { id: string }[]) {
      const start = pending.get(id);
      if (!start) return;
      pending.delete(id);
      const { task, priorCopies } = start;
      // Legacy hosts can lack a run record. Compare occurrences, since the
      // phone and host clocks can disagree and users can repeat a prompt.
      const accepted = runs.some(run => run.id === task.id)
        || stored.some(message => message.role === 'user' && message.steerId === task.id)
        || promptCount(task.text, stored) > priorCopies;
      return { text: task.text, accepted };
    },
    save(id: string | null, text: string, queued: readonly QueuedTask[], run?: string) {
      if (text || queued.length) drafts.set(id, { text, queued, run });
      else drafts.delete(id);
    },
    remove(id: string) { drafts.delete(id); pending.delete(id); },
    take(id: string | null, messages: readonly AgentMessage[] = [], run?: string) {
      const draft = drafts.get(id);
      if (!draft) return { text: '', queued: [] };
      drafts.delete(id);
      const waiting = draft.queued.length ? stillQueued(draft.queued, messages) : [];
      if (run && draft.run === run) return { text: draft.text, queued: waiting };
      return { text: [...waiting.map(task => task.text), draft.text].filter(Boolean).join('\n\n'), queued: [] };
    },
  };
}

/** Stream completion and foreground resync must agree on queue ownership. */
export function followupState(status: string, stopping: boolean, queued: number, error?: string | null) {
  const proceed = canSendFollowup(status, stopping);
  const replacing = proceed && queued > 0;
  return {
    proceed,
    error: replacing ? '' : (error ? agentErrorText(error) : '') || (status === 'cancelled' ? 'Task stopped.' : ''),
  };
}

/** What the "Continue" button sends after a run that did not finish. */
export const CONTINUE_PROMPT = 'Continue from where you stopped.';

/**
 * A failed task is safe to repeat only if the host lacks the last copy on screen.
 * Clocks can differ or be missing. An exact ID or timestamp also survives compaction.
 */
export function unsentPrompt(shown: readonly AgentMessage[], stored: readonly AgentMessage[]): string | null {
  const asked = shown.findLast(message => message.role === 'user');
  if (!asked) return null;
  if (promptCount(asked.text, stored) >= promptCount(asked.text, shown)) return null;
  const saved = stored.some(message => message.role === 'user' && (
    (asked.steerId && message.steerId === asked.steerId)
    || (message.text === asked.text && asked.timestamp && message.timestamp === asked.timestamp)
  ));
  return saved ? null : asked.text;
}

/** The view of a session as the host stored it. */
export function viewFromDetail(detail: AgentSessionDetail): AgentView {
  return {
    ...emptyView,
    messages: detail.messages.map((record) => ({
      ...record.payload,
      timestamp: record.payload.timestamp || record.created_at || '',
    })),
    delegations: detail.delegations ?? [],
    timeline: timelineFromRecords(detail.tool_executions), approvals: detail.pending_approvals,
    question: detail.pending_question ?? null,
  };
}

/** Assistant text worth a bubble: tool-only turns and a literal "null" from weak models are blank. */
export function assistantText(text: unknown): string {
  if (typeof text !== 'string') return '';
  const trimmed = text.trim();
  return !trimmed || trimmed === 'null' || trimmed === 'undefined' ? '' : text;
}

function isVisible(message: AgentMessage): boolean {
  if (message.role === 'tool') return false;
  if (message.role === 'system') {
    const text = typeof message.text === 'string' ? message.text : '';
    if (text.startsWith('Delegation results (tool data)')) return false;
    return Boolean(text.trim());
  }
  if (message.role !== 'assistant') return true;
  return Boolean(assistantText(message.text) || message.reasoning?.trim() || message.error?.trim());
}

export type TranscriptRow =
  | { kind: 'message'; key: string; message: AgentMessage }
  | { kind: 'tool'; key: string; entry: TimelineEntry };

/**
 * Messages and tool calls in the order they happened; a message precedes a tool call of the same instant.
 * A stored tool call's time is cut to the second, which can fall before the message that made the call (or
 * before the user's own message), so a call takes the time of the assistant message that asked for it.
 */
export function transcriptRows(view: Pick<AgentView, 'messages' | 'timeline'>): TranscriptRow[] {
  const askedAt = new Map<string, string[]>();
  for (const message of view.messages) {
    if (message.role !== 'assistant') continue;
    for (const call of message.toolCalls ?? []) {
      const times = askedAt.get(call.id) ?? [];
      times.push(message.timestamp);
      askedAt.set(call.id, times);
    }
  }
  // Messages carry ISO timestamps; stored tool calls carry the host database's `YYYY-MM-DD HH:MM:SS` (UTC).
  const time = (at: string) => Date.parse(/^\d{4}-\d\d-\d\d \d\d:\d\d:\d\d$/.test(at) ? `${at.replace(' ', 'T')}Z` : at) || 0;
  const rows = [
    ...view.messages.flatMap((message, index) => isVisible(message)
      ? [{ row: { kind: 'message' as const, key: `m${index}`, message }, at: time(message.timestamp), order: 0, index }] : []),
    ...view.timeline.map((entry, index) => ({
      row: { kind: 'tool' as const, key: `t${index}-${entry.toolCallId}`, entry },
      at: time(askedAt.get(entry.toolCallId)?.shift() ?? entry.timestamp), order: 1, index,
    })),
  ];
  rows.sort((a, b) => a.at - b.at || a.order - b.order || a.index - b.index);
  return rows.map(({ row }) => row);
}

// Older records without run ids fall back to the most recent matching call.
const patchRun = (runId: string) => (view: AgentView, toolCallId: string, change: Partial<TimelineEntry>): AgentView => {
  const index = view.timeline.findLastIndex(entry => entry.toolCallId === toolCallId && (!entry.runId || entry.runId === runId));
  if (index < 0) return view;
  const timeline = [...view.timeline];
  timeline[index] = { ...timeline[index], ...change };
  return { ...view, timeline };
};

/** A run that ended at `at`. Text of a reply it was still writing stays, as the run stored it. */
const stopped = (view: AgentView, at: string): AgentView => ({
  ...view, running: false, streaming: '', reasoning: '', approvals: [], question: null, progress: '',
  messages: assistantText(view.streaming).trim() ? [...view.messages, {
    role: 'assistant', text: view.streaming, ...(view.reasoning.trim() ? { reasoning: view.reasoning } : {}), timestamp: at,
  }] : view.messages,
  // Nothing is still running once the run ends, whatever the last event said.
  timeline: view.timeline.map((entry) => ['running', 'reviewing', 'awaiting-approval'].includes(entry.status)
    ? { ...entry, status: 'failed' as const, error: entry.error ?? 'Stopped before it finished.' } : entry),
});

/** Reduce one agent event into the view. */
export function applyEvent(view: AgentView, event: AgentEvent): AgentView {
  const patch = patchRun(event.runId);
  switch (event.type) {
    case 'run-interrupted':
      return stopped({ ...view, streaming: '' }, event.timestamp);
    case 'run-resumed':
    case 'run-started':
      return { ...view, running: true, summary: null, streaming: '', reasoning: '', progress: '', error: '' };
    case 'model-loading':
      return { ...view, progress: event.message };
    case 'prefill-progress':
      return { ...view, progress: event.total > 0
        ? `Reading the task… ${Math.min(100, Math.round(100 * (event.cached + event.processed) / event.total))}%` : '' };
    case 'text-delta':
      return event.channel === 'reasoning'
        ? { ...view, progress: '', reasoning: view.reasoning + event.delta }
        : { ...view, progress: '', streaming: view.streaming + event.delta };
    case 'tool-started': {
      // The call is announced again once approved; keep the note of a review that approved it.
      const sameCall = (entry: TimelineEntry) => entry.toolCallId === event.toolCallId && entry.runId === event.runId;
      const reviewed = view.timeline.find(entry => sameCall(entry) && entry.status === 'running');
      return {
        ...view, progress: '', timeline: [...view.timeline.filter(entry => !sameCall(entry)), {
          runId: event.runId, toolCallId: event.toolCallId, tool: event.tool, args: event.args, environment: event.environment,
          status: 'running', sandbox: event.sandbox, timestamp: event.timestamp,
          ...(reviewed?.reviewNote ? { reviewNote: reviewed.reviewNote } : {}),
        }],
      };
    }
    case 'tool-output': {
      const entry = view.timeline.findLast(item => item.toolCallId === event.toolCallId && (!item.runId || item.runId === event.runId));
      return entry ? patch(view, event.toolCallId, { output: (entry.output ?? '') + event.chunk }) : view;
    }
    case 'approval-reviewed':
      return patch(view, event.toolCallId, {
        approvalId: event.approvalId,
        ...(event.phase === 'started'
          ? { status: 'reviewing' as const, reviewNote: 'Reviewer is evaluating this action. You can approve or deny it now instead.' }
          : event.phase === 'approved'
            ? { status: 'running' as const, reviewNote: event.reason ? `Approved for you: ${event.reason}` : 'Approved for you.' }
            : event.phase === 'declined'
              ? { status: 'failed' as const, reviewNote: event.reason ? `Reviewer declined: ${event.reason}` : 'Reviewer declined this action.' }
              : { status: 'awaiting-approval' as const, reviewNote: event.reason ? `Needs you: ${event.reason}` : 'Needs your decision.' }),
      });
    case 'question-asked':
      return { ...view, progress: '', question: {
        runId: event.runId, questionId: event.questionId, question: event.question, options: event.options,
      } };
    case 'question-answered':
      return { ...view, question: null };
    case 'approval-required': {
      const approvals = view.approvals.some((entry) => entry.id === event.approval.id)
        ? view.approvals : [...view.approvals, event.approval];
      return patch({ ...view, approvals, progress: '' }, event.toolCallId,
        { approvalId: event.approval.id, status: 'awaiting-approval', environment: event.approval.environment });
    }
    case 'approval-resolved': {
      const next = { ...view, approvals: view.approvals.filter(entry => entry.id !== event.approvalId) };
      const entry = view.timeline.findLast(item => item.toolCallId === event.toolCallId &&
        (!item.runId || item.runId === event.runId));
      // A replay can include a resolution for a call already completed in the snapshot.
      if (!entry || !['awaiting-approval', 'reviewing'].includes(entry.status)) return next;
      const status = event.status === 'approved' || event.status === 'consumed' ? 'running'
        : event.status === 'denied' ? 'denied' : 'failed';
      return patch(next, event.toolCallId, { status, reviewNote: undefined });
    }
    case 'tool-completed':
      return patch(view, event.toolCallId, {
        status: 'completed', environment: event.environment, sandbox: event.sandbox, output: event.output,
        exitCode: event.exitCode, changedPaths: event.changedPaths, truncated: event.truncated, durationMs: event.durationMs,
      });
    case 'tool-failed':
      return patch(view, event.toolCallId, {
        status: event.denied ? 'denied' : 'failed', environment: event.environment, sandbox: event.sandbox,
        error: event.error, durationMs: event.durationMs,
      });
    case 'subagent-queued':
    case 'subagent-started':
    case 'subagent-progress':
    case 'subagent-recovery':
    case 'subagent-completed': {
      const prior = view.delegations.find(d => d.childSessionId === event.childSessionId);
      const legacy = event.type === 'subagent-progress' ? event.activity : undefined;
      const restart = event.type === 'subagent-started' || event.type === 'subagent-queued';
      const status = event.status ?? (event.type === 'subagent-queued' ? 'queued'
        : event.type === 'subagent-recovery' && event.recoveryState === 'needs-review' ? 'interrupted'
        : legacy?.status === 'awaiting-approval' ? 'awaiting-approval' : 'running');
      const child: Delegation = {
        ...(restart ? { name: prior?.name, role: prior?.role, task: prior?.task } : prior),
        ...event, parentRunId: event.parentRunId ?? event.runId, status,
      };
      if (legacy?.tool) child.toolActivity = [{ tool: legacy.tool, status: legacy.status }];
      if (status !== 'awaiting-approval' && !(status === 'running' && (event.approvalId || event.approvals?.length))) {
        child.approvals = [];
        child.approvalId = null;
      }
      return { ...view, delegations: prior
        ? view.delegations.map(d => d === prior ? child : d) : [...view.delegations, child] };
    }
    case 'message-committed': {
      // The composer already showed the user's own turn.
      if (event.message.role === 'user') {
        // Except one the run picked up from the queue, which a replay can repeat.
        const { steerId } = event.message;
        return !steerId || view.messages.some(m => m.role === 'user' && m.steerId === steerId)
          ? view : { ...view, messages: [...view.messages, event.message] };
      }
      const next = event.message.role === 'assistant' ? { ...view, streaming: '', reasoning: '' } : view;
      // Replay after reopening or foreground resume still consumes deltas for saved messages.
      const message = event.message;
      if (message.role === 'assistant' && view.messages.some(m => m.role === 'assistant' &&
        m.timestamp === message.timestamp && (m.text ?? '') === (message.text ?? '') &&
        (m.reasoning ?? '') === (message.reasoning ?? '') && (m.error ?? '') === (message.error ?? '') &&
        JSON.stringify(m.toolCalls ?? null) === JSON.stringify(message.toolCalls ?? null))) return next;
      if (message.role === 'system' && view.messages.some(m => m.role === 'system' &&
        m.timestamp === message.timestamp && (m.text ?? '') === (message.text ?? ''))) return next;
      return isVisible(event.message) ? { ...next, messages: [...next.messages, event.message] } : next;
    }
    case 'run-completed':
      // Desktop hosts send a text summary and separate counts, older cores send an object.
      return { ...stopped(view, event.timestamp), summary: typeof event.summary === 'object' ? event.summary : null };
    case 'run-cancelled':
      return stopped(view, event.timestamp);
    case 'run-failed':
      return { ...stopped(view, event.timestamp), error: agentErrorText(event.error) };
    case 'compacted':
      return {
        ...view, messages: [
          { role: 'system', text: event.state.summary, timestamp: event.state.compactedAt },
          ...(event.keptMessages ?? view.messages.slice(-6)),
        ],
      };
    default:
      return view;
  }
}

/** A short "what was done" line for the end of a run. */
export function summaryLine(summary: AgentRunSummary): string {
  const parts = [
    `${summary.toolCalls} tool call${summary.toolCalls === 1 ? '' : 's'}`,
    summary.filesChanged.length ? `${summary.filesChanged.length} file${summary.filesChanged.length === 1 ? '' : 's'} changed` : '',
    summary.failures.length ? `${summary.failures.length} failed` : '',
    summary.approvalsRequested ? `${summary.approvalsRequested} approval${summary.approvalsRequested === 1 ? '' : 's'}` : '',
  ];
  return parts.filter(Boolean).join(' · ');
}

export type ExecutionLocationLine = Pick<ExecutionLocation, 'daemon_display_name' | 'platform' | 'arch'>;
export const locationLine = (location: ExecutionLocationLine) =>
  `${location.daemon_display_name} · ${location.platform}/${location.arch}`;

// Matches brazier_protocol::agent_types::subagent_name, including replayed sessions.
export function subagentName(id: string): string {
  const names = ['Ash', 'Birch', 'Cedar', 'Elm', 'Fern', 'Iris', 'Jade', 'Lark',
    'Maple', 'Nova', 'Oak', 'Pine', 'Reed', 'Sage', 'Vale', 'Wren'];
  if (!/^[a-f0-9]{4}/i.test(id)) return 'Agent ' + id.slice(0, 6);
  const seed = parseInt(id.slice(0, 4), 16);
  return names[seed >> 12] + ' ' + String(seed & 0xfff).padStart(3, '0');
}
