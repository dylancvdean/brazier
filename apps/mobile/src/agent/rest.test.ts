import assert from 'node:assert/strict';
import { test } from 'node:test';
import { DaemonError, UnreachableError } from '../api.ts';
import { agentApi, type AgentFetch } from './rest.ts';
import { summaryLine, viewFromDetail, type AgentApproval, type AgentRunSummary } from './state.ts';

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

test('task menu sends only the new title and binds discard to the reviewed worktree', async () => {
  const calls: Call[] = [];
  const worktree = { branch: 'brazier/test', path: '/task', source_path: '/source', exists: true,
    has_discardable_changes: true, cleanup_revision: 'snapshot', uncommitted_paths: ['note.txt'] };
  const task: import('./state.ts').AgentSessionSummary = {
    id: 'task/1', title: 'Task', runtime_metadata: { worktree }, workspace_path: worktree.path,
    model: 'test', runtime_id: 'heavy', last_run_status: 'completed', created_at: '', updated_at: '',
    permission_mode: 'ask', permission_settings: { auto_approve_sandboxed_actions: true, auto_approve_host_actions: false },
  };
  const live = { session_id: task.id, running: false };
  const api = agentApi(host(200, { worktree, live }, calls), credential);
  await api.patchSession(task.id, { title: 'Review' });
  assert.deepEqual(JSON.parse(calls[0].init.body!), { title: 'Review' });
  const reviewed = await api.reviewCleanup(task);
  assert.equal(calls[1].url, credential.origin + '/api/v1/agent/sessions/task%2F1/worktree');
  assert.deepEqual(reviewed?.uncommitted_paths, ['note.txt']);
  await assert.rejects(api.deleteSession('other', reviewed, true), /Review/);
  await assert.rejects(api.deleteSession(task.id, null, true), /Review/);
  assert.equal(calls.length, 2);
  await api.deleteSession(task.id, reviewed);
  assert.equal(calls[2].url, credential.origin + '/api/v1/agent/sessions/task%2F1?expected_cleanup_revision=snapshot');
  await api.deleteSession(task.id, reviewed, true);
  assert.equal(calls[3].url, calls[2].url + '&discard_unapplied=true');
  assert.equal(calls[3].init.method, 'DELETE');
  assert.equal(calls[3].init.body, undefined);
  const inspect = (response: unknown) => agentApi(host(200, response), credential).reviewCleanup(task);
  await assert.rejects(inspect({ worktree: null }), /worktree changed/);
  await assert.rejects(inspect({ worktree: { ...worktree, source_path: '/other' }, live }), /worktree changed/);
  await assert.rejects(inspect({ worktree, live: { ...live, running: true } }), /Stop/);
  await assert.rejects(inspect({ worktree: { ...worktree, cleanup_revision: undefined }, live }), /update Brazier/);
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
    error.status === 403 && /Users & Devices/.test(error.message));
  await assert.rejects(agentApi(host(400, { error: { message: 'workspace does not exist' } }), credential).setWorkspace('s', '/w'),
    /workspace does not exist/);
  await assert.rejects(agentApi(host(401, {}), credential).sessions(), (error: DaemonError) => error.status === 401);
  await assert.rejects(agentApi(async () => { throw new Error('offline'); }, credential).sessions(), UnreachableError);
});

test('a paired account can list its shared folders before creating a task', async () => {
  assert.deepEqual(await agentApi(host(200, { data: ['/shared', '/shared', '/other'] }), credential).workspaces(),
    ['/shared', '/other']);
  await assert.rejects(agentApi(host(200, { data: [null] }), credential).workspaces(), /invalid folder list/);
});

test('reopening a completed task restores its own report and latest approval decisions', async () => {
  const event = { type: 'run-completed', sessionId: 's', runId: 'r', tool_call_count: 1,
    approvals_requested: 1, host_actions: ['computer_use (host)'], approvals: [
      { approval_id: 'a', tool: 'computer_use', status: 'pending' },
      { approval_id: 'a', status: 'approved' },
    ] };
  const open = async (status: string, report?: object | null) => {
    const api = agentApi(host(200, { session: { id: 's', last_run_status: status }, messages: [],
      tool_executions: [], pending_approvals: [], last_run_completion: report }), credential);
    const detail = await api.session('s');
    return viewFromDetail(detail).summary;
  };
  const loaded = await open('completed', event);
  assert.deepEqual(loaded?.approvals, ['computer use · approved']);
  assert.equal(summaryLine(loaded!), '1 tool call · 1 host action · 1 approval');
  assert.equal(await open('running', event), null);
  assert.equal(await open('completed', { ...event, sessionId: 'other' }), null);
  assert.equal(await open('failed', null), null);
  assert.equal(await open('completed'), null);
});

test('paired run summaries retain host actions, failures, compaction results and older nested reports', async () => {
  const legacy = { text: '', toolCalls: 2, commandsRun: [], hostActions: [], filesChanged: [], failures: [], approvalsRequested: 0 };
  const events = [
    { summary: 'Host report', tool_call_count: 3, files_changed: ['new.ts'], commands_run: ['npm test'],
      host_actions: ['computer_use (host)'], failures: ['refused'], approvals_requested: 2, approvals_auto_approved: 1 },
    { summary: '', compacted_messages: 0 }, { summary: '', compacted_messages: 1 },
    { summary: legacy }, { summary: '' },
  ];
  const api = agentApi(async () => new Response(events.map((report, index) =>
    'data: ' + JSON.stringify({ type: 'run-completed', sequence: index + 1, ...report }) + '\n\n').join('')), credential);
  const reports: AgentRunSummary[] = [];
  await api.events('s', 'r', 0, new AbortController().signal, event => {
    if (event.type === 'run-completed') reports.push(event.summary);
  });
  assert.equal(reports[0]?.approvalsAutoApproved, 1);
  assert.deepEqual(reports[0]?.commandsRun, ['npm test']);
  assert.deepEqual(reports[3], legacy);
  assert.deepEqual(reports.map(summaryLine), [
    '3 tool calls · 1 file changed · 1 command · 1 host action · 1 failed · 2 approvals',
    'No older messages to compact', 'Compacted 1 older message', '2 tool calls', '',
  ]);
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

test('reopening Tools reads the current host grant and closing cancels both requests', async () => {
  let allowed = false;
  const signals: AbortSignal[] = [];
  const api = agentApi(async (url, init) => {
    signals.push(init.signal!);
    if (!init.signal!.aborted) return host(200, { can_use_computer: allowed }, [])(url, init);
    throw new Error('cancelled');
  }, credential);
  assert.equal((await api.capabilities()).can_use_computer, false);
  allowed = true;
  assert.equal((await api.capabilities()).can_use_computer, true);
  const reader = new AbortController();
  reader.abort();
  await assert.rejects(api.capabilities(reader.signal), /cancelled/);
  await assert.rejects(api.tools(reader.signal), /cancelled/);
  assert.deepEqual(signals.map(signal => signal.aborted), [false, false, true, true]);
});

test('paired Live View uses host auth, scoped task IDs and explicit device IDs with no elevated headers', async () => {
  const calls: Call[] = [];
  const screen = { id: 'screen/1', target: 'android', device_id: 'emulator-5558', viewport: { width: 100, height: 200 } };
  const responses = [
    { data: [{ name: 'computer_use', opt_in: true }] },
    { sessions: [screen, { id: 'ignored', target: 'desktop' }] },
    { android: { devices: [] } },
    { target: 'android', device: { serial: 'emulator-5558' } },
    screen, { status: 'ok', screenshot_base64: 'frame' }, { status: 'ok' }, { stopped: true }, {},
  ];
  const api = agentApi((url, init) => host(200, responses.shift(), calls)(url, init), credential);
  assert.equal((await api.tools())[0]?.name, 'computer_use');
  assert.deepEqual(await api.agentScreens('task/1'), [screen]);
  assert.deepEqual((await api.devices()).android.avds, []);
  const serial = await api.boot('android', 'Pixel_7');
  await assert.rejects(api.createScreen('android'), /running device/);
  const { id } = await api.createScreen('android', serial);
  await api.preview(id, new AbortController().signal, 'last/frame');
  const action = { type: 'left_click' as const, x: 420, y: 512 };
  await api.interact(id, action);
  await api.shutdown('android', serial);
  await api.closeScreen(id);
  assert.deepEqual(calls.map(c => c.url.slice(credential.origin.length)), [
    '/api/v1/agent/tools', '/api/v1/agent/sessions/task%2F1/computer', '/api/v1/computer/devices',
    '/api/v1/computer/devices/boot', '/api/v1/computer/sessions', '/api/v1/computer/sessions/screen%2F1/preview?since=last%2Fframe',
    '/api/v1/computer/exec', '/api/v1/computer/devices/shutdown', '/api/v1/computer/sessions/screen%2F1',
  ]);
  for (const { init } of calls) {
    assert.equal(init.credentials, 'omit');
    assert.equal(init.redirect, 'error');
    assert.equal(init.headers?.authorization, 'Bearer paired-key');
    assert.equal(init.headers?.['x-brazier-local-control'], undefined);
  }
  assert.deepEqual(JSON.parse(calls[3]!.init.body!), { target: 'android', id: 'Pixel_7', headless: true });
  assert.deepEqual(JSON.parse(calls[4]!.init.body!), {
    title: 'Android Live', permission_mode: 'ask', target: 'android', device_id: 'emulator-5558',
  });
  assert.deepEqual(JSON.parse(calls[6]!.init.body!), { session_id: id, action, user_initiated: true, settle_delay_ms: 80 });
  assert.deepEqual(JSON.parse(calls[7]!.init.body!), { target: 'android', id: serial });
  assert.equal(calls[8]?.init.method, 'DELETE');
});

test('a mismatched device or denied action never gets treated as a successful screen connection', async () => {
  const api = agentApi(host(200, { id: 's', target: 'android', device_id: 'other' }), credential);
  await assert.rejects(api.createScreen('android', 'chosen'), /different screen/);
  await assert.rejects(agentApi(host(200, { status: 'error', message: 'Missing idb' }), credential)
    .interact('session', { type: 'keypress', keys: ['Home'] }), /Missing idb/);
  await assert.rejects(agentApi(host(403, { error: { message: 'Remote Computer Use is off' } }), credential).devices(),
    (error: unknown) => error instanceof DaemonError && error.status === 403);
});

test('tool targets, worktree creation and compaction use the same hosted session', async () => {
  const calls: Call[] = [];
  const api = agentApi(host(200, { id: 'run' }, calls), credential);
  await api.createSession({ title: 'T', model: 'm', workspace_path: '/work', permission_mode: 'ask',
    confine_to_worktree: true, computer_use_targets: ['android'], enabled_tools: ['computer_use'] });
  await api.patchSession('A', { computer_use_targets: ['ios_simulator'] });
  assert.equal((await api.compact('A')).id, 'run');
  assert.equal(JSON.parse(calls[0]!.init.body!).confine_to_worktree, true);
  assert.deepEqual(JSON.parse(calls[0]!.init.body!).computer_use_targets, ['android']);
  assert.deepEqual(JSON.parse(calls[1]!.init.body!), { computer_use_targets: ['ios_simulator'] });
  assert.equal(calls[2]!.url, credential.origin + '/api/v1/agent/sessions/A/compact');
  assert.deepEqual(JSON.parse(calls[2]!.init.body!), {});
});

test('uploads inline images with the original run and follow-up IDs', async () => {
  const calls: Call[] = [];
  const api = agentApi(host(202, { id: 'run' }, calls), credential);
  const images = ['data:image/jpeg;base64,/9j/'];
  await api.start('session', '', 'run', images);
  const followup = { id: 'followup', text: 'Check this', images };
  await api.steer('session', 'run', followup);
  assert.deepEqual(JSON.parse(calls[0].init.body!), { text: '', runId: 'run', images });
  assert.match(calls[1].url, /runs\/run\/steer$/);
  assert.deepEqual(JSON.parse(calls[1].init.body!), followup);
});

test('worktree apply carries the exact review and refuses a changed destination', async () => {
  const calls: Call[] = [];
  const worktree = { branch: 'brazier/test', path: '/task', source_path: '/source' };
  const task = { id: 'task/1', runtime_metadata: { worktree }, workspace_path: worktree.path } as
    import('./state.ts').AgentSessionSummary;
  const revision = { tree: 'new', base: 'previous', source_head: 'commit', worktree };
  const review = { revision, changed_paths: ['a.txt'], source_clean: true };
  const api = agentApi(host(200, { review, running: false }, calls), credential);
  const status = await api.reviewWorktree(task);
  assert.deepEqual(status, { review, running: false });
  await api.applyWorktree(task.id, status.review.revision);
  assert.match(calls[0].url, /task%2F1\/worktree\?review=true$/);
  assert.match(calls[1].url, /task%2F1\/apply-worktree$/);
  assert.deepEqual(JSON.parse(calls[1].init.body!), { expected_revision: revision });
  await assert.rejects(api.reviewWorktree({ ...task, workspace_path: '/different' }), /verify this worktree/);
  await assert.rejects(agentApi(host(200, { worktree: null }), credential).reviewWorktree(task), /verify this worktree/);
});
