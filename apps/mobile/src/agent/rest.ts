/** Agent routes of a paired host. Every one of them needs the key's `agent` scope. */
import { checkFrame, deviceFromBoot, screenNames, usableScreen, type BootedDevice, type Devices,
  type DeviceTarget, type ScreenAction, type ScreenFrame, type ScreenSession, type ScreenTarget } from './computer.ts';
import { connectionError, consumeEventStream, CHAT_STALL_MS, DaemonError, UnreachableError, type Credential } from '../api.ts';
import {
  agentErrorText, runIsActive, type AgentEvent, type AgentRunSummary, type AgentApproval, type AgentCapabilities, type AgentPermissionMode, type AgentSessionDetail,
  type AgentSessionSummary, type AgentTool, type QueuedTask,
} from './state.ts';

export type WorktreeReview = {
  revision: {
    worktree: { source_path: string; path: string; branch: string };
    tree: string; base: string; source_head: string;
  };
  changed_paths: string[];
  source_clean: boolean;
};

export type WorktreeCleanup = {
  taskId: string; path: string; branch: string; exists: boolean;
  has_discardable_changes: boolean; cleanup_revision?: string;
  uncommitted_paths?: string[]; uncommitted_count?: number;
};

type HostRun = { canResume?: boolean; id: string; status: string; error?: string | null };
type RunEvent = AgentEvent & { sequence: number };
// Desktop sends flat counts and a plain text summary. The older runtime
// supplies a nested report. Normalize once at the API boundary.
type HostCompletion = Omit<Extract<RunEvent, { type: 'run-completed' }>, 'summary'> & {
  approvals?: Record<string, unknown>[];
  summary?: string | AgentRunSummary; tool_call_count?: number; tool_calls?: unknown[];
  files_changed?: string[]; commands_run?: string[]; host_actions?: string[]; failures?: string[];
  approvals_requested?: number; approvals_auto_approved?: number; compacted_messages?: number;
};
type HostEvent = Exclude<RunEvent, { type: 'run-completed' }> | HostCompletion;

function approvalResults(entries: HostCompletion['approvals']) {
  const byId = new Map<string, { tool: string; decision: string }>();
  if (!Array.isArray(entries)) return [];
  for (const row of entries) {
    if (!row || typeof row.approval_id !== 'string') continue;
    const tool = typeof row.tool === 'string' ? row.tool.replaceAll('_', ' ')
      : byId.get(row.approval_id)?.tool || 'Tool';
    const decision = row.auto_approved === true ? 'auto-approved' : row.status ?? row.decision ?? row.phase;
    if (typeof decision === 'string') byId.set(row.approval_id, { tool, decision });
  }
  return [...byId.values()].map(({ tool, decision }) => tool + ' · ' + decision.replaceAll('_', ' '));
}

function runSummary(event: HostCompletion): AgentRunSummary {
  const strings = (value: unknown) => Array.isArray(value) ? value.filter((item): item is string => typeof item === 'string') : [];
  if (event.summary && typeof event.summary === 'object') {
    const report = event.summary;
    return { ...report, text: typeof report.text === 'string' ? report.text : '',
      toolCalls: report.toolCalls ?? 0, approvalsRequested: report.approvalsRequested ?? 0,
      filesChanged: strings(report.filesChanged), commandsRun: strings(report.commandsRun),
      hostActions: strings(report.hostActions), failures: strings(report.failures),
      ...(report.approvals ? { approvals: strings(report.approvals) } : {}) };
  }
  return {
    text: event.summary ?? '', toolCalls: event.tool_call_count ?? event.tool_calls?.length ?? 0,
    filesChanged: strings(event.files_changed), commandsRun: strings(event.commands_run),
    hostActions: strings(event.host_actions), failures: strings(event.failures),
    approvals: approvalResults(event.approvals),
    approvalsRequested: event.approvals_requested ?? 0, approvalsAutoApproved: event.approvals_auto_approved ?? 0,
    compactedMessages: event.compacted_messages,
  };
}

function runEvent(event: HostEvent): RunEvent {
  return event.type === 'run-completed' ? { ...event, summary: runSummary(event) } : event;
}

type Init = { signal?: AbortSignal; method?: string; body?: string; headers?: Record<string, string>; credentials?: 'omit'; redirect?: 'error' };
export type AgentFetch = (url: string, init: Init) => Promise<Pick<Response, 'ok' | 'status' | 'json'> & { body?: ReadableStream<Uint8Array> | null }>;

export type SessionDraft = {
  runtime_id?: 'light' | 'heavy' | 'simple' | 'powerful';
  title: string; workspace_path: string | null; model: string; permission_mode: AgentPermissionMode;
  enabled_tools?: string[];
  computer_use_targets?: string[];
  confine_to_worktree?: boolean;
};

const REQUEST_TIMEOUT_MS = 15_000;

function timedSignal(parent?: AbortSignal, ms = REQUEST_TIMEOUT_MS) {
  const controller = new AbortController();
  let timedOut = false;
  const onParentAbort = () => controller.abort();
  if (parent) {
    if (parent.aborted) controller.abort();
    else parent.addEventListener('abort', onParentAbort, { once: true });
  }
  const timer = setTimeout(() => {
    timedOut = true;
    controller.abort();
  }, ms);
  return {
    signal: controller.signal,
    didTimeout: () => timedOut,
    clear: () => {
      clearTimeout(timer);
      parent?.removeEventListener('abort', onParentAbort);
    },
  };
}

export function agentApi(fetch: AgentFetch, credential: Credential) {
  async function call<T>(path: string, method = 'GET', body?: unknown, signal?: AbortSignal, timeout = REQUEST_TIMEOUT_MS): Promise<T> {
    const request = timedSignal(signal, timeout);
    try {
      const response = await fetch(credential.origin + path, {
        method, signal: request.signal, credentials: 'omit', redirect: 'error',
        headers: { authorization: `Bearer ${credential.apiKey}`, ...(body === undefined ? {} : { 'content-type': 'application/json' }) },
        ...(body === undefined ? {} : { body: JSON.stringify(body) }),
      });
      // Keep the timeout and caller's cancellation connected until the body
      // has arrived. Headers alone cannot complete a session refresh.
      if (response.ok) return (response.status === 204 ? undefined : await response.json()) as T;
      const payload = await response.json().catch(() => null) as { error?: { message?: string } } | null;
      if (response.status === 401) throw new DaemonError('This device is no longer authorized. Pair again.', 401);
      throw new DaemonError(
        agentErrorText(payload?.error?.message ?? `The host returned HTTP ${response.status}.`), response.status);
    } catch (error) {
      if (error instanceof DaemonError || signal?.aborted) throw error;
      if (request.didTimeout()) {
        throw new UnreachableError('The host did not answer. Check the network and that Brazier is running there.');
      }
      if (error instanceof SyntaxError) throw new DaemonError('The host returned an invalid task response.');
      throw connectionError(error);
    } finally {
      request.clear();
    }
  }

  const screens = '/api/v1/computer/sessions';
  const screenPath = (id: string) => screens + '/' + encodeURIComponent(id);
  const sessionPath = (id: string) => `/api/v1/agent/sessions/${encodeURIComponent(id)}`;
  const session = async (id: string, signal?: AbortSignal): Promise<AgentSessionDetail> => {
    const { last_run_completion: report, ...detail } = await call<
      Omit<AgentSessionDetail, 'lastRunSummary'> & { last_run_completion?: HostCompletion | null }
    >(sessionPath(id), 'GET', undefined, signal);
    if (report === undefined) return detail;
    const current = detail.session.last_run_status === 'completed' && report?.type === 'run-completed'
      && report.sessionId === id && detail.session.id === id;
    return { ...detail, lastRunSummary: current ? runSummary(report) : null };
  };
  const runPath = (id: string, run: string) => sessionPath(id) + '/runs/' + encodeURIComponent(run);
  const runs = async (id: string, signal?: AbortSignal) => (await call<{ data: HostRun[] }>(sessionPath(id) + '/runs', 'GET', undefined, signal)).data;

  // A terminal run must always be paired with a transcript at least as fresh as
  // its final event. Otherwise a returning phone can miss a reply or replay a steer.
  async function snapshot(id: string, signal?: AbortSignal) {
    const allRuns = await runs(id, signal).catch((error) => {
      if (error instanceof DaemonError && (error.status === 404 || error.status === 405)) return [];
      throw error;
    });
    const detail = await session(id, signal);
    return { detail, runs: allRuns, liveRun: allRuns.find(run => runIsActive(run.status)) };
  }

  return {
    capabilities: (signal?: AbortSignal) => call<AgentCapabilities>('/api/v1/agent/capabilities', 'GET', undefined, signal),
    workspaces: async (signal?: AbortSignal) => {
      const { data } = await call<{ data: string[] }>('/api/v1/agent/workspace', 'GET', undefined, signal);
      if (!Array.isArray(data) || !data.every(path => typeof path === 'string' && path)) {
        throw new DaemonError('The host returned an invalid folder list.');
      }
      return [...new Set(data)];
    },
    tools: async (signal?: AbortSignal) => (await call<{ data: AgentTool[] }>('/api/v1/agent/tools', 'GET', undefined, signal)).data,
    async reviewWorktree(task: AgentSessionSummary, signal?: AbortSignal) {
      const { review, running } = await call<{ review?: WorktreeReview; running?: boolean }>(
        sessionPath(task.id) + '/worktree?review=true', 'GET', undefined, signal, 60_000);
      const saved = task.runtime_metadata?.worktree;
      const target = review?.revision?.worktree;
      if (!review || !saved?.source_path || !target?.path || target.path !== task.workspace_path ||
          target.source_path !== saved.source_path || target.branch !== saved.branch ||
          !review.revision.tree || !review.revision.base || !review.revision.source_head ||
          !Array.isArray(review.changed_paths) || review.changed_paths.some(path => typeof path !== 'string') ||
          typeof review.source_clean !== 'boolean' || typeof running !== 'boolean') {
        throw new DaemonError('The host could not verify this worktree. Reopen the task before applying changes.');
      }
      return { review, running };
    },
    applyWorktree: (id: string, expected: WorktreeReview['revision']) =>
      call<{ session: AgentSessionSummary; changed_paths: string[]; already_up_to_date: boolean }>(
        sessionPath(id) + '/apply-worktree', 'POST', { expected_revision: expected }, undefined, 60_000),
    compact: (id: string) => call<HostRun>(sessionPath(id) + '/compact', 'POST', {}),
    async devices(signal?: AbortSignal) {
      const list = await call<Devices>('/api/v1/computer/devices', 'GET', undefined, signal, 30_000);
      if (!list?.android && !list?.browser && !list?.ios_simulator) {
        throw new DaemonError('The host did not return a device list. Refresh or update Brazier on the host.');
      }
      // Older hosts can omit the lists for unavailable SDKs.
      if (list.android) {
        const { devices, avds } = list.android;
        list.android.devices = Array.isArray(devices) ? devices.filter(d => typeof d?.serial === 'string' && d.serial) : [];
        list.android.avds = Array.isArray(avds) ? avds.filter(name => typeof name === 'string' && name) : [];
      }
      if (list.ios_simulator) {
        const { devices } = list.ios_simulator;
        list.ios_simulator.devices = Array.isArray(devices) ? devices.filter(d => typeof d?.udid === 'string' && d.udid) : [];
      }
      if (!Array.isArray(list.supported_targets)) delete list.supported_targets;
      return list;
    },
    async agentScreens(id: string, signal?: AbortSignal) {
      const result = await call<{ sessions: ScreenSession[] }>(sessionPath(id) + '/computer', 'GET', undefined, signal);
      if (!Array.isArray(result?.sessions)) throw new DaemonError('The host did not return this task’s screens. Refresh to try again.');
      return result.sessions.filter(usableScreen);
    },
    boot: async (target: DeviceTarget, id: string, signal?: AbortSignal) =>
      deviceFromBoot(await call<BootedDevice>('/api/v1/computer/devices/boot', 'POST',
        { target, id, headless: true }, signal, 150_000), target),
    shutdown: (target: DeviceTarget, id: string, signal?: AbortSignal) =>
      call<unknown>('/api/v1/computer/devices/shutdown', 'POST', { target, id }, signal, 45_000),
    createScreen: async (target: ScreenTarget, device_id?: string) => {
      if (target !== 'browser' && !device_id) throw new DaemonError('Choose a running device.');
      const session = await call<ScreenSession>(screens, 'POST', {
        title: screenNames[target] + ' Live', permission_mode: 'ask', target, ...(device_id ? { device_id } : {}),
      }, undefined, 45_000);
      if (!usableScreen(session) || session.target !== target || (device_id && session.device_id !== device_id)) {
        throw new DaemonError('The host returned a different screen. Refresh the list.');
      }
      return session;
    },
    preview: (id: string, signal: AbortSignal, since = '') => call<ScreenFrame>(
      screenPath(id) + '/preview?since=' + encodeURIComponent(since), 'POST', {}, signal),
    interact: async (id: string, action: ScreenAction, signal?: AbortSignal) => checkFrame(await call<ScreenFrame>(
      '/api/v1/computer/exec', 'POST', { session_id: id, action, user_initiated: true, settle_delay_ms: 80 }, signal, 30_000)),
    closeScreen: (id: string) => call<void>(screenPath(id), 'DELETE'),
    /** Sessions visible to this paired user (excluding delegated subagent sessions). */
    sessions: async (signal?: AbortSignal) => (await call<{ data: AgentSessionSummary[] }>('/api/v1/agent/sessions?summary=true', 'GET', undefined, signal)).data
      .filter(session => session.runtime_metadata?.kind !== 'subagent'),
    manageChild: (session: string, run: string, child: string, action:
      | { action: 'message'; childRunId?: string; message: string }
      | { action: 'stop'; childRunId?: string }) =>
      call<unknown>(runPath(session, run) + '/delegations/' + encodeURIComponent(child), 'POST', action),
    session, runs, snapshot,
    start: (id: string, text: string, runId?: string, images?: string[]) =>
      call<HostRun>(sessionPath(id) + '/runs', 'POST', { text, ...(runId ? { runId } : {}),
        ...(images?.length ? { images } : {}) }, undefined, images?.length ? 60_000 : REQUEST_TIMEOUT_MS),
    steer: (id: string, run: string, task: QueuedTask) => call<unknown>(runPath(id, run) + '/steer', 'POST', task, undefined,
      task.images?.length ? 60_000 : REQUEST_TIMEOUT_MS),
    unsteer: (id: string, run: string, task: string) =>
      call<unknown>(runPath(id, run) + '/steer/' + encodeURIComponent(task), 'DELETE'),
    answer: (id: string, run: string, question: string, answer: string) =>
      call<unknown>(runPath(id, run) + '/questions/' + encodeURIComponent(question), 'POST', { answer }),
    stop: (id: string, run: string) => call<HostRun>(runPath(id, run) + '/cancel', 'POST', {}),
    resume: (id: string, run: string) => call<HostRun>(runPath(id, run) + '/resume', 'POST', {}),
    async events(
      id: string,
      run: string,
      after: number,
      signal: AbortSignal,
      receive: (event: RunEvent) => void,
      onConnected?: () => void,
    ) {
      // Connections woken from app suspension can hang indefinitely before headers arrive.
      const connect = timedSignal(signal);
      let response: Awaited<ReturnType<AgentFetch>>;
      try {
        response = await fetch(credential.origin + runPath(id, run) + '/events?after=' + after, {
          method: 'GET', signal: connect.signal, credentials: 'omit', redirect: 'error',
          headers: { authorization: 'Bearer ' + credential.apiKey, accept: 'text/event-stream' },
        });
      } catch (error) {
        if (connect.didTimeout()) {
          throw new UnreachableError('The host did not answer. Check the network and that Brazier is running there.');
        }
        if (signal.aborted) throw new DaemonError('Stream stopped.');
        throw connectionError(error);
      } finally {
        connect.clear();
      }
      if (!response.ok) throw new DaemonError('Cannot follow task (' + response.status + ').', response.status);
      onConnected?.();
      // An already-terminal run with no newer events closes immediately; some mobile stacks yield a null body.
      if (!response.body) return;
      await consumeEventStream<HostEvent>(response.body, signal, event => {
        if (!signal.aborted && event.sequence > after) receive(runEvent(event));
        return false;
      }, CHAT_STALL_MS);
    },
    waitPath: (id: string, run: string, waitSeconds = 3600) =>
      `${runPath(id, run)}/wait?wait=${Math.max(1, Math.min(3600, Math.trunc(waitSeconds)))}`,
    async openSession(id: string, isRunningHere: () => boolean) {
      const current = await snapshot(id);
      if (current.liveRun) return { ...current, runningElsewhere: true, interrupted: false };
      if (runIsActive(current.detail.session.last_run_status) && !isRunningHere()) {
        try {
          await call(sessionPath(id) + '/cancel?legacy_only=true', 'POST', {});
        } catch (error) {
          if (error instanceof DaemonError && error.status === 409) {
            const latest = await snapshot(id);
            return { ...latest, runningElsewhere: !!latest.liveRun, interrupted: false };
          }
          throw error;
        }
        return { ...current, detail: await session(id), runningElsewhere: false, interrupted: true };
      }
      return { ...current, runningElsewhere: false, interrupted: false };
    },
    /**
     * Never sends `confirm_elevated_permissions` or asks for host auto-approval: those need proof
     * from the host's own desktop, which a paired device cannot give.
     */
    createSession: (draft: SessionDraft) => call<AgentSessionSummary>('/api/v1/agent/sessions', 'POST', {
      ...draft, permission_settings: { auto_approve_sandboxed_actions: true, auto_approve_host_actions: false },
    }),
    patchSession: (
      id: string,
      patch: {
        title?: string;
        model?: string;
        permission_mode?: AgentPermissionMode;
        enabled_tools?: string[];
        computer_use_targets?: string[];
        workspace_path?: string;
      },
    ) => call<AgentSessionSummary>(`/api/v1/agent/sessions/${encodeURIComponent(id)}`, 'PATCH', patch),
    setWorkspace: (id: string, workspace_path: string) =>
      call<AgentSessionSummary>(`/api/v1/agent/sessions/${encodeURIComponent(id)}`, 'PATCH', { workspace_path }),
    async reviewCleanup(task: AgentSessionSummary, signal?: AbortSignal): Promise<WorktreeCleanup | null> {
      const saved = task.runtime_metadata?.worktree;
      const { worktree, live } = await call<{
        worktree: Omit<WorktreeCleanup, 'taskId'> & { source_path: string } | null;
        live?: { session_id?: string; running?: boolean };
      }>(sessionPath(task.id) + '/worktree', 'GET', undefined, signal, 60_000);
      if (worktree === null && !saved) return null;
      if (!worktree?.path || !saved || worktree.path !== task.workspace_path || worktree.branch !== saved.branch ||
          worktree.source_path !== saved.source_path || typeof worktree.branch !== 'string' || typeof worktree.exists !== 'boolean' ||
          (worktree.cleanup_revision != null && typeof worktree.cleanup_revision !== 'string') ||
          (worktree.uncommitted_paths != null && (!Array.isArray(worktree.uncommitted_paths) ||
            worktree.uncommitted_paths.some(path => typeof path !== 'string'))) ||
          typeof worktree.has_discardable_changes !== 'boolean' || live?.session_id !== task.id) {
        throw new DaemonError('This task’s worktree changed. Reopen the task before deleting it.');
      }
      if (live.running) throw new DaemonError('Stop this task before deleting it.');
      if (worktree.has_discardable_changes && !worktree.cleanup_revision) {
        throw new DaemonError('This task has unapplied changes. Review them on the host or update Brazier there before discarding them.');
      }
      return { ...worktree, taskId: task.id };
    },
    async deleteSession(id: string, reviewed?: WorktreeCleanup | null, discard = false) {
      if ((reviewed && reviewed.taskId !== id) ||
          (discard && (!reviewed?.cleanup_revision || !reviewed.has_discardable_changes))) {
        throw new DaemonError('Review this task’s worktree before discarding changes.');
      }
      const revision = reviewed?.cleanup_revision;
      const query = revision ? '?expected_cleanup_revision=' + encodeURIComponent(revision) +
        (discard ? '&discard_unapplied=true' : '') : '';
      return call<void>(sessionPath(id) + query, 'DELETE', undefined, undefined, 60_000);
    },
    /** Copies a task and its history so another direction can be tried. */
    fork: async (id: string) => {
      try {
        return await call<AgentSessionSummary>(sessionPath(id) + '/fork', 'POST', {});
      } catch (cause) {
        // A host without this route answers with a bare status; a missing task comes with an explanation.
        if (cause instanceof DaemonError && (cause.status === 404 || cause.status === 405)
          && cause.message === `The host returned HTTP ${cause.status}.`) {
          throw new DaemonError('Update Brazier on the host to fork tasks.', cause.status);
        }
        throw cause;
      }
    },
    /** Puts files back as they were before the last turn that changed them, or restores what was undone. */
    changeFiles: (id: string, step: 'undo' | 'redo') =>
      call<{ session: AgentSessionSummary; changed_paths: string[] }>(`${sessionPath(id)}/${step}`, 'POST'),
    /** Checks the folder exists on the host and that its owner has opened it to paired devices. */
    decide: (approval: AgentApproval, decision: 'approve' | 'deny', scope?: 'once' | 'session') =>
      call<AgentApproval>(`/api/v1/agent/approvals/${encodeURIComponent(approval.id)}`, 'POST', {
        decision, scope, expected_execution_location: approval.execution_location,
      }),
  };
}

export type AgentApi = ReturnType<typeof agentApi>;
