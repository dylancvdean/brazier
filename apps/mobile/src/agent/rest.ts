/** Agent routes of a paired host. Every one of them needs the key's `agent` scope. */
import { consumeEventStream, CHAT_STALL_MS, DaemonError, UnreachableError, type Credential } from '../api.ts';
import {
  agentErrorText, runIsActive, type AgentEvent, type AgentApproval, type AgentCapabilities, type AgentPermissionMode, type AgentSessionDetail,
  type AgentSessionSummary, type AgentTool, type QueuedTask,
} from './state.ts';

type HostRun = { canResume?: boolean; id: string; status: string; error?: string | null };
type RunEvent = AgentEvent & { sequence: number };
type Init = { signal?: AbortSignal; method?: string; body?: string; headers?: Record<string, string>; credentials?: 'omit'; redirect?: 'error' };
export type AgentFetch = (url: string, init: Init) => Promise<Pick<Response, 'ok' | 'status' | 'json'> & { body?: ReadableStream<Uint8Array> | null }>;

export type SessionDraft = {
  runtime_id?: 'light' | 'heavy' | 'simple' | 'powerful';
  title: string; workspace_path: string | null; model: string; permission_mode: AgentPermissionMode;
  enabled_tools?: string[];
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
  async function call<T>(path: string, method = 'GET', body?: unknown, signal?: AbortSignal): Promise<T> {
    const request = timedSignal(signal);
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
      throw UnreachableError.from(error);
    } finally {
      request.clear();
    }
  }

  const sessionPath = (id: string) => `/api/v1/agent/sessions/${encodeURIComponent(id)}`;
  const session = (id: string, signal?: AbortSignal) => call<AgentSessionDetail>(sessionPath(id), 'GET', undefined, signal);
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
    capabilities: () => call<AgentCapabilities>('/api/v1/agent/capabilities'),
    // Computer use is not offered from a phone.
    tools: async () => (await call<{ data: (AgentTool & { opt_in?: boolean })[] }>('/api/v1/agent/tools'))
      .data.filter((tool) => tool.opt_in !== true),
    /** Sessions visible to this paired user (excluding delegated subagent sessions). */
    sessions: async (signal?: AbortSignal) => (await call<{ data: AgentSessionSummary[] }>('/api/v1/agent/sessions?summary=true', 'GET', undefined, signal)).data
      .filter(session => session.runtime_metadata?.kind !== 'subagent'),
    manageChild: (session: string, run: string, child: string, action:
      | { action: 'message'; childRunId?: string; message: string }
      | { action: 'stop'; childRunId?: string }) =>
      call<unknown>(runPath(session, run) + '/delegations/' + encodeURIComponent(child), 'POST', action),
    session, runs, snapshot,
    start: (id: string, text: string, runId?: string) =>
      call<HostRun>(sessionPath(id) + '/runs', 'POST', { text, ...(runId ? { runId } : {}) }),
    steer: (id: string, run: string, task: QueuedTask) => call<unknown>(runPath(id, run) + '/steer', 'POST', task),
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
        throw UnreachableError.from(error);
      } finally {
        connect.clear();
      }
      if (!response.ok) throw new DaemonError('Cannot follow task (' + response.status + ').', response.status);
      onConnected?.();
      // An already-terminal run with no newer events closes immediately; some mobile stacks yield a null body.
      if (!response.body) return;
      await consumeEventStream<RunEvent>(response.body, signal, event => {
        if (!signal.aborted && event.sequence > after) receive(event);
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
        model?: string;
        permission_mode?: AgentPermissionMode;
        enabled_tools?: string[];
        workspace_path?: string;
      },
    ) => call<AgentSessionSummary>(`/api/v1/agent/sessions/${encodeURIComponent(id)}`, 'PATCH', patch),
    setWorkspace: (id: string, workspace_path: string) =>
      call<AgentSessionSummary>(`/api/v1/agent/sessions/${encodeURIComponent(id)}`, 'PATCH', { workspace_path }),
    deleteSession: (id: string) => call<void>(`/api/v1/agent/sessions/${encodeURIComponent(id)}`, 'DELETE'),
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
