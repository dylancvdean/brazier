import assert from 'node:assert/strict';
import test from 'node:test';
import { deviceAgent, agentTools, WEB_TOOLS } from './agent.ts';
import { conversationStore, type TextFiles } from './conversations.ts';
import { localEngine, type Runtime, type LocalTools } from './engine.ts';
import { workspace } from './shell.ts';
import { runLocalTool, toolDefinitions } from './tools.ts';

test('virtual shell keeps files, cwd, quoting and literal pipes across reloads', () => {
  const sh = workspace();
  sh.execute('mkdir -p tasks/research');
  sh.execute('cd tasks/research');
  sh.execute("printf 'B,2\\nA,1\\nB,3\\n' > input");
  sh.execute("echo 'C,4' >> input");
  sh.execute("cut -d , -f 1 input | sort | uniq > 'my list'");
  assert.equal(sh.execute("cat 'my list'"), 'A\nB\nC\n');
  assert.equal(sh.execute('grep -i b input | wc -l'), '2\n');
  assert.equal(sh.execute("echo 'a | b > c'"), 'a | b > c\n');
  assert.equal(sh.execute('tail -n 2 input | head -n 1'), 'B,3\n');
  const copy = workspace(sh.snapshot());
  assert.equal(copy.cwd(), '/tasks/research');
  copy.execute('mv input ../records');
  copy.execute('cp ../records out');
  copy.execute('rm ../records');
  assert.equal(copy.execute('ls'), 'my list\nout\n');
  assert.equal(copy.execute('wc -l out'), '4\n');
});

test('shell cannot reach the phone, escape the root or invoke external tools', () => {
  const sh = workspace();
  const initial = sh.snapshot();
  for (const bad of ['cd ..', 'echo 1 > ../../models.json', 'cat /etc/passwd', 'curl https://example.org',
    'sh -c id', 'echo $(pwd)', 'echo x; ls', 'touch file | invalid', 'rm -rf /', 'mkdir /not/here',
    'echo hi > /', 'cat >', 'echo a > x > y', "echo 'open", 'echo a || wc', 'ls |'.repeat(13) + 'wc']) {
    assert.throws(() => sh.execute(bad), Error, bad);
    assert.equal(sh.snapshot(), initial);
  }
  assert.throws(() => workspace('{"entries":[],"cwd":"/"}'));
  sh.execute('echo ok > __proto__');
  assert.equal(sh.execute('cat __proto__'), 'ok\n');
});

test('workspace enforces bounded input, entry count and file limits without partial writes', () => {
  const sh = workspace();
  assert.throws(() => sh.execute('echo ' + 'x'.repeat(8192)));
  for (let i = 0; i < 4; i++) sh.execute('echo ' + 'x'.repeat(8000) + ' >> file');
  const saved = sh.snapshot();
  assert.throws(() => sh.execute('cat file >> file'));
  assert.equal(sh.snapshot(), saved);
  sh.execute('cp file two');
  sh.execute('cp file three');
  sh.execute('cp file four');
  assert.throws(() => sh.execute('cp file five'), /full/);
  for (let i = 0; i < 59; i++) sh.execute('touch f' + i);
  assert.throws(() => sh.execute('touch overflow'), /Too many/);
});

const noWeb: LocalTools = { definitions: toolDefinitions, run: async () => { throw new Error('Unexpected tool'); } };
test('arithmetic respects precedence and refuses scripts and nonfinite values', async () => {
  const tools = agentTools(workspace(), noWeb);
  const calc = (expression: string) => tools.run('calculate', JSON.stringify({ expression }), new AbortController().signal);
  assert.equal((await calc('-(2 + 3) * 4 + 8/2')).output, '-16');
  assert.equal((await calc('2 * .5 + 11 % 3')).output, '3');
  for (const bad of ['3/0', '1 2', '1+', 'Math.random()', '(1+3', '1;alert(1)', '('.repeat(300)]) {
    await assert.rejects(calc(bad));
  }
});

function fixture(generateWithTools: Runtime['generateWithTools']) {
  const data = new Map<string, string>();
  const files: TextFiles = {
    read: async (name) => data.get(name) ?? null,
    write: async (name, value) => { data.set(name, value); },
    remove: async (name) => { data.delete(name); },
  };
  let serial = 0;
  const newId = () => String(++serial);
  const requests: string[] = [];
  const base: LocalTools = {
    definitions: toolDefinitions,
    run: (name, args, signal) => runLocalTool(name, args, { fetch: async (url) => {
      requests.push(url);
      return new Response('<html><body>Example text</body></html>', { headers: { 'Content-Type': 'text/html' } });
    } }, signal),
  };
  const runtime: Runtime = {
    id: 'llama.cpp', available: async () => true, load: async () => {}, unload: async () => {},
    generate: async () => 'normal', generateWithTools, builtIn: async () => [{ id: 'model' }],
  };
  const engine = localEngine([runtime, { ...runtime, id: 'apple', builtIn: async () => [{ id: 'other' }], generateWithTools: undefined }],
    async () => [], base);
  const device = { ...engine, ...conversationStore(files, newId), tools: async () => [] };
  const agent = deviceAgent(device, files, newId, base, engine.chatUsing);
  return { data, requests, agent, device };
}

const shellCall = { name: 'shell', arguments: '{"command":"echo done > report"}' };
const webCall = { name: 'fetch_url', arguments: '{"url":"https://example.org"}' };
const user = [{ role: 'user', content: 'Write a report.' }];

test('agent turns use private files and tool history, sharing neither with chat nor another task', async () => {
  let round = 0;
  const { agent, device, data, requests } = fixture(async (messages, definitions) => {
    assert.equal(messages[0].role, 'system');
    assert.equal(definitions.length, 2);
    return round++ ? { content: 'Finished.', calls: [] } : { content: '', calls: [shellCall, webCall] };
  });
  assert.deepEqual((await agent.models()).map((m) => m.id), ['model']);
  assert.deepEqual(WEB_TOOLS, ['web_search', 'fetch_url']);
  const first = await agent.createConversation('first');
  const second = await agent.createConversation('second');
  const calls: boolean[] = [];
  const answer = await agent.chat('model', user, new AbortController().signal, {
    onToken: () => {}, onToolCall: (call) => calls.push(!!call.is_error),
  }, ['shell', 'calculate'], { conversation: first.id, parent: 'm' });
  assert.equal(answer, 'Finished.');
  assert.deepEqual(calls, [false, true]);
  assert.deepEqual(requests, []);
  assert.equal((await agent.workspace.read(first.id)).execute('cat report'), 'done\n');
  await agent.workspace.execute(first.id, 'cp report copy');
  assert.equal((await agent.workspace.read(first.id)).files().length, 2);
  assert.deepEqual((await agent.workspace.read(second.id)).files(), []);
  assert.deepEqual(await device.conversations(), []);
  await assert.rejects(agent.workspace.read('../outside'));
  await assert.rejects(agent.chat('other', user, new AbortController().signal, () => {}, ['shell'], { conversation: first.id, parent: 'm' }));
  await agent.deleteConversation(first.id);
  assert.equal(data.has('agent-files-' + first.id + '.json'), false);
});

test('agent web access uses the guarded HTTPS client when explicitly enabled', async () => {
  let round = 0;
  const { agent, requests } = fixture(async () => round++ ? { content: 'ok', calls: [] } : {
    content: '', calls: [webCall, { name: 'fetch_url', arguments: '{"url":"https://127.0.0.1/"}' }],
  });
  const { id } = await agent.createConversation('web');
  const results: boolean[] = [];
  await agent.chat('model', user, new AbortController().signal, {
    onToken: () => {}, onToolCall: (call) => results.push(!!call.is_error),
  }, ['fetch_url'], { conversation: id, parent: 'm' });
  assert.deepEqual(results, [false, true]);
  assert.deepEqual(requests, ['https://example.org/']);
});

test('stopping an agent discards its pending workspace edits', async () => {
  const stop = new AbortController();
  const { agent } = fixture(async () => ({ content: '', calls: [shellCall] }));
  const { id } = await agent.createConversation('abort');
  await assert.rejects(agent.chat('model', user, stop.signal, { onToken: () => {}, onToolCall: () => stop.abort() },
    ['shell'], { conversation: id, parent: 'm' }));
  assert.deepEqual((await agent.workspace.read(id)).files(), []);
});

test('agent caps calls and rounds even if ordinary chat has unlimited tools', async () => {
  let rounds = 0;
  const { agent } = fixture(async (_, definitions) => {
    rounds++;
    return definitions.length ? { content: '', calls: [shellCall] } : { content: 'summary', calls: [] };
  });
  const { id } = await agent.createConversation('limit');
  const turn = { conversation: id, parent: 'm' };
  assert.equal(await agent.chat('model', user, new AbortController().signal, () => {}, ['shell'], turn), 'summary');
  assert.equal(rounds, 7);
  const noisy = fixture(async () => ({ content: '', calls: Array(5).fill(shellCall) }));
  await noisy.agent.createConversation('limit');
  await assert.rejects(noisy.agent.chat('model', user, new AbortController().signal, () => {}, ['shell'], turn), /Too many/);
});
