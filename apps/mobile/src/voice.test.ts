import { voiceStream } from './voiceStream.ts';
import { URL } from 'node:url';
import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { canDictate, offerVoice, sessionUpdate, voiceUrl, type VoiceSession } from './voice.ts';
import { consumeChatStream, daemonClient, generationLabel, type DownloadJob } from './api.ts';
import { groups, mergeSettings, parseSetting } from './hostFields.ts';
import { decode, encode, packetizer, wav } from './pcm.ts';
import { downloadGroups, downloadGroupId, friendlyName } from './hostModels.ts';

const id = '21623a5f-6e44-4a58-b89b-d3fd5839b98d';
const credential = { origin: 'https://example.org:9123', instanceId: 'test', apiKey: 'mock' };
const session: VoiceSession = {
  id, ws_url: '/api/v1/voice/sessions/' + id + '/stream', ws_protocol: 'brazier.voice.ticket',
  wire_protocol: 'openai-realtime-duplex', tools: [{ name: 'lookup' }], persona_text: 'Brief', engine: 'fish-mlx',
  audio: { input_sample_rate: 16000, output_sample_rate: 44100, format: 'pcm16' },
};

test('voice replaces Send only for idle, empty, supported conversations', () => {
  const ready = { voice_enabled: true, audio_interfaces: { realtime_voice: { available: true } } };
  assert.equal(offerVoice(ready, true, ' ', false), true);
  assert.equal(offerVoice(ready, false, '', false), false);
  assert.equal(offerVoice(ready, true, 'Hello', false), false);
  assert.equal(offerVoice(ready, true, '', true), false);
  assert.equal(offerVoice({ ...ready, voice_enabled: false }, true, '', false), false);
  assert.equal(offerVoice({ voice_enabled: true }, true, '', false), false);
  assert.equal(canDictate(ready), false);
  assert.equal(canDictate({ voice_enabled: false, audio_interfaces: { streaming_asr: { available: true } } }), true);
});

test('voice stream stays on the paired origin and tools require opt-in', () => {
  assert.equal(voiceUrl(credential.origin, session), 'wss://example.org:9123' + session.ws_url);
  for (const patch of [{ ws_url: 'https://other.example' }, { ws_protocol: '' }, { id: '..' }, { wire_protocol: 'unknown' }])
    assert.throws(() => voiceUrl(credential.origin, { ...session, ...patch }));
  assert.deepEqual(sessionUpdate(session, false).session.tools, []);
  assert.equal(sessionUpdate(session, true).session.tool_choice, 'auto');
});

test('voice session requests use the paired credential and delete only the created session', async () => {
  const requests: string[] = [];
  const client = daemonClient(async (url, init) => {
    assert.equal(new Headers(init.headers).get('authorization'), 'Bearer mock');
    requests.push(init.method + ' ' + url.slice(credential.origin.length));
    if (init.method === 'POST') assert.deepEqual(JSON.parse(init.body!), {
      supported_protocols: ['openai-realtime-duplex'], model_id: 'fish-mlx:test', persona_text: 'Brief',
    });
    return Response.json(session);
  }, credential);
  const created = await client.startVoice('fish-mlx:test', ' Brief ');
  await client.stopVoice(created.id);
  assert.deepEqual(requests, ['POST /api/v1/voice/sessions', 'DELETE /api/v1/voice/sessions/' + id]);
});

test('microphone buffers round-trip to 80 ms mono packets and a 16 kHz WAV', () => {
  const bytes = Uint8Array.from({ length: 5120 }, (_, i) => i % 256);
  const sent: string[] = [];
  const packet = packetizer(data => sent.push(data));
  const frames = [bytes.slice(0, 624), bytes.slice(624, 3000), bytes.slice(3000)];
  for (const frame of frames) packet(decode(encode(frame)));
  assert.deepEqual(sent, [0, 2560].map(i => Buffer.from(bytes.slice(i, i + 2560)).toString('base64')));
  const file = Buffer.from(wav(frames), 'base64');
  assert.equal(file.toString('ascii', 0, 4), 'RIFF');
  assert.equal(file.readUInt32LE(24), 16000);
  assert.equal(file.readUInt32LE(40), 5120);
  assert.deepEqual(file.subarray(44), Buffer.from(bytes));
  assert.throws(() => wav([]));
});

test('settings preserve concurrent edits and credentials, reject conflicts and validate limits', () => {
  assert.deepEqual(mergeSettings({ a: 1 }, { a: 2 }, { a: 1, b: 3, brave_api_key: 'saved' }), { a: 2, b: 3, brave_api_key: 'saved' });
  assert.throws(() => mergeSettings({ a: 1 }, { a: 2 }, { a: 3 }));
  assert.throws(() => parseSetting(['temperature', 'Temperature', 'decimal', 0, 2], '3'));
  assert.equal(parseSetting(['max_tokens', 'Limit', 'number', 1], ''), null);
  assert.equal(parseSetting(['default_chat_prompt', 'Prompt', 'prompt'], ''), '');
});

test('mobile preferences refer to desktop fields and Advanced and Voice share one host key', () => {
  const schema = readFileSync(new URL('../../gpui/src/settings/schema.rs', import.meta.url), 'utf8');
  for (const group of groups) for (const [key] of group.fields) assert.ok(schema.includes('"' + key + '"'), key);
  assert.deepEqual(groups.filter(g => g.fields.some(f => f[0] === 'voice_enabled')).map(g => g.title), ['Voice & transcription', 'Advanced']);
});

test('generation statistics stay separate from reply text', async () => {
  const stats = { prompt_tokens: 100, cached_tokens: 40, completion_tokens: 20, decode_duration_ms: 500 };
  let label = '';
  const body = new Response('data: ' + JSON.stringify({ brazier: { generation: stats } }) + '\n\ndata: [DONE]\n\n').body!;
  assert.equal(await consumeChatStream(body, new AbortController().signal, {
    onToken: () => assert.fail(), onGeneration: value => { label = generationLabel(value); },
  }), '');
  assert.equal(label, '100 prompt · 40 cached · 20 generated · 40.0 tok/s');
});

test('explicit download groups keep independent transfers separate and labels preserve quantization', () => {
  const group = downloadGroupId();
  assert.match(group, /^[a-f0-9-]{36}$/);
  const jobs = [{ id: 'a', download_group: group }, { id: 'b' }, { id: 'c', download_group: group }] as DownloadJob[];
  assert.deepEqual(downloadGroups(jobs), [[jobs[0], jobs[2]], [jobs[1]]]);
  assert.equal(friendlyName('gguf:owner/repo/test-Q4_K_M-00001-of-00002.gguf', 'Test'), 'Test · Q4_K_M');
});

test('changing Advanced updates the full, latest host document without losing unedited fields', async () => {
  const initial = { voice_enabled: false, temperature: 0.4 };
  const client = daemonClient(async (url, init) => {
    assert.equal(url, credential.origin + '/api/v1/runtime/settings');
    if (!init.method) return Response.json({ ...initial, temperature: 0.8, brave_api_key: 'preserve' });
    assert.equal(init.method, 'PUT');
    return Response.json(JSON.parse(init.body!));
  }, credential);
  assert.deepEqual(await client.saveDefaults(initial, { voice_enabled: true }),
    { voice_enabled: true, temperature: 0.8, brave_api_key: 'preserve' });
});

test('dictation and voice tool outputs use different endpoints', async () => {
  const client = daemonClient(async (url, init) => {
    const body = JSON.parse(init.body!);
    if (url.endsWith('/v1/audio/transcriptions')) {
      assert.deepEqual(body, { file_base64: 'UklGRg==', engine: 'streaming-asr', stream: false, mime_type: 'audio/wav' });
      return Response.json({ text: 'Hello' });
    }
    assert.equal(url, credential.origin + session.ws_url.replace(/stream$/, 'tools/execute'));
    assert.equal(body.call_id, 'call-1');
    return Response.json({ ok: true, output: '3' });
  }, credential);
  assert.equal((await client.transcribe('UklGRg==', 'streaming-asr')).text, 'Hello');
  assert.equal((await client.voiceTool(id, { call_id: 'call-1', name: 'lookup', arguments: {} })).output, '3');
});

test('a generated title cannot overwrite a manual rename observed before save', async () => {
  const client = daemonClient(async (url, init) => {
    assert.notEqual(init.method, 'PATCH');
    return Response.json(url.endsWith('completions') ? { choices: [{ message: { content: 'Suggested title' } }] }
      : { id, title: 'Manual title' });
  }, credential);
  assert.equal(await client.suggestTitle({ id, title: 'Original' }, 'model', 'Hello', 'Welcome'), undefined);
});

test('remote connections cannot forward an existing secret to a replacement URL', async () => {
  const old = { id: 'test', enabled: true, base_url: 'https://example.com', has_api_key: true };
  const client = daemonClient(async (_, init) => {
    assert.equal(init.method, undefined);
    return Response.json({ data: [old] });
  }, credential);
  await assert.rejects(client.changeIntegration('/api/v1/remote/connections', old, { ...old, base_url: 'https://new.example' }), /new key/);
  await assert.rejects(client.changeIntegration('/api/v1/remote/connections', undefined, { ...old, id: 'TEST' }), /lowercase/);
});

test('the checked-in Xcode voice bridge matches the Expo prebuild source', () => {
  const read = (file: string) => readFileSync(new URL('../' + file, import.meta.url), 'utf8');
  assert.equal(read('ios/Brazier/BrazierVoice.m'), read('plugins/voice/BrazierVoice.m'));
  assert.ok(read('ios/Brazier.xcodeproj/project.pbxproj').includes('BrazierVoice.m in Sources'));
});

function simulatedCall(tools = false) {
  const sent: { type: string; audio?: string }[] = [];
  const played: string[] = [];
  const turns: string[] = [];
  const renewals: boolean[] = [];
  const replies: (() => void)[] = [];
  const stream = voiceStream({
    session, tools, muted: false, send: message => sent.push(JSON.parse(message)),
    play: data => played.push(data), flush: () => played.splice(0), level: () => {},
    turn: (label, text, replace) => {
      if (replace) turns.pop();
      turns.push(label + ' ' + text);
    },
    fail: message => assert.fail(message), renew: muted => renewals.push(muted),
    execute: () => new Promise(resolve => replies.push(() => resolve({ ok: true, output: 'result' }))),
  });
  const receive = (type: string, fields = {}) => stream.message(JSON.stringify({ type, ...fields }));
  const tool = (call_id: string) => receive('response.function_call_arguments.done', { call_id, name: 'lookup', arguments: '{}' });
  return { stream, sent, played, turns, renewals, replies, receive, tool };
}

test('muted capture sends silence, sustained speech interrupts playback, close stops the stream', () => {
  const { stream, sent, played, receive } = simulatedCall();
  const speech = encode(new Uint8Array(2560).fill(64));
  stream.mute(true);
  stream.capture(speech);
  assert.equal(sent.at(-1)?.audio, encode(new Uint8Array(2560)));
  stream.mute(false);
  receive('response.output_audio.delta', { delta: encode(new Uint8Array(44100)) });
  stream.capture(speech);
  assert.equal(played.length, 1);
  stream.capture(speech);
  assert.equal(played.length, 0);
  assert.equal(sent.filter(event => event.type === 'response.cancel').length, 1);
  assert.equal(sent.at(-1)?.audio, speech);
  stream.stop();
  const count = sent.length;
  stream.capture(speech);
  assert.equal(sent.length, count);
});

test('partial assistant transcripts are replaced in place and the next turn starts fresh', () => {
  const { turns, receive } = simulatedCall();
  receive('conversation.item.input_audio_transcription.completed', { transcript: 'Hello' });
  receive('response.audio_transcript.delta', { delta: 'Hi' });
  receive('response.audio_transcript.delta', { delta: ' there' });
  receive('response.audio_transcript.done', { transcript: 'Hi there!' });
  receive('response.done');
  receive('response.text.delta', { delta: 'Welcome.' });
  assert.deepEqual(turns, ['You Hello', 'Assistant Hi there!', 'Assistant Welcome.']);
});

test('a model cannot start an unapproved tool and duplicate events do not repeat a call', async () => {
  const denied = simulatedCall();
  denied.tool('a');
  assert.equal(denied.replies.length, 0);
  const { tool, replies, sent } = simulatedCall(true);
  tool('a'); tool('b'); tool('a');
  assert.equal(replies.length, 2);
  replies[1]();
  await Promise.resolve();
  assert.equal(sent.at(-1)?.type, 'conversation.item.create');
  replies[0]();
  await Promise.resolve();
  assert.deepEqual(sent.map(event => event.type), ['session.update', 'conversation.item.create', 'conversation.item.create', 'response.create']);
});

test('renewal waits for pending tools and preserves mute, late tool results after close are ignored', async () => {
  const call = simulatedCall(true);
  call.stream.mute(true);
  call.tool('a');
  call.receive('sessionLimitApproaching');
  assert.equal(call.renewals.length, 0);
  call.replies[0]();
  await Promise.resolve();
  assert.deepEqual(call.renewals, [true]);
  const ending = simulatedCall(true);
  ending.tool('b');
  ending.stream.stop();
  ending.replies[0]();
  await Promise.resolve();
  assert.equal(ending.sent.length, 1);
});
