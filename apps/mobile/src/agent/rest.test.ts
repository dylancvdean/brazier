import assert from 'node:assert/strict';
import { test } from 'node:test';
import { DaemonError, UnreachableError } from '../api.ts';
import { agentApi, type AgentFetch } from './rest.ts';
import type { AgentApproval } from './state.ts';

const credential = { origin: 'https://brazier.example', instanceId: 'host', apiKey: 'paired-key' };
type Call = { url: string; init: Parameters<AgentFetch>[1] };

function host(status: number, body: unknown, calls: Call[] = []): AgentFetch {
  return async (url, init) => {
    calls.push({ url, init });
    return { ok: status < 400, status, json: async () => body };
  };
}

test('creates a session without ever claiming the host-only elevated permissions', async () => {
  const calls: Call[] = [];
  const api = agentApi(host(200, { id: 's' }, calls), credential);
  await api.createSession({ title: 'T', workspace_path: '/w', model: 'm', permission_mode: 'ask', enabled_tools: ['read_file'] });
  const [{ url, init }] = calls as [Call];
  assert.equal(url, 'https://brazier.example/api/v1/agent/sessions');
  assert.equal(init.method, 'POST');
  assert.equal(init.headers?.authorization, 'Bearer paired-key');
  assert.deepEqual([init.credentials, init.redirect], ['omit', 'error']);
  assert.deepEqual(JSON.parse(init.body!), {
    title: 'T', workspace_path: '/w', model: 'm', permission_mode: 'ask', enabled_tools: ['read_file'],
    permission_settings: { auto_approve_sandboxed_actions: true, auto_approve_host_actions: false },
  });
});

test('decides an approval for the host that showed it', async () => {
  const calls: Call[] = [];
  const location = { kind: 'daemon', daemon_instance_id: 'i', daemon_display_name: 'Host', platform: 'macos', arch: 'arm64' };
  await agentApi(host(200, {}, calls), credential)
    .decide({ id: 'a/1', execution_location: location } as AgentApproval, 'approve', 'session');
  assert.equal(calls[0]?.url, 'https://brazier.example/api/v1/agent/approvals/a%2F1');
  assert.deepEqual(JSON.parse(calls[0]!.init.body!), { decision: 'approve', scope: 'session', expected_execution_location: location });
});

test('unwraps lists and sends no body on reads and deletes', async () => {
  const calls: Call[] = [];
  assert.deepEqual(await agentApi(host(200, { data: [{ id: 's' }] }, calls), credential).sessions(), [{ id: 's' }]);
  assert.equal(calls[0]?.url, credential.origin + '/api/v1/agent/sessions?summary=true');
  assert.equal(await agentApi(host(204, null, calls), credential).deleteSession('s'), undefined);
  assert.deepEqual(calls.map(({ init }) => [init.method, init.body]), [['GET', undefined], ['DELETE', undefined]]);
});

test('opening a live daemon task only reads it', async () => {
  for (const status of ['running', 'awaiting-approval']) {
    const calls: Call[] = [];
    const detail = { session: { last_run_status: status } };
    const fetch: AgentFetch = (url, init) => host(200, url.endsWith('/runs')
      ? { data: [{ status: 'completed' }, { status }] } : detail, calls)(url, init);
    assert.deepEqual(await agentApi(fetch, credential).openSession('s', () => false), {
      detail, runningElsewhere: true, interrupted: false,
      runs: [{ status: 'completed' }, { status }], liveRun: { status },
    });
    assert.deepEqual(calls.map(({ url, init }) => [new URL(url).pathname, init.method]), [
      ['/api/v1/agent/sessions/s/runs', 'GET'], ['/api/v1/agent/sessions/s', 'GET'],
    ]);
  }
});

test('opening a stale mobile task cleans up the legacy run and offers Continue', async () => {
  const calls: Call[] = [];
  const detail = { session: { last_run_status: 'cancelled' } };
  const fetch: AgentFetch = (url, init) => {
    if (url.endsWith('/runs')) return host(200, { data: [{ status: 'completed' }] }, calls)(url, init);
    if (calls.length === 1) return host(200, { session: { last_run_status: 'running' } }, calls)(url, init);
    if (init.method === 'POST') return host(200, {}, calls)(url, init);
    return host(200, detail, calls)(url, init);
  };
  assert.deepEqual(await agentApi(fetch, credential).openSession('s', () => false), {
    detail, runningElsewhere: false, interrupted: true,
    runs: [{ status: 'completed' }], liveRun: undefined,
  });
  assert.deepEqual(calls.map(({ init }) => init.method), ['GET', 'GET', 'POST', 'GET']);
  assert.match(calls[2]!.url, /\/cancel\?legacy_only=true$/);
});

test('task snapshots see the last committed message when the host finishes during a refresh', async () => {
  let completed = false;
  const api = agentApi(async (url, init) => {
    assert.equal(init.method, 'GET');
    if (url.endsWith('/runs')) {
      await Promise.resolve();
      completed = true;
      return Response.json({ data: [{ id: 'r', status: 'completed' }] });
    }
    return Response.json({
      session: { last_run_status: completed ? 'completed' : 'running' },
      messages: completed ? [{ payload: { role: 'assistant', text: 'done' } }] : [],
    });
  }, credential);
  const snapshot = await api.snapshot('s');
  assert.equal(snapshot.detail.messages.length, 1);
  assert.equal(snapshot.detail.session.last_run_status, 'completed');
  assert.equal(snapshot.liveRun, undefined);
});

test('a live run started during a legacy check takes over without losing the new watch', async () => {
  let started = false;
  const api = agentApi(async (url, init) => {
    if (url.endsWith('/runs')) return Response.json({ data: started ? [{ id: 'new', status: 'running' }] : [] });
    if (init.method === 'POST') {
      assert.ok(url.endsWith('/cancel?legacy_only=true'));
      started = true;
      return Response.json({}, { status: 409 });
    }
    return Response.json({ session: { last_run_status: 'running' } });
  }, credential);
  const result = await api.openSession('s', () => false);
  assert.equal(result.liveRun?.id, 'new');
  assert.equal(result.interrupted, false);
});

test('closing the drawer still cancels after headers arrive and before the task list is parsed', async () => {
  const parent = new AbortController();
  let cancelled = false;
  const api = agentApi(async (_url, init) => ({
    ok: true, status: 200, json: async () => {
      parent.abort();
      cancelled = init.signal?.aborted === true;
      throw Error('Aborted');
    },
  }), credential);
  await assert.rejects(api.sessions(parent.signal), /Aborted/);
  assert.equal(cancelled, true);
});

test('forks a task and undoes or restores its file changes', async () => {
  const calls: Call[] = [];
  const api = agentApi(host(200, { id: 'copy', session: { id: 's' }, changed_paths: ['a'] }, calls), credential);
  assert.equal((await api.fork('s/1')).id, 'copy');
  assert.deepEqual((await api.changeFiles('s/1', 'undo')).changed_paths, ['a']);
  await api.changeFiles('s/1', 'redo');
  assert.deepEqual(calls.map(({ url, init }) => [new URL(url).pathname, init.method, init.body]), [
    ['/api/v1/agent/sessions/s%2F1/fork', 'POST', '{}'],
    ['/api/v1/agent/sessions/s%2F1/undo', 'POST', undefined],
    ['/api/v1/agent/sessions/s%2F1/redo', 'POST', undefined],
  ]);
});

test('says when the host is too old to fork, and keeps other fork refusals', async () => {
  for (const status of [404, 405]) {
    await assert.rejects(agentApi(host(status, null), credential).fork('s'), /Update Brazier on the host/);
  }
  await assert.rejects(agentApi(host(404, { error: { message: 'agent session not found' } }), credential).fork('s'), /not found/);
});

test('says what to do when the host refuses a folder, and keeps other refusals verbatim', async () => {
  const refused = agentApi(host(403, { error: { message: 'the owner must authorize this workspace before a paired client can use it' } }), credential);
  await assert.rejects(refused.setWorkspace('s', '/w'), (error: DaemonError) =>
    error.status === 403 && /Open it once in Agent mode in Brazier on the host/.test(error.message));
  await assert.rejects(agentApi(host(400, { error: { message: 'workspace does not exist' } }), credential).setWorkspace('s', '/w'),
    /workspace does not exist/);
  await assert.rejects(agentApi(host(401, {}), credential).sessions(), (error: DaemonError) => error.status === 401);
  await assert.rejects(agentApi(async () => { throw new Error('offline'); }, credential).sessions(), UnreachableError);
});

test('remote runs reconnect from the last sequence without starting another task', async () => {
  const calls: Call[] = [];
  const api = agentApi(async (url, init) => {
    calls.push({ url, init });
    if (url.includes('/events?')) {
      const frames = [3, 4].map(sequence => 'data: ' + JSON.stringify({
        type: 'text-delta', sequence, channel: 'reasoning', delta: 'progress',
      }) + '\n\n');
      return new Response(frames.join(''));
    }
    return Response.json({ id: 'r', status: 'running' });
  }, credential);
  const run = await api.start('s/1', 'task');
  const received: number[] = [];
  await api.events('s/1', run.id, 3, new AbortController().signal, event => received.push(event.sequence));
  assert.deepEqual(received, [4]);
  assert.deepEqual(calls.map(c => [c.init.method, c.url.slice(credential.origin.length)]), [
    ['POST', '/api/v1/agent/sessions/s%2F1/runs'],
    ['GET', '/api/v1/agent/sessions/s%2F1/runs/r/events?after=3'],
  ]);
  assert.equal(calls[1].init.headers?.authorization, 'Bearer paired-key');
  assert.deepEqual(JSON.parse(calls[0].init.body!), { text: 'task' });
  await api.stop('s/1', run.id);
  assert.match(calls[2].url, /runs\/r\/cancel$/);
});

test('remote child actions target the parent run and the exact child generation', async () => {
  const calls: Call[] = [];
  const api = agentApi(host(202, {}, calls), credential);
  const message = { action: 'message', message: 'Check tests', childRunId: 'generation' } as const;
  await api.manageChild('s/a', 'r/b', 'c/d', message);
  assert.equal(calls[0]?.url, credential.origin + '/api/v1/agent/sessions/s%2Fa/runs/r%2Fb/delegations/c%2Fd');
  assert.equal(calls[0]?.init.method, 'POST');
  assert.deepEqual(JSON.parse(calls[0]!.init.body!), message);
  await api.manageChild('s', 'r', 'queued', { action: 'stop' });
  assert.deepEqual(JSON.parse(calls[1]!.init.body!), { action: 'stop' });
});

test('child worktrees never seed the remote task drawer', async () => {
  const api = agentApi(host(200, { data: [
    { id: 'child', runtime_metadata: { kind: 'subagent' } }, { id: 'parent' },
  ] }), credential);
  assert.deepEqual(await api.sessions(), [{ id: 'parent' }]);
});

test('events handles an empty 200 body cleanly and wraps offline errors as unreachable', async () => {
  let connected = false;
  const emptyOk = agentApi(async () => ({ ok: true, status: 200, json: async () => null, body: null }), credential);
  await emptyOk.events('s', 'r', 5, new AbortController().signal, () => {
    assert.fail('no events expected');
  }, () => { connected = true; });
  assert.equal(connected, true);

  const offline = agentApi(async () => { throw new Error('network lost'); }, credential);
  await assert.rejects(
    offline.events('s', 'r', 5, new AbortController().signal, () => undefined),
    UnreachableError,
  );
});
