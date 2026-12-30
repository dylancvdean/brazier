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
    computer_use_targets?: string[];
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
  /** Undefined on older hosts. Null when the newest run has no report. */
  lastRunSummary?: AgentRunSummary | null;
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
  opt_in?: boolean;
  /** Legacy alias returned by older daemons before Simple was renamed to Light. */
  simple_tool?: boolean;
};
export type AgentCapabilities = {
  delegation_controls?: boolean;
  manual_compaction?: boolean;
  worktree_confinement?: boolean;
  worktree_review?: boolean;
  workspace_listing?: boolean;
  can_use_computer?: boolean;
  computer_use_targets?: string[];
  computer_use_supported_targets?: string[];
  power_tools?: string[];
  sandbox_trusted?: boolean;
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

const delegationHelpers = new Set(['list_agents', 'wait_agent', 'send_message', 'stop_agent']);
const isLightTool = (tool: AgentTool) => tool.light_tool === true || tool.simple_tool === true;
const isLight = (id?: string) => id === 'light' || id === 'simple';

/** Older hosts do not advertise their defaults. Keep their list of existing grants intact. */
export function selectableTools(
  catalog: readonly AgentTool[], enabled: readonly string[] | null | undefined, runtimeId?: string,
  capabilities?: AgentCapabilities | null,
): AgentTool[] {
  const light = isLight(runtimeId) && catalog.some(isLightTool);
  return catalog.filter((tool) => {
    if (delegationHelpers.has(tool.name)) return false;
    if (tool.name === 'computer_use') return capabilities?.can_use_computer === true;
    if (enabled?.includes(tool.name)) return true;
    if (tool.opt_in) return false;
    return light ? isLightTool(tool) || tool.name.startsWith('mcp/')
      : !tool.power_tool || !!capabilities?.power_tools?.includes(tool.name);
  });
}

/** Match the daemon's default_enabled_tools when editing a new task for the first time. */
export function defaultTools(catalog: readonly AgentTool[], runtime: string | undefined,
  capabilities: AgentCapabilities | null, mode: AgentPermissionMode): string[] {
  return selectableTools(catalog, null, runtime, capabilities).filter(tool => {
    if (tool.name === 'computer_use') return !isLight(runtime) && mode !== 'sandbox-only'
      && capabilities?.sandbox_trusted && capabilities.power_tools?.includes(tool.name);
    return !tool.opt_in;
  }).map(tool => tool.name);
}

/** A phone may not know every tool in a session created on another client. Only edit the
 * visible choices. In particular, selecting all ordinary tools must never grant screen access. */
export function editTools(enabled: readonly string[], offered: readonly AgentTool[], choice: 'all' | 'none' | { toggle: string }) {
  const names = new Set(enabled);
  for (const tool of offered) {
    if (choice === 'none') names.delete(tool.name);
    else if (choice === 'all') {
      if (!tool.opt_in && tool.name !== 'computer_use') names.add(tool.name);
    } else if (tool.name === choice.toggle) {
      if (names.has(tool.name)) names.delete(tool.name);
      else names.add(tool.name);
    }
  }
  return [...names];
}

/** Daemon refusals a paired device cannot fix by itself, said in terms of what to do on the host. */
export function agentErrorText(message: string): string {
  if (message.includes('owner must authorize this workspace')) {
    return 'This account cannot use that folder. Ask the host owner to share it in Manage → Users & Devices. For the owner’s own account, open the folder in Agent on the host.';
  }
  if (message.includes('local desktop')) return 'That permission level can only be granted from the host itself.';
  return message;
}

/** Never infer workspace or network isolation just because a request lists no extra paths. */
export function approvalFacts(approval: AgentApproval) {
  const { elevation, sandbox } = approval;
  const host = approval.environment === 'host' || !!elevation.requested_host_execution;
  const isolated = !host && sandbox.isolated;
  const paths = elevation.requested_filesystem_paths ?? [];
  const screen = approval.tool === 'computer_use';
  const facts: [string, string, boolean][] = [
    ['Runs on', locationLine(approval.execution_location), false],
    ['Environment', host ? 'Host · full user privileges' : isolated ? `Sandbox · ${sandbox.backend}` : 'No sandbox', !isolated],
  ];
  if (screen) {
    const discovery = approval.arguments?.action === 'list_devices';
    if (approval.arguments?.action !== 'shutdown_device') {
      facts.push(['Shared with model', discovery ? 'Device list' : 'Screen images', false]);
    }
  } else {
    facts.push(['Tool', `${approval.tool} · ${approval.risk}`, false]);
  }
  if (paths.length || !screen) {
    const files = paths.length ? paths.map(entry => `${entry.path}${entry.write ? ' (write)' : ' (read)'}`).join(', ')
      : isolated ? 'No extra paths requested' : 'Host user permissions';
    facts.push(['Filesystem', files, paths.length > 0 || !isolated]);
  }
  facts.push(['Network', elevation.requested_network_access ? 'Outbound access requested'
    : !isolated ? 'Host network' : sandbox.network ? 'Allowed' : 'Blocked', !!elevation.requested_network_access]);
  return { host, facts };
}

export function argsPreview(tool: string, args: Record<string, unknown>): string {
  if (tool === 'computer_use') {
    return [args.action, args.target === 'ios_simulator' ? 'iOS Simulator' : args.target, args.device_id]
      .filter(value => typeof value === 'string').join(' · ') || 'Computer Use';
  }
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
export type QueuedTask = { id: string; text: string; images?: string[] };

const withImages = (images?: string[]) => images?.length ? { images } : {};

export const queuedTask = (text: string, images?: string[]): QueuedTask =>
  ({ id: 'phone-' + Date.now().toString(36) + '-' + Math.random().toString(36).slice(2, 12), text, ...withImages(images) });

export const maxTaskImages = 8;

/** Keep external URLs out of the image renderer, including in imported transcripts. */
export function isTaskImage(url: unknown): url is string {
  return typeof url === 'string' && /^data:image\/(png|jpeg|webp|gif);base64,[a-zA-Z0-9+/]/.test(url);
}

/** The host accepts eight images and limits the encoded run/steer JSON to 20 MiB. */
export function taskImageProblem(text: string, images: readonly string[]) {
  if (images.length > maxTaskImages) return 'Attach at most eight images per message.';
  if (images.some(url => !isTaskImage(url))) {
    return 'Choose JPEG, PNG, WebP or GIF images.';
  }
  // ASCII data URLs have one byte per character. Leave room for request IDs and JSON keys.
  const bytes = images.reduce((total, image) => total + image.length + 3, 0);
  if (bytes + new TextEncoder().encode(JSON.stringify(text)).length + 256 > 20 * 1024 * 1024) {
    return 'This message is over the 20 MB upload limit. Remove an image or send it separately.';
  }
  return null;
}

/** What is still waiting once the host's transcript is known. */
export function stillQueued(queue: readonly QueuedTask[], messages: readonly AgentMessage[]): QueuedTask[] {
  const read = new Set(messages.flatMap((message) => message.role === 'user' && message.steerId ? [message.steerId] : []));
  return queue.filter(({ id }) => !read.has(id));
}

function sameImages(a: readonly string[] = [], b: readonly string[] = []): boolean {
  return a.length === b.length && a.every((url, i) => url === b[i]);
}

function promptCount(text: string, messages: readonly AgentMessage[], images: string[] = []): number {
  return messages.reduce((count, message) => message.role === 'user' && message.text === text
    && sameImages(message.images, images)
    ? count + 1 : count, 0);
}

/**
 * A paired agent may keep running after switching tasks. Only a return to that
 * same run can restore a live queue. Otherwise return unread instructions as
 * editable text, dropping any that the host already committed while we were away.
 */
export function createTaskDrafts() {
  type Draft = { text: string; queued: readonly QueuedTask[]; run?: string; images?: string[] };
  const drafts = new Map<string | null, Draft>();
  const pending = new Map<string, { task: QueuedTask; priorCopies: number }>();
  return {
    // A network error can happen after the host committed a task. Keep the
    // request ID when switching sessions, even if there is no draft text.
    unconfirmed(id: string, task: QueuedTask, before: readonly AgentMessage[]) {
      pending.set(id, { task, priorCopies: promptCount(task.text, before, task.images) });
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
        || promptCount(task.text, stored, task.images) > priorCopies;
      return { text: task.text, accepted, ...withImages(task.images) };
    },
    save(id: string | null, text: string, queued: readonly QueuedTask[], run?: string, images?: string[]) {
      if (text || queued.length || images?.length) drafts.set(id, { text, queued, run, ...withImages(images) });
      else drafts.delete(id);
    },
    remove(id: string) { drafts.delete(id); pending.delete(id); },
    take(id: string | null, messages: readonly AgentMessage[] = [], run?: string): { text: string; queued: QueuedTask[]; images?: string[] } {
      const draft = drafts.get(id);
      if (!draft) return { text: '', queued: [] };
      drafts.delete(id);
      const waiting = draft.queued.length ? stillQueued(draft.queued, messages) : [];
      if (run && draft.run === run) return { text: draft.text, queued: waiting, ...withImages(draft.images) };
      const images = [...waiting.flatMap(task => task.images ?? []), ...(draft.images ?? [])];
      return { text: [...waiting.map(task => task.text), draft.text].filter(Boolean).join('\n\n'), queued: [], ...withImages(images) };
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
  if (promptCount(asked.text, stored, asked.images) >= promptCount(asked.text, shown, asked.images)) return null;
  const saved = stored.some(message => message.role === 'user' && (
    (asked.steerId && message.steerId === asked.steerId)
    || (message.text === asked.text && asked.timestamp && message.timestamp === asked.timestamp && sameImages(asked.images, message.images))
  ));
  return saved ? null : asked.text;
}

/** The view of a session as the host stored it. */
export function viewFromDetail(detail: AgentSessionDetail): AgentView {
  return {
    ...emptyView,
    summary: detail.lastRunSummary ?? null,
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

export function isContextSummary(message?: AgentMessage) {
  return message?.role === 'system' && ('activeGoal' in message || message.text?.includes('messages compacted):'));
}

/**
 * A compaction summary is newer than the messages it precedes and host
 * and phone clocks can differ. Preserve transcript order and match tool
 * IDs from the end, since the ledger outlives compacted messages.
 */
export function transcriptRows({ messages, timeline }: Pick<AgentView, 'messages' | 'timeline'>): TranscriptRow[] {
  const positions = new Map<string, number[]>();
  messages.forEach((message, index) => {
    if (message.role !== 'assistant') return;
    for (const call of message.toolCalls ?? []) {
      const indices = positions.get(call.id) ?? [];
      indices.push(index);
      positions.set(call.id, indices);
    }
  });
  // Only unlinked records need timestamps. The database records UTC seconds.
  const time = (at: string) => Date.parse(/^\d{4}-\d\d-\d\d \d\d:\d\d:\d\d$/.test(at) ? at.replace(' ', 'T') + 'Z' : at) || 0;
  const compactedAt = isContextSummary(messages[0]) ? time(messages[0]!.timestamp) : undefined;
  const linked = new Map<number, TranscriptRow[]>();
  const unlinked: { row: TranscriptRow; at: number }[] = [];
  for (let index = timeline.length - 1; index >= 0; index--) {
    const entry = timeline[index]!;
    const row = { kind: 'tool' as const, key: 't' + index + '-' + entry.toolCallId, entry };
    const position = positions.get(entry.toolCallId)?.pop();
    if (position !== undefined) {
      const group = linked.get(position) ?? [];
      group.push(row);
      linked.set(position, group);
      continue;
    }
    const at = time(entry.timestamp);
    const live = entry.status === 'running' || entry.status === 'awaiting-approval' || entry.status === 'reviewing';
    if (!live && compactedAt !== undefined && at <= compactedAt) continue;
    unlinked.push({ row, at: live || !at ? Infinity : at });
  }
  // The execution ledger arrives in order. Walk it and the transcript once.
  const rows: TranscriptRow[] = [];
  messages.forEach((message, index) => {
    if (unlinked.length && !(index === 0 && compactedAt !== undefined)) {
      const at = time(message.timestamp);
      while (unlinked.length && unlinked.at(-1)!.at < at) rows.push(unlinked.pop()!.row);
    }
    if (isVisible(message)) rows.push({ kind: 'message', key: 'm' + index, message });
    const tools = linked.get(index);
    if (tools) rows.push(...tools.reverse());
  });
  while (unlinked.length) rows.push(unlinked.pop()!.row);
  return rows;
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
      // A tool-only turn anchors its results even though it draws no bubble.
      return isVisible(message) || (message.role === 'assistant' && message.toolCalls?.length)
        ? { ...next, messages: [...next.messages, message] } : next;
    }
    case 'run-completed':
      return { ...stopped(view, event.timestamp), summary: typeof event.summary === 'object' ? event.summary : null };
    case 'run-cancelled':
      return stopped(view, event.timestamp);
    case 'run-failed':
      return { ...stopped(view, event.timestamp), error: agentErrorText(event.error) };
    case 'compacted': {
      // Both current runtimes return the complete replacement, including any
      // new summary. An older server may send just the state and no messages.
      const { summary, compactedAt, removedMessages } = event.state;
      const kept = event.keptMessages ?? view.messages.slice(removedMessages);
      const summarized = kept[0]?.role === 'system' && kept[0].text === summary;
      return { ...view, messages: !removedMessages || summarized ? kept : [
        { role: 'system', text: summary, timestamp: compactedAt }, ...kept,
      ] };
    }
    default:
      return view;
  }
}

/** A short "what was done" line for the end of a run. */
export function summaryLine(summary: AgentRunSummary): string {
  if (summary.compactedMessages != null) {
    const count = summary.compactedMessages;
    return count === 0 ? 'No older messages to compact' : `Compacted ${count} older message${count === 1 ? '' : 's'}`;
  }
  const parts = [
    `${summary.toolCalls} tool call${summary.toolCalls === 1 ? '' : 's'}`,
    summary.filesChanged.length ? `${summary.filesChanged.length} file${summary.filesChanged.length === 1 ? '' : 's'} changed` : '',
    summary.commandsRun.length ? `${summary.commandsRun.length} command${summary.commandsRun.length === 1 ? '' : 's'}` : '',
    summary.hostActions.length ? `${summary.hostActions.length} host action${summary.hostActions.length === 1 ? '' : 's'}` : '',
    summary.failures.length ? `${summary.failures.length} failed` : '',
    summary.approvalsRequested ? `${summary.approvalsRequested} approval${summary.approvalsRequested === 1 ? '' : 's'}` : '',
  ];
  if (!summary.toolCalls && !parts.slice(1).some(Boolean)) return summary.text;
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
