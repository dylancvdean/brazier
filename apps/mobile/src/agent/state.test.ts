import assert from 'node:assert/strict';
import { test } from 'node:test';
import {
  subagentName, approvalFacts, agentErrorText, applyEvent, argsPreview, canSendFollowup, followupState, emptyView, permissionModesFor, runWasInterrupted, selectableTools, unsentPrompt, summaryLine,
  createTaskDrafts, filterTasks, isTaskImage, taskImageProblem, queuedTask, stillQueued, taskFolder, transcriptRows, viewFromDetail,
  type AgentApproval, type AgentEvent, type AgentSessionSummary, type AgentView,
} from './state.ts';

test('task search matches every word across title, workspace, branch, runtime, model and status', () => {
  const first = {
    id: 'a', title: 'Fix sidebar', workspace_path: '/tmp/checkout', model: 'remote:office/demo',
    runtime_id: 'heavy', last_run_status: 'awaiting-approval',
    runtime_metadata: { worktree: { source_path: '/home/me/Client', branch: 'ui/layout' } },
  } as AgentSessionSummary;
  const last = { ...first, id: 'b', title: 'Fix menu', last_run_status: 'idle', workspace_path: null, runtime_metadata: null };
  const tasks = [first, last];
  assert.equal(filterTasks(tasks, '   '), tasks);
  assert.deepEqual(filterTasks(tasks, '  FIX\tOffice  '), tasks);
  assert.deepEqual(filterTasks(tasks, 'sidebar client LAYOUT heavy needs approval checkout'), [first]);
  assert.deepEqual(filterTasks(tasks, 'No folder not started'), [last]);
  assert.deepEqual(filterTasks(tasks, 'menu approval'), []);
  assert.deepEqual(filterTasks(tasks, 'check delivery', task => task === last ? 'Check delivery' : 'Completed'), [last]);
  assert.equal(taskFolder(first), '/home/me/Client');
  assert.equal(taskFolder({ ...first, runtime_metadata: null }), '/tmp/checkout');
  assert.equal(taskFolder(last), '');
});

test('interrupt waits for cancellation and never drains the queue after an external stop or failure', () => {
  for (const status of ['running', 'awaiting-approval', 'interrupted', 'failed']) {
    assert.equal(canSendFollowup(status, true), false);
  }
  assert.equal(canSendFollowup('cancelled', false), false);
  assert.equal(canSendFollowup('cancelled', true), true);
  assert.equal(canSendFollowup('completed', true), true);
  assert.equal(canSendFollowup('completed', false), true);
});

test('a replacement clears stale cancellation errors only when the queue can advance', () => {
  assert.deepEqual(followupState('cancelled', true, 1, 'Stopped'), { proceed: true, error: '' });
  assert.deepEqual(followupState('cancelled', false, 1), { proceed: false, error: 'Task stopped.' });
  assert.equal(followupState('cancelled', true, 0).error, 'Task stopped.');
  assert.equal(followupState('failed', true, 1, 'Failed').error, 'Failed');
});

let sequence = 0;
const base = () => ({ sessionId: 's', runId: 'r', sequence: sequence += 1, timestamp: `2026-01-01T00:00:${String(sequence).padStart(2, '0')}Z` });
const sandbox = { backend: 'seatbelt', profile: 'workspace', isolated: true, network: false, detail: '' };
const reduce = (events: AgentEvent[], from: AgentView = emptyView) => events.reduce(applyEvent, from);

const approval = {
  id: 'a1', session_id: 's', tool: 'run_command', arguments: { command: 'touch x' }, arguments_hash: 'h',
  environment: 'sandbox', risk: 'execute', scope_key: 'run_command', allow_session_scope: true,
  elevation: { reason: 'Runs a command.' }, summary: 'Run touch x', sandbox,
  execution_location: { kind: 'daemon', daemon_instance_id: 'i', daemon_display_name: 'Host', platform: 'macos', arch: 'arm64' },
  status: 'pending', created_at: '2026-01-01T00:00:00Z',
} satisfies AgentApproval;

test('host control approvals never promise workspace or network isolation', () => {
  const fields = (input: AgentApproval) => Object.fromEntries(approvalFacts(input).facts);
  const host = { ...approval, environment: 'host' as const };
  assert.equal(fields(approval).Network, 'Blocked');
  assert.equal(fields(host).Network, 'Host network');
  assert.equal(fields(host).Filesystem, 'Host user permissions');
  const control = { ...host, tool: 'computer_use', arguments: { action: 'screenshot' } };
  assert.equal(fields(control)['Shared with model'], 'Screen images');
  assert.equal(fields(control).Filesystem, undefined);
  assert.equal(fields({ ...control, arguments: { action: 'list_devices' } })['Shared with model'], 'Device list');
});

test('streams reasoning and text, then replaces them with the committed message', () => {
  const streaming = reduce([
    { ...base(), type: 'run-started' },
    { ...base(), type: 'model-loading', phase: 'load', message: 'Loading model…' },
    { ...base(), type: 'text-delta', channel: 'reasoning', delta: 'think' },
    { ...base(), type: 'text-delta', channel: 'text', delta: 'Hel' },
    { ...base(), type: 'text-delta', channel: 'text', delta: 'lo' },
  ]);
  assert.deepEqual([streaming.running, streaming.progress, streaming.reasoning, streaming.streaming],
    [true, '', 'think', 'Hello']);
  const committed = applyEvent(streaming, {
    ...base(), type: 'message-committed',
    message: { role: 'assistant', text: 'Hello', reasoning: 'think', timestamp: '2026-01-01T00:01:00Z' },
  });
  assert.deepEqual([committed.streaming, committed.reasoning, committed.messages.length], ['', '', 1]);
});

test('does not echo the user turn or show tool-only assistant turns and tool messages', () => {
  const view = reduce([
    { ...base(), type: 'message-committed', message: { role: 'user', text: 'hi', timestamp: 't' } },
    { ...base(), type: 'message-committed', message: { role: 'assistant', text: 'null', timestamp: 't' } },
    { ...base(), type: 'message-committed', message: { role: 'tool', toolCallId: 'c', tool: 'x', output: 'o', isError: false, timestamp: 't' } },
  ]);
  assert.equal(view.messages.length, 0);
});

test('follows a tool call through approval to completion', () => {
  const started: AgentEvent = { ...base(), type: 'tool-started', toolCallId: 'c1', tool: 'run_command', args: { command: 'touch x' }, environment: 'sandbox', sandbox };
  const waiting = reduce([
    { ...base(), type: 'run-started' }, { ...base(), type: 'model-loading', phase: 'loading', message: 'Loading' }, started,
    { ...base(), type: 'approval-required', toolCallId: 'c1', approval },
    { ...base(), type: 'approval-required', toolCallId: 'c1', approval },
  ]);
  assert.equal(waiting.progress, '');
  assert.equal(waiting.approvals.length, 1);
  assert.equal(waiting.timeline[0]?.status, 'awaiting-approval');

  const done = reduce([
    { ...base(), type: 'approval-resolved', toolCallId: 'c1', approvalId: 'a1', status: 'approved', decidedBy: 'user' },
    { ...base(), type: 'tool-output', toolCallId: 'c1', tool: 'run_command', chunk: 'par' },
    { ...base(), type: 'tool-output', toolCallId: 'c1', tool: 'run_command', chunk: 'tial' },
  ], waiting);
  assert.equal(done.approvals.length, 0);
  assert.equal(done.timeline[0]?.status, 'running');
  assert.equal(done.timeline[0]?.output, 'partial');
  const interrupted = applyEvent(waiting, { ...base(), type: 'run-interrupted' });
  assert.equal(interrupted.approvals.length, 0);
  assert.equal(interrupted.timeline[0]?.status, 'failed');

  const completed = applyEvent(done, {
    ...base(), type: 'tool-completed', toolCallId: 'c1', tool: 'run_command', environment: 'sandbox', sandbox,
    output: 'final', truncated: false, exitCode: 0, changedPaths: ['x'], durationMs: 5,
  });
  assert.deepEqual([completed.timeline[0]?.status, completed.timeline[0]?.output, completed.timeline[0]?.changedPaths],
    ['completed', 'final', ['x']]);
});

test('marks a refused call as denied and an errored one as failed', () => {
  const start = (id: string): AgentEvent => ({ ...base(), type: 'tool-started', toolCallId: id, tool: 't', args: {}, environment: 'sandbox', sandbox });
  const fail = (id: string, denied: boolean): AgentEvent => ({
    ...base(), type: 'tool-failed', toolCallId: id, tool: 't', environment: 'sandbox', sandbox, error: 'no', denied, durationMs: 1,
  });
  const view = reduce([start('a'), start('b'), fail('a', true), fail('b', false)]);
  assert.deepEqual(view.timeline.map((entry) => entry.status), ['denied', 'failed']);
});

test('shows "Approve for me" reviewing, approving, declining and escalating', () => {
  const start: AgentEvent = { ...base(), type: 'tool-started', toolCallId: 'c', tool: 't', args: {}, environment: 'sandbox', sandbox };
  const review = (phase: 'started' | 'approved' | 'declined' | 'escalated'): AgentEvent =>
    ({ ...base(), type: 'approval-reviewed', toolCallId: 'c', approvalId: 'a', phase, reason: 'in scope' });
  assert.equal(reduce([start, review('started')]).timeline[0]?.status, 'reviewing');
  assert.match(reduce([start, review('started')]).timeline[0]?.reviewNote ?? '', /approve or deny it now/);
  assert.equal(reduce([start, review('approved')]).timeline[0]?.reviewNote, 'Approved for you: in scope');
  assert.equal(reduce([start, review('declined')]).timeline[0]?.status, 'failed');
  assert.match(reduce([start, review('declined')]).timeline[0]?.reviewNote ?? '', /Reviewer declined: in scope/);
  assert.equal(reduce([start, review('escalated')]).timeline[0]?.status, 'awaiting-approval');
});

test('compaction replaces a transcript without duplicating the summary or inventing one for short tasks', () => {
  const older = { role: 'user' as const, text: 'first', timestamp: 'a' };
  const latest = { ...older, text: 'next', timestamp: 'b' };
  const summary = { role: 'system' as const, text: 'Earlier work', timestamp: 'c' };
  const before = { ...emptyView, messages: [older, latest] };
  const state = { summary: summary.text, compactedAt: summary.timestamp, removedMessages: 1 };
  const event = { ...base(), type: 'compacted' as const, state };
  assert.deepEqual(applyEvent(before, { ...event, keptMessages: [summary, latest] }).messages, [summary, latest]);
  assert.deepEqual(applyEvent(before, event).messages, [summary, latest]);
  assert.deepEqual(applyEvent(before, { ...event, keptMessages: before.messages, state: { ...state, removedMessages: 0 } }).messages,
    before.messages);
});

test('ending a run clears approvals and leaves nothing running', () => {
  const running = reduce([
    { ...base(), type: 'run-started' },
    { ...base(), type: 'tool-started', toolCallId: 'c', tool: 't', args: {}, environment: 'sandbox', sandbox },
    { ...base(), type: 'approval-required', toolCallId: 'c', approval },
    { ...base(), type: 'text-delta', channel: 'text', delta: 'half' },
  ]);
  const cancelled = applyEvent(running, { ...base(), type: 'run-cancelled' });
  assert.deepEqual([cancelled.running, cancelled.approvals.length, cancelled.streaming, cancelled.timeline[0]?.status],
    [false, 0, '', 'failed']);

  const failed = applyEvent(running, { ...base(), type: 'run-failed', error: 'the owner must authorize this workspace before a paired client can use it' });
  assert.match(failed.error, /Users & Devices/);

  const summary = { filesChanged: ['x'], commandsRun: [], toolCalls: 2, failures: [], hostActions: [], approvalsRequested: 1, text: '' };
  const completed = applyEvent(running, { ...base(), type: 'run-completed', summary });
  assert.equal(completed.running, false);
  assert.equal(summaryLine(completed.summary!), '2 tool calls · 1 file changed · 1 approval');
});

test('restores a stored session and interleaves messages with tool calls by time', () => {
  const view = viewFromDetail({
    session: {} as never,
    messages: [
      { payload: { role: 'user', text: 'go', timestamp: '2026-01-01T00:00:01Z' } },
      { payload: { role: 'assistant', text: '', toolCalls: [{ id: 'c', name: 'read_file', arguments: {} }], timestamp: '2026-01-01T00:00:02Z' } },
      { payload: { role: 'tool', toolCallId: 'c', tool: 'read_file', output: 'o', isError: false, timestamp: '2026-01-01T00:00:03Z' } },
      { payload: { role: 'assistant', text: 'Done', timestamp: '2026-01-01T00:00:04Z' } },
    ],
    tool_executions: [{
      id: 'e', session_id: 's', tool_call_id: 'c', tool: 'read_file', arguments: { path: 'a.txt' }, environment: 'sandbox',
      risk: 'read', status: 'completed', output_preview: 'o', truncated: false, created_at: '2026-01-01 00:00:02',
    }, {
      id: 'e2', session_id: 's', tool: 'run_command', arguments: {}, environment: 'host', risk: 'execute',
      status: 'error', truncated: false, created_at: '2026-01-01 00:00:05',
    }],
    delegations: [{ childSessionId: 'c', parentRunId: 'r', status: 'interrupted', recoveryState: 'needs-review' }],
    pending_approvals: [approval],
  });
  assert.deepEqual(transcriptRows(view).map((row) => row.kind === 'tool' ? `${row.entry.tool}:${row.entry.status}` : row.message.role),
    ['user', 'read_file:completed', 'assistant', 'run_command:failed']);
  assert.equal(view.delegations[0]?.recoveryState, 'needs-review');
  assert.equal(view.timeline[1]?.environment, 'host');
  assert.equal(view.approvals.length, 1);
});

test('a stored tool call is listed after the message that made it, even when its time was cut to the second', () => {
  const view = viewFromDetail({
    session: {} as never,
    messages: [
      { payload: { role: 'user', text: 'go', timestamp: '2026-01-01T00:00:02.400Z' } },
      { payload: { role: 'assistant', text: 'Reading.', toolCalls: [{ id: 'c', name: 'read_file', arguments: {} }], timestamp: '2026-01-01T00:00:02.700Z' } },
      { payload: { role: 'tool', toolCallId: 'c', tool: 'read_file', output: 'o', isError: false, timestamp: '2026-01-01T00:00:02.800Z' } },
      { payload: { role: 'assistant', text: 'Done', timestamp: '2026-01-01T00:00:02.900Z' } },
    ],
    tool_executions: [{
      id: 'e', session_id: 's', tool_call_id: 'c', tool: 'read_file', arguments: {}, environment: 'sandbox',
      risk: 'read', status: 'completed', output_preview: 'o', truncated: false, created_at: '2026-01-01 00:00:02',
    }],
    pending_approvals: [],
  });
  assert.deepEqual(transcriptRows(view).map((row) => row.kind === 'tool' ? row.entry.tool : row.message.role === 'tool' ? '' : row.message.text),
    ['go', 'Reading.', 'read_file', 'Done']);
});

test('compaction and clock skew keep turns ordered and only the retained occurrence of a reused call ID', () => {
  const call = { id: 'shared', name: 'read', arguments: {} };
  const at = (sec: string) => '2026-01-01T00:00:' + sec + 'Z';
  const entry = { toolCallId: call.id, environment: 'sandbox' as const, args: {}, status: 'completed' as const };
  const rows = transcriptRows({
    messages: [
      { role: 'system', text: 'Earlier in this session (4 messages compacted):', timestamp: at('09') },
      { role: 'user', text: 'review', timestamp: at('07') },
      { role: 'assistant', text: '', timestamp: at('04'), toolCalls: [call] },
      { role: 'assistant', text: 'done', timestamp: at('04') },
    ],
    timeline: [
      { ...entry, tool: 'old', timestamp: at('01') },
      { ...entry, tool: 'other old', toolCallId: 'prior', timestamp: at('02') },
      { ...entry, tool: 'kept', timestamp: at('04') },
      { ...entry, tool: 'now', toolCallId: 'new', status: 'running', timestamp: at('05') },
    ],
  });
  assert.deepEqual(rows.map(row => row.kind === 'tool' ? row.entry.tool : row.message.role),
    ['system', 'user', 'kept', 'assistant', 'now']);
});

test('a live tool-only turn anchors its results before a reply with the same timestamp', () => {
  const call = { id: 'call', name: 'read', arguments: {} };
  const event = base();
  const view = reduce([
    { ...event, type: 'message-committed', message: { role: 'assistant', text: '', timestamp: event.timestamp, toolCalls: [call] } },
    { ...event, type: 'tool-started', tool: call.name, toolCallId: call.id, environment: 'sandbox', args: {}, sandbox },
    { ...event, type: 'message-committed', message: { role: 'assistant', text: 'Done', timestamp: event.timestamp } },
  ]);
  assert.deepEqual(transcriptRows(view).map(row => row.kind), ['tool', 'message']);
});

test('offers a paired device only the modes it may use', () => {
  const sandboxOf = (sandboxed_execution: boolean) => ({ backend: 'b', isolated: sandboxed_execution, sandboxed_execution, detail: '' });
  const all = ['ask', 'approve-for-me', 'sandbox-only', 'skip-permissions'] as const;
  assert.deepEqual(permissionModesFor({ sandbox: sandboxOf(true), permission_modes: [...all] }),
    ['ask', 'approve-for-me', 'sandbox-only']);
  assert.deepEqual(permissionModesFor({ sandbox: sandboxOf(false), permission_modes: [...all] }), ['ask', 'approve-for-me']);
  assert.deepEqual(permissionModesFor({ sandbox: sandboxOf(true), permission_modes: ['ask'] }), ['ask']);
  assert.ok(!permissionModesFor(null).includes('skip-permissions'));
});

test('a reply stopped while it was being written stays in the transcript, once', () => {
  const writing = reduce([
    { ...base(), type: 'run-started' },
    { ...base(), type: 'text-delta', channel: 'reasoning', delta: 'think' },
    { ...base(), type: 'text-delta', channel: 'text', delta: 'half' },
  ]);
  const cancelled = applyEvent(writing, { ...base(), type: 'run-cancelled' });
  assert.deepEqual([cancelled.streaming, cancelled.reasoning], ['', '']);
  assert.deepEqual(cancelled.messages.map((message) => message.role === 'assistant' && [message.text, message.reasoning]), [['half', 'think']]);

  const failed = applyEvent(writing, { ...base(), type: 'run-failed', error: 'boom' });
  assert.deepEqual(failed.messages.map((message) => message.role === 'assistant' && message.text), ['half']);

  // A reply that was committed is not added again when the run ends.
  const finished = reduce([
    { ...base(), type: 'message-committed', message: { role: 'assistant', text: 'half', timestamp: 't' } },
    { ...base(), type: 'run-completed', summary: { filesChanged: [], commandsRun: [], toolCalls: 0, failures: [], hostActions: [], approvalsRequested: 0, text: '' } },
  ], writing);
  assert.equal(finished.messages.length, 1);
});

test('lists power tools only when the host enabled them for the session', () => {
  const tool = (name: string, power_tool = false) => ({ name, label: name, description: '', risk: 'read', needs_workspace: true, power_tool });
  const catalog = [tool('read_file'), tool('browser', true)];
  assert.deepEqual(selectableTools(catalog, null).map(({ name }) => name), ['read_file']);
  assert.deepEqual(selectableTools(catalog, ['browser']).map(({ name }) => name), ['read_file', 'browser']);
});

test('lists only the core and MCP tools for a Light session, plus what it already has', () => {
  const tool = (name: string, light_tool = false) => ({ name, label: name, description: '', risk: 'read', needs_workspace: true, light_tool });
  const catalog = [tool('read', true), tool('git_status'), tool('mcp/demo/lookup')];
  const names = (...args: Parameters<typeof selectableTools>) => selectableTools(...args).map(({ name }) => name);
  assert.deepEqual(names(catalog, null, 'light'), ['read', 'mcp/demo/lookup']);
  assert.deepEqual(names(catalog, ['git_status'], 'light'), ['read', 'git_status', 'mcp/demo/lookup']);
  assert.deepEqual(names(catalog, null, 'heavy'), ['read', 'git_status', 'mcp/demo/lookup']);
  assert.deepEqual(names(catalog, null), ['read', 'git_status', 'mcp/demo/lookup']);
  // A host from before the core was marked offers Light sessions what it always did.
  assert.deepEqual(names([tool('fs_read'), tool('git_status')], null, 'light'), ['fs_read', 'git_status']);
});

test('explains host-only refusals and previews tool arguments', () => {
  assert.match(agentErrorText('paired clients cannot exercise local desktop authority'), /from the host itself/);
  assert.equal(agentErrorText('Something else.'), 'Something else.');
  assert.equal(argsPreview('run_command', { command: 'ls' }), 'ls');
  assert.equal(argsPreview('move', { from: 'a', to: 'b' }), 'a → b');
  assert.equal(argsPreview('list', {}), 'list');
});

test('a call approved by "Approve for me" keeps its note once it starts running', () => {
  const start: AgentEvent = { ...base(), type: 'tool-started', toolCallId: 'c', tool: 't', args: {}, environment: 'sandbox', sandbox };
  const approved: AgentEvent = { ...base(), type: 'approval-reviewed', toolCallId: 'c', approvalId: 'a', phase: 'approved', reason: 'in scope' };
  const escalated: AgentEvent = { ...approved, phase: 'escalated' };
  // The core announces the call again when it runs after an approval.
  const [entry] = reduce([start, approved, start]).timeline;
  assert.equal(entry?.status, 'running');
  assert.equal(entry?.reviewNote, 'Approved for you: in scope');
  assert.equal(reduce([start, escalated, start]).timeline[0]?.reviewNote, undefined);
});

test('a run is interrupted only if the host reports it, not if another client is running it', () => {
  assert.equal(runWasInterrupted('interrupted'), true);
  for (const status of ['running', 'awaiting-approval', 'idle', 'completed', 'failed', 'cancelled']) {
    assert.equal(runWasInterrupted(status), false);
  }
});

test('a task the host never stored is sent again instead of continued', () => {
  const user = (text: string, second: number) => ({ role: 'user' as const, text, timestamp: `2026-01-01T00:00:0${second}Z` });
  const reply = { role: 'assistant' as const, text: 'done', timestamp: '2026-01-01T00:00:02Z' };
  assert.equal(unsentPrompt([user('fix the bug', 1)], []), 'fix the bug');
  assert.equal(unsentPrompt([user('one', 1), reply, user('two', 3)], [user('one', 1), reply]), 'two');
  assert.equal(unsentPrompt([user('one', 1), reply, user('two', 3)], [user('one', 1), reply, user('two', 4)]), null);
  // The same words as an earlier task that the host does hold.
  assert.equal(unsentPrompt([user('again', 1), reply, user('again', 3)], [user('again', 1), reply]), 'again');
  assert.equal(unsentPrompt([user('phone clock ahead', 5)], [user('phone clock ahead', 2)]), null);
  const old = { role: 'user' as const, text: 'again', timestamp: '' };
  assert.equal(unsentPrompt([old], [old]), null);
  assert.equal(unsentPrompt([old, old], [old]), 'again');
  assert.equal(unsentPrompt([old, user('again', 3)], [user('again', 3)]), null);
  // A screen loaded from the host shows what the host holds.
  assert.equal(unsentPrompt([user('one', 1), reply], [user('one', 1), reply]), null);
  assert.equal(unsentPrompt([], []), null);
});

test('replaying a stored commit consumes streamed text without hiding another reply at the same time', () => {
  const message = { role: 'assistant' as const, text: 'saved', timestamp: 't' };
  const replay = applyEvent({ ...emptyView, messages: [message], streaming: 'saved', reasoning: 'thinking' },
    { ...base(), type: 'message-committed', message });
  assert.deepEqual(replay.messages, [message]);
  assert.equal(replay.streaming, '');
  assert.equal(replay.reasoning, '');
  const next = applyEvent(replay, { ...base(), type: 'message-committed', message: { ...message, text: 'more' } });
  assert.equal(next.messages.length, 2);
});

test('replaying an interrupted run clears partial text before a resume', () => {
  const replay = reduce([
    { ...base(), type: 'run-interrupted' },
    { ...base(), type: 'run-resumed' },
  ], { ...emptyView, streaming: 'old', reasoning: 'old thought' });
  assert.equal(replay.running, true);
  assert.equal(replay.streaming, '');
  assert.equal(replay.reasoning, '');
});

test('tool output stays attached to its own run when a later task reuses a call id', () => {
  const start: AgentEvent = { ...base(), type: 'tool-started', toolCallId: 'c', tool: 't', args: {}, environment: 'sandbox', sandbox };
  const view = reduce([start, { ...base(), type: 'tool-output', toolCallId: 'c', tool: 't', chunk: 'first' },
    { ...start, runId: 'next' }, { ...base(), type: 'tool-output', runId: 'next', toolCallId: 'c', tool: 't', chunk: 'second' },
    { ...base(), type: 'tool-output', toolCallId: 'c', tool: 't', chunk: ' late' }]);
  assert.deepEqual(view.timeline.map(entry => entry.output), ['first late', 'second']);
  assert.equal(new Set(transcriptRows(view).map(row => row.key)).size, 2);
});

test('remote child events keep siblings separate and reset approvals across turns', () => {
  const child = { toolCallId: 'batch', childSessionId: 'one', model: 'm', prompt: 'test' };
  const view = reduce([
    { ...base(), ...child, type: 'subagent-queued', name: 'QA', role: 'reviewer' },
    { ...base(), ...child, type: 'subagent-started', childRunId: 'first' },
    { ...base(), ...child, type: 'subagent-started', childSessionId: 'two' },
    { ...base(), ...child, type: 'subagent-progress', status: 'awaiting-approval', approvalId: 'approval' },
    { ...base(), ...child, type: 'subagent-progress', childSessionId: 'two',
      activity: { id: 'op', status: 'running', tool: 'read' } },
  ]);
  assert.equal(view.delegations[0]?.approvalId, 'approval');
  assert.equal(view.delegations[1]?.toolActivity?.[0]?.tool, 'read');
  assert.equal(view.delegations[0]?.parentRunId, 'r');
  const done = applyEvent(view, { ...base(), ...child, type: 'subagent-completed', status: 'completed', summary: 'ok' });
  assert.equal(done.delegations[0]?.approvalId, null);
  const next = applyEvent(done, { ...base(), ...child, type: 'subagent-started', childRunId: 'second' });
  assert.equal(next.delegations.length, 2);
  assert.equal(next.delegations[0]?.name, 'QA');
  assert.equal(next.delegations[0]?.role, 'reviewer');
  assert.equal(next.delegations[0]?.summary, undefined);
});

test('subagent labels survive replay without exposing instructions', () => {
  assert.equal(subagentName('2007-abcd'), 'Cedar 007');
  assert.equal(subagentName('ffff-1234'), 'Wren 4095');
  assert.equal(argsPreview('spawn_subagent', { prompt: 'private task' }), 'Delegate task');
});

test('viewFromDetail inherits record created_at so completed turns stay interleaved with actions', () => {
  const view = viewFromDetail({
    session: {
      id: 's1', title: 'Task', model: 'm', runtime_id: 'light',
      permission_mode: 'ask', permission_settings: { auto_approve_sandboxed_actions: true, auto_approve_host_actions: false },
      last_run_status: 'completed', created_at: '2026-12-20 00:00:00', updated_at: '2026-12-20 00:01:00',
    },
    messages: [
      { created_at: '2026-12-20 00:00:01', payload: { role: 'user', text: 'Fix it', timestamp: '' } },
      { created_at: '2026-12-20 00:00:02', payload: { role: 'assistant', text: 'Checking first.', toolCalls: [{ id: 'c1', name: 'read', arguments: {} }], timestamp: '' } },
      { created_at: '2026-12-20 00:00:05', payload: { role: 'assistant', text: 'All fixed!', timestamp: '' } },
    ],
    tool_executions: [
      { id: 'e1', run_id: 'r1', tool_call_id: 'c1', tool: 'read', arguments: {}, environment: 'sandbox', status: 'completed', created_at: '2026-12-20 00:00:03' },
    ] as never,
    pending_approvals: [],
  });
  const rows = transcriptRows(view);
  assert.deepEqual(rows.map(r => r.kind === 'tool' ? `tool:${r.entry.tool}` : `${r.message.role}:${'text' in r.message ? r.message.text : ''}`), [
    'user:Fix it',
    'assistant:Checking first.',
    'tool:read',
    'assistant:All fixed!',
  ]);
});

test('a question waits for its answer and never outlives the run', () => {
  const asked = { ...base(), type: 'question-asked', questionId: 'q', question: 'Which port?', options: ['8080'] } satisfies AgentEvent;
  const waiting = applyEvent(emptyView, asked);
  assert.deepEqual(waiting.question, { runId: 'r', questionId: 'q', question: 'Which port?', options: ['8080'] });
  assert.equal(applyEvent(waiting, { ...base(), type: 'question-answered', questionId: 'q', answer: '8080' }).question, null);
  assert.equal(applyEvent(waiting, { ...base(), type: 'run-cancelled' }).question, null);
});

test('task drafts stay with their session and a deleted session cannot supply a new task prompt', () => {
  const drafts = createTaskDrafts();
  drafts.save(null, 'New task', []);
  drafts.save('a', 'Follow up', []);
  assert.deepEqual(drafts.take('b'), { text: '', queued: [] });
  assert.deepEqual(drafts.take('a'), { text: 'Follow up', queued: [] });
  assert.deepEqual(drafts.take('a'), { text: '', queued: [] });
  drafts.save('b', 'Delete this', [queuedTask('Also delete this')], 'run');
  drafts.remove('b');
  assert.deepEqual(drafts.take('b'), { text: '', queued: [] });
  assert.deepEqual(drafts.take(null), { text: 'New task', queued: [] });
});

test('only restore unread steering to its running task, and never auto-send it into a different run', () => {
  const drafts = createTaskDrafts();
  const first = queuedTask('Use tabs'), second = queuedTask('Test it');
  const consumed = { role: 'user', text: first.text, steerId: first.id, timestamp: 't' } as const;
  drafts.save('a', 'Next draft', [first, second], 'run');
  assert.deepEqual(drafts.take('a', [consumed], 'run'), { text: 'Next draft', queued: [second] });
  for (const run of [undefined, 'different']) {
    drafts.save('a', 'Next draft', [first, second], 'run');
    assert.deepEqual(drafts.take('a', [consumed], run), { text: 'Test it\n\nNext draft', queued: [] });
  }
});

test('a steered message is shown once and leaves the queue when the run reads it', () => {
  const [first, second] = [queuedTask('use tabs'), queuedTask('add tests')];
  assert.notEqual(first.id, second.id);
  assert.match(first.id, /^[A-Za-z0-9_-]{1,128}$/);
  const message = { role: 'user', text: first.text, steerId: first.id, timestamp: 't' } as const;
  const read = { ...base(), type: 'message-committed', message } satisfies AgentEvent;
  assert.deepEqual(reduce([read, read]).messages, [message]);
  assert.deepEqual(stillQueued([first, second], [message]), [second]);
});

test('a missed task acknowledgement survives navigation and is resolved exactly once', () => {
  const drafts = createTaskDrafts();
  const task = queuedTask('Again');
  const previous = { role: 'user', text: 'Again', timestamp: '2020-01-01' } as const;
  drafts.unconfirmed('session', task, [previous]);
  drafts.save('session', 'Next', []);
  assert.equal(drafts.needsCheck('session'), true);
  assert.equal(drafts.checkStart('other', [previous], [{ id: task.id }]), undefined);
  assert.equal(drafts.take('session').text, 'Next');
  assert.deepEqual(drafts.checkStart('session', [previous], [{ id: 'older' }]), { text: 'Again', accepted: false });
  assert.equal(drafts.checkStart('session', [previous], []), undefined);
  drafts.unconfirmed('session', task, [previous]);
  assert.equal(drafts.checkStart('session', [], [{ id: task.id }])?.accepted, true);
  drafts.unconfirmed('session', task, [previous]);
  assert.equal(drafts.checkStart('session', [previous, previous], [])?.accepted, true);
  drafts.unconfirmed('session', task, []);
  drafts.remove('session');
  assert.equal(drafts.needsCheck('session'), false);
});

test('only inline task photos can render or ship, within the count and upload limits', () => {
  const photo = 'data:image/jpeg;base64,/9j/';
  assert.equal(taskImageProblem('', Array(8).fill(photo)), null);
  assert.match(taskImageProblem('task', Array(9).fill(photo))!, /eight/);
  assert.match(taskImageProblem('task', [photo + 'x'.repeat(20 * 1024 * 1024)])!, /upload limit/);
  for (const bad of ['https://example.com/p.jpg', 'data:image/svg+xml;base64,QQ==', 'data:image/png;base64,', 'file:///photo']) {
    assert.equal(isTaskImage(bad), false);
    assert.match(taskImageProblem('task', [bad])!, /JPEG/);
  }
});

test('image-only drafts and queued follow-ups stay with their own task and run', () => {
  const photo = 'data:image/png;base64,YQ==', other = 'data:image/webp;base64,Yg==';
  const drafts = createTaskDrafts();
  const task = queuedTask('', [photo]);
  drafts.save('a', '', [task], 'run', [other]);
  assert.deepEqual(drafts.take('b'), { text: '', queued: [] });
  assert.deepEqual(drafts.take('a', [], 'run'), { text: '', queued: [task], images: [other] });
  drafts.save('a', 'Explain', [task], 'run', [other]);
  assert.deepEqual(drafts.take('a'), { text: 'Explain', queued: [], images: [photo, other] });
  const saved = { role: 'user' as const, text: '', timestamp: 't', images: [photo], steerId: task.id };
  drafts.save('a', '', [task], 'run', [other]);
  assert.deepEqual(drafts.take('a', [saved]), { text: '', queued: [], images: [other] });
  const different = { ...saved, images: [other], steerId: undefined };
  drafts.unconfirmed('a', task, []);
  assert.deepEqual(drafts.checkStart('a', [different], []), { text: '', images: [photo], accepted: false });
  drafts.unconfirmed('a', task, []);
  assert.equal(drafts.checkStart('a', [saved], [])?.accepted, true);
  assert.equal(unsentPrompt([saved], [different]), '');
  assert.equal(unsentPrompt([saved], [saved]), null);
});
