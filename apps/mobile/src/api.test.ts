import { turnReasoning } from './turnReasoning.ts';
import assert from 'node:assert/strict';
import { test } from 'node:test';
import { encodePairingInvite, parsePairingInvite } from '../../../packages/pairing/src/invite.ts';
import {
  attachmentsOf, branchPoints, branchSiblings, indexBranchSiblings, chatBranch, chatContext, latestBranchTip, toolCallsOf, userContent, viewedBranch, claimInvite, consumeChatStream, consumeZotStream, daemonClient, DaemonError,
  hostUser, interruptsRunningWork, pairingOrigin, pairingRequest, parseCredential, previewInvite, reasoningOf, regenerationPoint, UnreachableError,
} from './api.ts';

const origin = 'https://brazier.example';
const probeUrl = origin + '/api/v1/auth/pairings/00000000-0000-0000-0000-000000000000/preview';
const until = Math.floor(Date.now() / 1000) + 300;
const credential = { origin, instanceId: 'known-host', apiKey: 'paired-key' };

test('pinned invite requests are isolated through preview, identity check and claim', async () => {
  const basic = { origin, pairingId: 'new', code: 'one-time-code' };
  const input = { ...basic, certificateSha256: 'a'.repeat(64) };
  const regular = async () => assert.fail('must not change or use the shared client for a proposed pin');
  assert.equal(pairingRequest(regular, basic), regular);
  assert.throws(() => pairingRequest(regular, input), /Update the installed/);
  const paths: string[] = [];
  const isolated = pairingRequest(regular, input, async (url, body, pin) => {
    assert.equal(pin, input.certificateSha256);
    paths.push(url);
    const params = JSON.parse(body);
    assert.equal(params.code, url === probeUrl ? '' : input.code);
    const response = url === probeUrl ? { instance_id: 'known-host' }
      : url.endsWith('/claim') ? { api_key: 'replacement' }
      : { daemon: { display_name: 'Desktop', instance_id: 'known-host' },
        pairing: { id: 'new', client_name: 'Phone', scopes: ['inference'], expires_at: until } };
    return { status: 200, body: JSON.stringify(response) };
  });
  const preview = await previewInvite(isolated, input);
  const next = await claimInvite(isolated, input, preview);
  assert.deepEqual(next, { ...credential, apiKey: 'replacement', certificateSha256: input.certificateSha256 });
  assert.deepEqual(paths, [origin + '/api/v1/auth/pairings/new/preview', probeUrl, origin + '/api/v1/auth/pairings/new/claim']);
  await assert.rejects(isolated('https://elsewhere.example/api/v1/auth/pairings/new/claim',
    { method: 'POST', body: '{}' }), /Invalid pairing/);
  assert.equal(paths.length, 3);
  await assert.rejects(previewInvite(pairingRequest(regular, input, async () => ({ status: 400, body: '' })), input),
    /invite expired/);
});

test('pairing distinguishes TLS failures from a dropped connection without showing native traces', async () => {
  const input = { origin, pairingId: 'invite', code: 'code' };
  for (const [native, message] of [
    ['fetch failed: javax.net.ssl.SSLHandshakeException: Read error: ssl=0x123\nHANDSHAKE_FAILURE_ON_CLIENT_HELLO', /secure connection/],
    ['javax.net.ssl.SSLHandshakeException: The host certificate does not match the pinned Brazier certificate.', /confirm the change/],
    ['java.security.cert.CertPathValidatorException: Trust anchor missing', /verify the host certificate/],
    ['NSURLErrorDomain Code=-1200', /secure connection/],
  ] as const) {
    await assert.rejects(previewInvite(async () => { throw new Error(native); }, input), error => {
      assert.ok(error instanceof DaemonError && !(error instanceof UnreachableError));
      assert.match(error.message, message);
      assert.doesNotMatch(error.message, /0x123|javax|NSURLErrorDomain/);
      return true;
    });
  }
  await assert.rejects(previewInvite(async () => { throw new Error('offline'); }, input), UnreachableError);
});

test('the pairing timeout covers the response body and a stalled claim is never repeated', async t => {
  t.mock.timers.enable({ apis: ['setTimeout'] });
  const input = { origin, pairingId: 'invite', code: 'code' };
  let claims = 0;
  const fetch: Parameters<typeof claimInvite>[0] = async (url, init) => {
    if (url === probeUrl) return Response.json({ instance_id: credential.instanceId });
    if (url.endsWith('/claim')) claims++;
    return { ok: true, status: 200, body: null, json: () => new Promise((_, reject) => {
      init.signal?.addEventListener('abort', () => reject(new Error('aborted')), { once: true });
      t.mock.timers.tick(16_000);
    }) };
  };
  await assert.rejects(previewInvite(fetch, input), UnreachableError);
  const preview = await previewInvite(async () => Response.json({
    daemon: { instance_id: credential.instanceId, display_name: 'Host' },
    pairing: { id: 'invite', client_name: '', scopes: ['inference'], expires_at: until },
  }), input);
  await assert.rejects(claimInvite(fetch, input, preview), /host may have used/);
  assert.equal(claims, 1);
});

test('an unnamed invitation accepts the receiving phone’s system name at claim time', async () => {
  const bodies: unknown[] = [];
  const fetch: Parameters<typeof claimInvite>[0] = async (url, init) => {
    if (url === probeUrl) return Response.json({ instance_id: credential.instanceId });
    bodies.push(JSON.parse(init.body!));
    return url.endsWith('/preview') ? Response.json({
      daemon: { instance_id: credential.instanceId, display_name: 'Host' },
      pairing: { id: 'invite', client_name: '', scopes: ['inference'], expires_at: until },
    }) : Response.json({ api_key: credential.apiKey });
  };
  const input = { origin, pairingId: 'invite', code: 'code' };
  const preview = await previewInvite(fetch, input);
  await claimInvite(fetch, input, preview, ' Dylan’s iPhone ');
  assert.deepEqual(bodies.at(-1), { code: 'code', expected_daemon_instance_id: credential.instanceId, client_name: 'Dylan’s iPhone' });
});

test('previews both shared invite formats before claiming against the reviewed identity', async () => {
  const payload = encodePairingInvite({
    version: 1, origin, pairingId: 'invite', code: 'code', hostName: 'Host',
    expiresAt: until, scopes: ['inference'],
  });
  const invite = parsePairingInvite(payload);
  assert.ok(invite?.origin);
  assert.equal(parsePairingInvite(`Daemon URL: ${origin}\nPairing id: invite\nPairing code: code`)?.pairingId, 'invite');
  const input = { origin: invite.origin, pairingId: invite.pairingId, code: invite.code };
  const calls: string[] = [];
  const fetch: Parameters<typeof claimInvite>[0] = async (url, init) => {
    calls.push(url);
    assert.equal(new Headers(init.headers).has('authorization'), false);
    assert.equal(init.redirect, 'error');
    if (url === probeUrl) {
      assert.deepEqual(JSON.parse(init.body!), { code: '' });
      return Response.json({ instance_id: credential.instanceId });
    }
    if (url.endsWith('/preview')) {
      assert.deepEqual(JSON.parse(init.body!), { code: 'code' });
      return Response.json({
        pairing: { id: 'invite', client_name: 'Phone', scopes: ['inference'], expires_at: until },
        daemon: { instance_id: 'known-host', display_name: 'Host' },
      });
    }
    assert.deepEqual(JSON.parse(init.body!), { code: 'code', expected_daemon_instance_id: 'known-host' });
    return Response.json({ api_key: credential.apiKey });
  };
  const preview = await previewInvite(fetch, input);
  assert.equal(preview.daemon.display_name, 'Host');
  assert.deepEqual(calls, [origin + '/api/v1/auth/pairings/invite/preview']);
  assert.deepEqual(await claimInvite(fetch, input, preview), credential);
  assert.deepEqual(calls.slice(1), [probeUrl, origin + '/api/v1/auth/pairings/invite/claim']);
});

test('does not spend the invite when the host only supports a boot ID probe', async () => {
  const calls: string[] = [];
  const fetch: Parameters<typeof claimInvite>[0] = async (url) => {
    calls.push(url);
    return Response.json(url.endsWith('/claim') ? { api_key: 'issued-key' } : { boot_id: 'boot' });
  };
  await assert.rejects(claimInvite(fetch, { origin, pairingId: 'invite', code: 'code' }, {
    daemon: { instance_id: credential.instanceId, display_name: 'Host' },
    pairing: { id: 'invite', client_name: 'Phone', scopes: ['inference'], expires_at: until },
  }), /Update Brazier on the host/);
  assert.deepEqual(calls, [probeUrl]);
});

test('checks a saved host publicly before sending its bearer and distinguishes revoked access', async () => {
  let status = 200;
  let instance = credential.instanceId;
  const calls: Array<[string, string | null]> = [];
  const info = origin + '/api/v1/daemon/info';
  const client = daemonClient(async (url, request) => {
    calls.push([url, new Headers(request.headers).get('authorization')]);
    if (url === probeUrl) return Response.json({ instance_id: instance });
    return Response.json({
      product: 'brazier', management_api: { major: 1 },
      daemon: { instance_id: instance, display_name: 'Host' },
      client: { scopes: ['inference'] },
    }, { status });
  }, credential);
  assert.deepEqual(await client.verify(), { displayName: 'Host', scopes: ['inference'] });
  assert.deepEqual(calls.splice(0), [[probeUrl, null], [info, 'Bearer paired-key']]);
  status = 401;
  await assert.rejects(client.verify(), { status: 401, message: /Pair again/ });
  status = 200;
  instance = 'other-host';
  calls.length = 0;
  await assert.rejects(client.verify(), { status: 409, message: /identity changed/ });
  assert.deepEqual(calls, [[probeUrl, null]]);
});

test('rejects plaintext in production and only allows the exact Android emulator alias in debug mode', () => {
  const androidOrigin = 'http://10.0.2.2:7614';
  assert.throws(() => pairingOrigin(androidOrigin));
  assert.equal(pairingOrigin(androidOrigin, true), androidOrigin);
  assert.throws(() => pairingOrigin('http://10.0.2.2:7614/api', true));
  assert.throws(() => pairingOrigin('http://10.0.2.3:7614', true));
  assert.throws(() => parseCredential(JSON.stringify({ ...credential, origin: androidOrigin })));
  assert.deepEqual(parseCredential(JSON.stringify(credential)), credential);
});

test('prepares a selected text model for chat without management access', async () => {
  const client = daemonClient(async (url, init) => {
    if (url.endsWith('/v1/models')) return Response.json({ data: [
      { id: 'image', capabilities: { output_modalities: ['image'] } },
      { id: 'text', capabilities: { output_modalities: ['text'] } },
      { id: 'transcription', engine: 'streaming-asr', capabilities: { output_modalities: ['text'] } },
      { id: 'legacy-asr', owned_by: 'brazier:whisper.cpp', capabilities: { output_modalities: ['text'] } },
      { id: 'vllm-omni:voice', capabilities: { output_modalities: ['text', 'audio'] } },
      { id: 'fish-mlx:voice', capabilities: { output_modalities: ['text', 'audio'] } },
    ] });
    assert.equal(url, origin + '/api/v1/models/prepare');
    assert.deepEqual(JSON.parse(init.body!), { model_id: 'text', mode: 'chat' });
    return Response.json({ status: 'ready' });
  }, credential);
  assert.deepEqual((await client.models()).map(({ id }) => id), ['text']);
  assert.deepEqual(await client.prepare('text'), { status: 'ready' });
});

test('interrupts running work for a model change only once that is agreed', async () => {
  const client = daemonClient(async (_url, init) => {
    const headers = new Headers(init.headers as Record<string, string>);
    assert.equal(headers.get('authorization'), `Bearer ${credential.apiKey}`);
    return headers.get('x-brazier-confirm-interrupt') === 'true'
      ? Response.json({ status: 'ready' })
      : Response.json({ error: { message: 'Changing models will interrupt running tasks. Confirm to continue.' } }, { status: 409 });
  }, credential);
  const refused = await client.prepare('text').catch((cause: unknown) => cause);
  assert.ok(interruptsRunningWork(refused));
  assert.ok(!interruptsRunningWork(new DaemonError('The host changed after review.', 409)));
  assert.deepEqual(await client.prepare('text', undefined, undefined, true), { status: 'ready' });
});

test('manages Wikipedia archives and their download jobs on the host', async () => {
  const calls: Array<[string, string, string | undefined]> = [];
  const client = daemonClient(async (url, init) => {
    calls.push([init.method ?? 'GET', url, init.body]);
    if (url.endsWith('/models/downloads')) return Response.json({ data: [
      { id: 'job', kind: 'wikipedia', repo_id: 'wikipedia_en_top', filename: 'wikipedia_en_top_nopic_2026-09.zim',
        status: 'downloading', bytes_downloaded: 1, total_bytes: 2, error: null, label: 'Wikipedia' },
    ] });
    if (url.endsWith('/install')) return Response.json({ job_id: 'job', status: 'downloading' }, { status: 202 });
    if (init.method === 'DELETE') return Response.json({ removed: 'wikipedia_en_top' });
    return Response.json({ archives: [], fetched_at: 'now', catalog_error: null });
  }, credential);
  assert.deepEqual(await client.wikipediaLibrary(true), { archives: [], fetched_at: 'now', catalog_error: null });
  assert.deepEqual(await client.installWikipedia('wikipedia_en_top'), { job_id: 'job', status: 'downloading' });
  assert.equal((await client.downloadJobs())[0]?.repo_id, 'wikipedia_en_top');
  await client.pauseDownload('job');
  await client.resumeDownload('job');
  await client.cancelDownload('job');
  assert.deepEqual(await client.removeWikipedia('wikipedia_en_top'), { removed: 'wikipedia_en_top' });
  assert.deepEqual(calls.map(([method, url]) => [method, url.slice(origin.length)]), [
    ['GET', '/api/v1/knowledge/wikipedia?refresh=true'],
    ['POST', '/api/v1/knowledge/wikipedia/install'],
    ['GET', '/api/v1/models/downloads'],
    ['POST', '/api/v1/models/download/pause'],
    ['POST', '/api/v1/models/download/resume'],
    ['POST', '/api/v1/models/download/cancel'],
    ['DELETE', '/api/v1/knowledge/wikipedia/wikipedia_en_top'],
  ]);
  assert.equal(JSON.parse(calls[1]?.[2] ?? '').id, 'wikipedia_en_top');
});

test('Kiwix sources use their own library, install and remove routes', async () => {
  const calls: Array<[string, string]> = [];
  const library = { categories: [], sources: [], catalog_error: null };
  const client = daemonClient(async (url, init) => {
    calls.push([init.method ?? 'GET', url.slice(origin.length)]);
    if (url.endsWith('/install')) return Response.json({ job_id: 'job', status: 'pending' }, { status: 202 });
    if (init.method === 'DELETE') return Response.json({ removed: 'law.stackexchange.com_en_all' });
    return Response.json(library);
  }, credential);
  assert.deepEqual(await client.kiwixLibrary(), library);
  assert.deepEqual(await client.installKiwix('law.stackexchange.com_en_all'), { job_id: 'job', status: 'pending' });
  await client.removeKiwix('law.stackexchange.com_en_all');
  assert.deepEqual(calls, [
    ['GET', '/api/v1/knowledge/kiwix'],
    ['POST', '/api/v1/knowledge/kiwix/install'],
    ['DELETE', '/api/v1/knowledge/kiwix/law.stackexchange.com_en_all'],
  ]);
});

test('knowledge packs use their own library, install and remove routes', async () => {
  const calls: Array<[string, string]> = [];
  const library = { registry_url: null, packs: [], imports: [], registry_error: null };
  const client = daemonClient(async (url, init) => {
    calls.push([init.method ?? 'GET', url.slice(origin.length)]);
    if (url.endsWith('/install')) return Response.json({ job_id: 'job', status: 'pending' }, { status: 202 });
    if (init.method === 'DELETE') return Response.json({ removed: 'geonames' });
    return Response.json(library);
  }, credential);
  assert.deepEqual(await client.knowledgePacks(true), library);
  assert.deepEqual(await client.installKnowledgePack('geonames'), { job_id: 'job', status: 'pending' });
  await client.removeKnowledgePack('geonames');
  assert.deepEqual(calls, [
    ['GET', '/api/v1/knowledge/packs?refresh=true'],
    ['POST', '/api/v1/knowledge/packs/install'],
    ['DELETE', '/api/v1/knowledge/packs/geonames'],
  ]);
});

test('changing the model type can cancel the search, file listing and trust read together', async () => {
  const requests: Array<[string, AbortSignal | undefined]> = [];
  const client = daemonClient(async (url, init) => {
    requests.push([url.slice(origin.length), init.signal]);
    return Response.json({ data: [] });
  }, credential);
  const controller = new AbortController();
  const { signal } = controller;
  const pending = Promise.all([
    client.searchHub('a', 'whisper.cpp', signal),
    client.hubFiles('org/repo', 'whisper.cpp', signal),
    client.modelTrust('org/repo', signal),
  ]);
  controller.abort();
  await pending;
  assert.deepEqual(requests.map(([path]) => path), [
    '/api/v1/huggingface/models?q=a&engine=whisper.cpp&limit=40',
    '/api/v1/huggingface/models/org/repo/files?engine=whisper.cpp',
    '/api/v1/huggingface/models/org/repo/trust',
  ]);
  assert.ok(requests.every(([, pending]) => pending?.aborted));
});

test('the host model library uses the routes the desktop app uses', async () => {
  const calls: Array<[string, string, unknown]> = [];
  const client = daemonClient(async (url, init) => {
    calls.push([init.method ?? 'GET', url.slice(origin.length), init.body ? JSON.parse(init.body) : undefined]);
    if (url.endsWith('/v1/models')) return Response.json({ data: [{ id: 'whisper:base' }, { id: 'gguf:a/b.gguf' }] });
    if (url.includes('/models/settings')) return Response.json({ models: { 'gguf:a/b.gguf': { kind: 'text', top_k: 40 } }, kinds: {} });
    return Response.json({ data: [], job_id: 'job' });
  }, credential);
  // Unlike the chat list, the library keeps models that are not for chat.
  assert.deepEqual((await client.library()).map(({ id }) => id), ['whisper:base', 'gguf:a/b.gguf']);
  assert.deepEqual(await client.saveModelProfile('gguf:a/b.gguf', { kind: 'text', top_k: 40 }), { 'gguf:a/b.gguf': { kind: 'text', top_k: 40 } });
  await client.resetModelProfile('gguf:a/b.gguf');
  await client.removeModel('gguf:a/b.gguf');
  await client.searchHub('qwen 3', 'llama.cpp');
  await client.hubFiles('unsloth/Qwen3 GGUF');
  await client.queueModelDownload('unsloth/Qwen3', 'q4.gguf', 'llama.cpp');
  await client.queueSnapshot('mlx-community/Qwen3', 'mlx-vlm');
  await client.draftOptions('gguf:a/b.gguf');
  assert.deepEqual(calls, [
    ['GET', '/v1/models', undefined],
    ['PUT', '/api/v1/models/settings', { model_id: 'gguf:a/b.gguf', profile: { kind: 'text', top_k: 40 } }],
    ['POST', '/api/v1/models/settings/reset', { model_id: 'gguf:a/b.gguf' }],
    ['DELETE', '/api/v1/models', { model_id: 'gguf:a/b.gguf' }],
    ['GET', '/api/v1/huggingface/models?q=qwen%203&engine=llama.cpp&limit=40', undefined],
    ['GET', '/api/v1/huggingface/models/unsloth/Qwen3%20GGUF/files', undefined],
    ['POST', '/api/v1/models/download/queue', { repo_id: 'unsloth/Qwen3', filename: 'q4.gguf', revision: 'main', engine: 'llama.cpp' }],
    ['POST', '/api/v1/models/download/queue/snapshot/mlx', { repo_id: 'mlx-community/Qwen3', engine: 'mlx-vlm' }],
    ['GET', '/api/v1/models/draft-options?model_id=gguf%3Aa%2Fb.gguf', undefined],
  ]);
  assert.throws(() => client.hubFiles('not-a-repo'), /owner\/name/);
  assert.throws(() => client.modelTrust('a/b/c'), /owner\/name/);
});

test('chat follows the current history branch and omits non-text content from completion context', () => {
  const history = chatBranch([
    { id: 'root', parent_id: null, role: 'user', content: 'question' },
    { id: 'earlier', parent_id: 'root', role: 'assistant', content: 'old branch' },
    { id: 'latest', parent_id: 'root', role: 'assistant', content: [{ type: 'text', text: 'answer' }, { type: 'image' }] },
    { id: 'replaced', parent_id: 'latest', role: 'assistant', content: 'partial', status: 'superseded' },
  ]);
  assert.deepEqual(chatContext(history), [
    { role: 'user', content: 'question' },
    { role: 'assistant', content: 'answer' },
  ]);
});

test('a turn keeps the viewed parent and context when the host has a newer branch', async () => {
  const root = { id: 'root', parent_id: null, role: 'user', content: 'question' };
  const shown = { id: 'shown', parent_id: 'root', role: 'assistant', content: 'shown answer' };
  const newer = { ...shown, id: 'newer', content: 'unseen answer' };
  let serverHistory = [root, shown];
  const writes: unknown[] = [];
  const client = daemonClient(async (_url, init) => {
    if (init.method !== 'POST') return Response.json({ data: serverHistory });
    const message = JSON.parse(init.body!);
    writes.push(message);
    return Response.json({ ...message, id: 'follow-up' });
  }, credential);
  const viewed = chatBranch(await client.messages('chat'));
  serverHistory = [...serverHistory, newer];
  const { history } = await client.appendUserMessage('chat', viewed, 'follow-up');
  assert.deepEqual(writes, [{ parent_id: 'shown', role: 'user', content: 'follow-up' }]);
  assert.deepEqual(chatContext(history).map(({ content }) => content), ['question', 'shown answer', 'follow-up']);
});

test('conversation titles keep the full code point at the length limit', async () => {
  const prefix = 'a'.repeat(71);
  const client = daemonClient(async (_url, init) => Response.json({
    id: 'chat', title: JSON.parse(init.body!).title,
  }), credential);
  assert.equal((await client.createConversation(prefix + '😀 followed by more text')).title, prefix + '😀');
});

test('streams POST chat with split SSE frames and UTF-8 bytes', async () => {
  const bytes = new TextEncoder().encode(
    'event: load\r\ndata: {"phase":"start"}\r\n\r\ndata: {"choices":[{"delta":{"content":"hé"}}]}\n\n' +
    'data: {"choices":[{"delta":{"content":"llo"}}]}\n\ndata: [DONE]\n\n',
  );
  const body = new ReadableStream<Uint8Array>({
    start(controller) {
      for (const byte of bytes) controller.enqueue(Uint8Array.of(byte));
      controller.close();
    },
  });
  const tokens: string[] = [];
  const controller = new AbortController();
  const messages = [{ role: 'user', content: 'say hello' }];
  const client = daemonClient(async (url, init) => {
    assert.equal(url, origin + '/v1/chat/completions');
    assert.equal(init.method, 'POST');
    assert.equal(init.signal, controller.signal);
    assert.deepEqual(JSON.parse(init.body!), { model: 'small', messages, stream: true, brazier_memory: {} });
    return new Response(body);
  }, credential);
  assert.equal(await client.chat('small', messages, controller.signal, (token) => tokens.push(token)), 'héllo');
  assert.deepEqual(tokens, ['hé', 'llo']);
});

test('aborting releases a waiting response stream without yielding a finished answer', async () => {
  let cancelled = false;
  const stream = new ReadableStream<Uint8Array>({ cancel() { cancelled = true; } });
  const controller = new AbortController();
  const pending = consumeChatStream(stream, controller.signal, () => assert.fail('Unexpected token'));
  controller.abort();
  await assert.rejects(pending, { message: /Chat stopped/ });
  assert.ok(cancelled);
  assert.equal(stream.locked, false);
});

test('releases a completed native stream without cancelling its pending close', async () => {
  let cancelled = false;
  let source!: ReadableStreamDefaultController<Uint8Array>;
  const stream = new ReadableStream<Uint8Array>({
    start(controller) {
      source = controller;
      controller.enqueue(new TextEncoder().encode('data: [DONE]\n\n'));
    },
    cancel() { cancelled = true; },
  });
  await consumeChatStream(stream, new AbortController().signal, () => {});
  assert.equal(stream.locked, false);
  assert.equal(cancelled, false);
  source.close();
});

test('an SSE error is not silently treated as a completed answer', async () => {
  const stream = new Response('data: {"error":{"message":"runtime failed"}}\n\ndata: [DONE]\n\n').body!;
  await assert.rejects(consumeChatStream(stream, new AbortController().signal, () => {}),
    (error) => error instanceof DaemonError && error.message === 'runtime failed');
});

test('carries the daemon certificate pin from the invite into the stored credential', async () => {
  const certificateSha256 = 'b'.repeat(64);
  const invite = parsePairingInvite(encodePairingInvite({
    version: 1, origin, pairingId: 'invite', code: 'code', hostName: 'Host',
    expiresAt: until, scopes: ['inference'], certificateSha256,
  }));
  assert.equal(invite && 'certificateSha256' in invite ? invite.certificateSha256 : undefined, certificateSha256);
  assert.equal(parsePairingInvite(encodePairingInvite({
    version: 1, origin, pairingId: 'invite', code: 'code', hostName: 'Host',
    expiresAt: until, scopes: ['inference'], certificateSha256: 'not-a-hash',
  })), null);
  const pinned = { ...credential, certificateSha256 };
  assert.deepEqual(parseCredential(JSON.stringify(pinned)), pinned);
  assert.throws(() => parseCredential(JSON.stringify({ ...credential, certificateSha256: 'B'.repeat(64) })));
});

test('chat with tools asks the host to run them and reports each call and transcript step', async () => {
  const frames = [
    { choices: [{ delta: {} }], brazier: { load: { phase: 'loading', message: 'Loading small…' } } },
    { choices: [{ delta: {} }], brazier: { prefill: { total: 200, cached: 50, processed: 50 } } },
    { choices: [{ delta: { content: 'Let me look. ' } }] },
    { choices: [{ delta: { tool_calls: [{ index: 0, id: 'c1', function: { name: 'web_search', arguments: '' } }] }, finish_reason: null }] },
    { choices: [{ delta: { tool_calls: [{ index: 0, function: { arguments: '{"query":"x"}' } }] }, finish_reason: null }] },
    { brazier: { tool_call: { call_id: 'c1', name: 'web_search', arguments: '{"query":"x"}', output: 'hits', is_error: false } } },
    { brazier: { transcript_message: { role: 'assistant', content: '', tool_calls: [{ id: 'c1', function: { name: 'web_search', arguments: '{"query":"x"}' } }] } } },
    { brazier: { transcript_message: { role: 'tool', content: 'hits', tool_call_id: 'c1' } } },
    { choices: [{ delta: { content: 'done' } }] },
  ];
  const body = new Blob([frames.map((frame) => `data: ${JSON.stringify(frame)}\n\n`).join('') + 'data: [DONE]\n\n']).stream();
  const calls: string[] = [];
  const transcript: string[] = [];
  const statuses: string[] = [];
  const client = daemonClient(async (_url, init) => {
    const sent = JSON.parse(init.body!);
    assert.equal(sent.builtin_tools, true);
    assert.deepEqual(sent.builtin_tool_names, ['web_search']);
    assert.deepEqual(sent.brazier_memory, {});
    return new Response(body);
  }, credential);
  const answer = await client.chat('small', [{ role: 'user', content: 'search' }], new AbortController().signal, {
    onToken: () => undefined, onToolCall: (call) => calls.push(call.name), onTranscript: (message) => transcript.push(message.role),
    onStatus: (status) => statuses.push(status),
  }, ['web_search']);
  assert.equal(answer, 'done');
  assert.deepEqual(statuses, ['Loading small…', 'Reading the conversation… 50%', 'Calling web_search…']);
  assert.deepEqual(calls, ['web_search']);
  assert.deepEqual(transcript, ['assistant', 'tool']);
});

test('saved tool steps are sent back to the model and shown with their results', () => {
  const messages = [
    { id: 'u', parent_id: null, role: 'user', content: 'search' },
    { id: 'a', parent_id: 'u', role: 'assistant', content: '', tool_calls: [{ id: 'c1', function: { name: 'web_search', arguments: '{}' } }] },
    { id: 't', parent_id: 'a', role: 'tool', content: 'hits', tool_call_id: 'c1' },
    { id: 'b', parent_id: 't', role: 'assistant', content: 'done' },
  ];
  assert.deepEqual(chatContext(messages), [
    { role: 'user', content: 'search' },
    { role: 'assistant', content: '', tool_calls: messages[1].tool_calls },
    { role: 'tool', tool_call_id: 'c1', content: 'hits' },
    { role: 'assistant', content: 'done' },
  ]);
  assert.deepEqual(toolCallsOf(messages).get('a'), [
    { call_id: 'c1', name: 'web_search', arguments: '{}', output: 'hits', is_error: false },
  ]);
  // A saved result has no error flag of its own; a failed call is recognised by its text.
  const failed = [messages[1], { ...messages[2], content: 'Error: rate limited' }];
  assert.equal(toolCallsOf(failed).get('a')?.[0].is_error, true);
});

test('conversations are searched, renamed and deleted on the host', async () => {
  const calls: string[] = [];
  let missing = false;
  const client = daemonClient(async (url, init) => {
    calls.push(`${init?.method ?? 'GET'} ${url} ${init?.body ?? ''}`.trim());
    if (init?.method === 'DELETE') {
      return missing ? Response.json({ error: { message: 'conversation not found' } }, { status: 404 })
        : Response.json({ deleted: true });
    }
    if (init?.method === 'PATCH') return Response.json({ id: 'c 1', title: 'Trip plans', updated_at: '2026-03-10 09:00:00' });
    return Response.json({ data: [{ id: 'c 1', title: 'Old', updated_at: '2026-03-10 09:00:00' }] });
  }, { origin: 'http://host:1', instanceId: 'i', apiKey: 'key' });

  assert.equal((await client.conversations()).length, 1);
  await client.conversations('  lisbon & more ');
  assert.equal((await client.renameConversation('c 1', '  Trip\n plans ')).title, 'Trip plans');
  await assert.rejects(client.renameConversation('c 1', '  '), /Enter a title/);
  await client.deleteConversation('c 1');
  // Deleted elsewhere in the meantime: still done.
  missing = true;
  await client.deleteConversation('c 1');
  assert.deepEqual(calls, [
    'GET http://host:1/api/v1/conversations',
    'GET http://host:1/api/v1/conversations?q=lisbon%20%26%20more&include_matches=false',
    'PATCH http://host:1/api/v1/conversations/c%201 {"title":"Trip plans"}',
    'DELETE http://host:1/api/v1/conversations/c%201',
    'DELETE http://host:1/api/v1/conversations/c%201',
  ]);
});

test('a turn named for its conversation is saved by the host, which reports what it stored', async () => {
  const stored = [{ id: 'm2', parent_id: 'm1', role: 'assistant', content: 'Paris.' }];
  const seen: { url: string; headers: Headers }[] = [];
  const client = daemonClient(async (url, init) => {
    seen.push({ url, headers: new Headers(init.headers) });
    if (url.endsWith('/v1/chat/completions')) {
      return new Response('data: {"choices":[{"delta":{"content":"Paris."}}]}\n\n' +
        `data: ${JSON.stringify({ choices: [{ delta: {} }], brazier: { saved_messages: stored } })}\n\ndata: [DONE]\n\n`);
    }
    if (url.includes('/turn/cancel')) return Response.json({ cancelled: true });
    return Response.json({ active: url.endsWith('?wait=20') });
  }, credential);
  let saved: unknown;
  const answer = await client.chat('model', [], new AbortController().signal,
    { onToken: () => {}, onSaved: (messages) => { saved = messages; } }, [], { conversation: 'c 1', parent: 'm1' });
  assert.equal(answer, 'Paris.');
  assert.deepEqual(saved, stored);
  assert.equal(seen[0]!.headers.get('x-brazier-conversation'), 'c 1');
  assert.equal(seen[0]!.headers.get('x-brazier-parent-message'), 'm1');

  assert.equal(await client.turnActive('c 1'), false);
  assert.equal(await client.turnActive('c 1', 20), true);
  assert.equal(seen.at(-1)!.url, `${origin}/api/v1/conversations/c%201/turn?wait=20`);
  await client.cancelTurn('c 1');
  assert.equal(seen.at(-1)!.url, `${origin}/api/v1/conversations/c%201/turn/cancel`);
});

test('a host too old to save turns is treated as not running one', async () => {
  const client = daemonClient(async () => new Response('', { status: 404 }), credential);
  assert.equal(await client.turnActive('c1'), false);
  assert.equal(await client.turnState('c1'), 'unsupported');
});

test('reasoning is reported apart from the reply and read back from a saved message', async () => {
  const frames = [
    { choices: [{ delta: { reasoning_content: 'Two plus ' } }] },
    { choices: [{ delta: { reasoning_content: 'two.' } }] },
    { choices: [{ delta: { content: 'Four.' } }] },
  ].map((frame) => `data: ${JSON.stringify(frame)}\n\n`).join('') + 'data: [DONE]\n\n';
  const stream = new ReadableStream<Uint8Array>({
    start(controller) { controller.enqueue(new TextEncoder().encode(frames)); controller.close(); },
  });
  let reasoning = '';
  const answer = await consumeChatStream(stream, new AbortController().signal, {
    onToken: () => undefined, onReasoning: (text) => { reasoning += text; },
  });
  assert.equal(answer, 'Four.');
  assert.equal(reasoning, 'Two plus two.');
  const saved = { metadata: { reasoning_content: ' Two plus two. ' } };
  assert.equal(reasoningOf(saved), 'Two plus two.');
  assert.equal(reasoningOf({ metadata: null }), '');
  assert.equal(reasoningOf({ metadata: { reasoning_content: 4 } }), '');
});

test('a reply is regenerated from the user message it answered', () => {
  const message = (id: string, role: string, parent_id: string | null, content: unknown = id) => ({ id, role, parent_id, content });
  const branch = [message('u1', 'user', null), message('a1', 'assistant', 'u1'), message('u2', 'user', 'a1'),
    message('call', 'assistant', 'u2'), message('result', 'tool', 'call'), message('a2', 'assistant', 'result')];
  const point = regenerationPoint(branch)!;
  assert.equal(point.user.id, 'u2');
  assert.deepEqual(point.history.map(({ id }) => id), ['u1', 'a1', 'u2']);
  assert.equal(regenerationPoint(branch.slice(0, 3)), null, 'nothing answered the last message yet');
  const withNote = [...branch.slice(0, 5), message('note', 'user', 'result', [{ type: 'brazier_blob' }]), message('a2', 'assistant', 'note')];
  assert.equal(regenerationPoint(withNote)?.user.id, 'u2', 'media the host hands the model is not a user message');
  const stopped = [...branch.slice(0, 5), message('u3', 'user', 'again'), message('a3', 'assistant', 'sure')];
  assert.equal(regenerationPoint(stopped)?.user.id, 'u3', 'a prompt sent after a turn that ended on a tool result is the user’s');
  assert.equal(regenerationPoint([]), null);
  assert.equal(regenerationPoint([message('u', 'user', null, [{ type: 'image_url' }]), message('a', 'assistant', 'u')]), null);
});

test('a chat stream that goes quiet is given up as unreachable, and one that keeps talking is not', async () => {
  const encoder = new TextEncoder();
  let cancelled = false;
  const silent = new ReadableStream<Uint8Array>({
    start(controller) { controller.enqueue(encoder.encode('data: {"choices":[{"delta":{"content":"Hi"}}]}\n\n')); },
    cancel() { cancelled = true; },
  });
  const tokens: string[] = [];
  await assert.rejects(consumeChatStream(silent, new AbortController().signal, (token) => tokens.push(token), 20),
    (cause) => cause instanceof UnreachableError);
  assert.deepEqual(tokens, ['Hi']);
  assert.equal(cancelled, true);

  let sent = 0;
  const alive = new ReadableStream<Uint8Array>({
    async pull(controller) {
      await new Promise((resolve) => setTimeout(resolve, 10));
      controller.enqueue(encoder.encode((sent += 1) < 5 ? ': keep-alive\n\n' : 'data: [DONE]\n\n'));
    },
  });
  assert.equal(await consumeChatStream(alive, new AbortController().signal, () => {}, 30), '');
});

const sam = { id: 'u1', name: 'Sam', role: 'member', agent_allowed: false };

test('an invite says who the phone joins as and carries the host’s warnings', async () => {
  const fetch: Parameters<typeof previewInvite>[0] = async () => Response.json({
    pairing: { id: 'invite', client_name: 'Phone', scopes: ['inference', 'agent'], expires_at: until },
    daemon: { instance_id: 'known-host', display_name: 'Host' },
    user: { ...sam, agent_allowed: true },
    warnings: [{ code: 'agent_host_access', message: ' Agent runs as the host account. ' }, { code: 'empty' }],
  });
  const preview = await previewInvite(fetch, { origin, pairingId: 'invite', code: 'code' });
  assert.deepEqual(preview.user, { ...sam, agent_allowed: true });
  assert.deepEqual(preview.warnings, [{ code: 'agent_host_access', message: 'Agent runs as the host account.' }]);
});

test('a host before users names nobody, and the owner may always use the agent', () => {
  assert.equal(hostUser(undefined), undefined);
  assert.equal(hostUser({ id: 'u1', name: ' ' }), undefined);
  assert.deepEqual(hostUser({ id: 'admin', name: 'Owner', role: 'admin', agent_allowed: false }),
    { id: 'admin', name: 'Owner', role: 'admin', agent_allowed: true });
  assert.deepEqual(hostUser({ id: 'u1', name: 'Sam', role: 'other' }), sam);
});

test('a verified host says who this phone is on it', async () => {
  const client = daemonClient(async (url) => url === probeUrl ? Response.json({ instance_id: credential.instanceId })
    : Response.json({
      product: 'brazier', management_api: { major: 1 }, daemon: { instance_id: credential.instanceId, display_name: 'Host' },
      client: { scopes: ['inference'] }, user: sam,
    }), credential);
  assert.deepEqual(await client.verify(), { displayName: 'Host', scopes: ['inference'], user: sam });
});

test('memory settings are the caller’s own, with the shared setting for a host before users', async () => {
  const calls: string[] = [];
  let users = true;
  const setting = { enabled: false, recall_count: 6, recall_chars: 2400 };
  const client = daemonClient(async (url, init) => {
    calls.push(`${init.method ?? 'GET'} ${url.slice(origin.length)}`);
    if (url.endsWith('/memories/settings')) {
      if (!users) return Response.json({ error: { message: 'Method not allowed' } }, { status: 405 });
      return Response.json(init.body ? { ...setting, ...JSON.parse(init.body) } : setting);
    }
    return Response.json({ ...setting, enabled: true });
  }, credential);
  assert.equal((await client.memoryPreference()).enabled, false);
  assert.equal((await client.setMemoryEnabled(true)).enabled, true);
  assert.deepEqual(calls.splice(0), ['GET /api/v1/memories/settings', 'PUT /api/v1/memories/settings']);
  users = false;
  assert.equal((await client.memoryPreference()).enabled, true);
  assert.deepEqual(calls.splice(0), ['GET /api/v1/memories/settings', 'GET /api/v1/preferences/memory']);
  await assert.rejects(client.setMemoryEnabled(false), /older Brazier/);
});

test('a turn waiting behind another user is reported as queued, and a removed user as no longer authorized', async () => {
  const stream = (frames: object[]) =>
    new Blob([frames.map((frame) => `data: ${JSON.stringify(frame)}\n\n`).join('') + 'data: [DONE]\n\n']).stream();
  const queued = { choices: [{ delta: {} }], brazier: { load: { phase: 'queued', message: 'Waiting for another user…' } } };
  let frames: object[] = [queued, queued, { choices: [{ delta: {} }], brazier: { load: { phase: 'loading', message: 'Loading…' } } },
    { choices: [{ delta: { content: 'hi' } }] }];
  const client = daemonClient(async () => new Response(stream(frames)), credential);
  const statuses: [string, boolean | undefined][] = [];
  const events = { onToken: () => undefined, onStatus: (status: string, waiting?: boolean) => { statuses.push([status, waiting]); } };
  assert.equal(await client.chat('small', [{ role: 'user', content: 'hi' }], new AbortController().signal, events), 'hi');
  assert.deepEqual(statuses.map(([, waiting]) => waiting), [true, true, false]);
  frames = [queued, { error: { message: 'user does not exist' } }];
  await assert.rejects(client.chat('small', [{ role: 'user', content: 'hi' }], new AbortController().signal, events),
    { status: 401, message: /Pair again/ });
});

test('the queue says whether this user waits behind another, and a host before users has none', async () => {
  let status = 200;
  const client = daemonClient(async () => Response.json(status === 200
    ? { running: 0, queued: 1, busy_with_other_user: true, waiting_for_other_user: true, users_ahead: 1 }
    : { error: { message: 'Not found' } }, { status }), credential);
  assert.equal((await client.queue())?.waiting_for_other_user, true);
  status = 404;
  assert.equal(await client.queue(), null);
});

test('an invitation is created for the chosen user and cancelled by id', async () => {
  const calls: { path: string; method: string; body: unknown }[] = [];
  let answer: unknown = {
    pairing: { id: 'p-1', scopes: ['inference', 'agent'], expires_at: 2_000_000_000, user_id: 'u1' }, code: 'c-1',
    user: { id: 'u1', name: 'Sam', role: 'member', agent_allowed: true },
    warnings: [{ code: 'agent_host_access', message: 'Agent runs as the host account.' }, { code: 7 }],
  };
  const client = daemonClient(async (url, init) => {
    calls.push({ path: url.slice(origin.length), method: init.method ?? 'GET', body: init.body ? JSON.parse(init.body) : undefined });
    return init.method === 'DELETE' ? new Response(null, { status: 204 }) : Response.json(answer);
  }, credential);
  assert.deepEqual(await client.createPairing('u1', 'Sam’s phone', ['inference', 'agent']), {
    pairing: { id: 'p-1', scopes: ['inference', 'agent'], expires_at: 2_000_000_000 }, code: 'c-1',
    warnings: [{ code: 'agent_host_access', message: 'Agent runs as the host account.' }],
  });
  await client.cancelPairing('p-1');
  assert.deepEqual(calls, [
    { path: '/api/v1/auth/pairings', method: 'POST',
      body: { client_name: 'Sam’s phone', scopes: ['inference', 'agent'], ttl_seconds: 300, user_id: 'u1' } },
    { path: '/api/v1/auth/pairings/p-1', method: 'DELETE', body: undefined },
  ]);
  answer = { pairing: { id: 'p-2', scopes: ['root'], expires_at: 2_000_000_000 }, code: 'c-2' };
  await assert.rejects(client.createPairing('u1', 'Phone', ['inference']), /invalid invitation/);
});

const sha = 'a'.repeat(64);
const node = (id: string, role: string, parent: string | null, content: unknown = id, status?: string) =>
  ({ id, role, parent_id: parent, content, ...(status ? { status } : {}) });
// q1 has two replies; the second reply was followed up twice (an edit of the follow-up).
const tree = [
  node('q1', 'user', null), node('a1', 'assistant', 'q1'), node('a1b', 'assistant', 'q1'),
  node('q2', 'user', 'a1b'), node('a2', 'assistant', 'q2'), node('q2b', 'user', 'a1b'),
  node('call', 'assistant', 'q2b'), node('result', 'tool', 'call'), node('a2b', 'assistant', 'result'),
  node('replaced', 'assistant', 'q2b', 'partial', 'superseded'),
];

test('branches are listed in order and switching one shows it to its newest end', () => {
  assert.deepEqual(branchSiblings(tree, 'a1').map(({ id }) => id), ['a1', 'a1b']);
  assert.deepEqual(branchSiblings(tree, 'q2b').map(({ id }) => id), ['q2', 'q2b']);
  assert.deepEqual(branchSiblings(tree, 'call').map(({ id }) => id), ['call'], 'a superseded reply is not a branch');
  assert.deepEqual(branchSiblings([...tree, node('q0', 'user', null)], 'q1').map(({ id }) => id), ['q1', 'q0']);
  assert.deepEqual(branchSiblings(tree, 'gone'), []);
  assert.equal(latestBranchTip(tree, 'a1'), 'a1');
  assert.equal(latestBranchTip(tree, 'a1b'), 'a2b');
  assert.equal(latestBranchTip(tree, 'q2'), 'a2');
  assert.deepEqual(chatBranch(tree, 'a2').map(({ id }) => id), ['q1', 'a1b', 'q2', 'a2']);
  assert.deepEqual(chatBranch(tree).map(({ id }) => id), ['q1', 'a1b', 'q2b', 'call', 'result', 'a2b']);
});

test('indexed branch switches match the individual lookups, including hidden and root messages', () => {
  const messages = [...tree, node('intro', 'assistant', null), node('user', 'user', null),
    node('next', 'assistant', 'user'), node('queued', 'user', 'a1b', 'pending', 'queued')];
  const siblings = indexBranchSiblings(messages);
  for (const id of [...messages.map(message => message.id), 'missing']) {
    assert.deepEqual(siblings(id), branchSiblings(messages, id));
  }
  assert.equal(siblings('a1'), siblings('a1b'));
  assert.deepEqual(siblings('q1').map(({ id }) => id), ['q1', 'user']);
  assert.deepEqual(siblings('q2').map(({ id }) => id), ['q2', 'q2b']);
});

test('a reply the host saved unfinished is shown where it was stopped', () => {
  const stopped = [node('q', 'user', null), node('call', 'assistant', 'q'), node('result', 'tool', 'call'),
    node('partial', 'assistant', 'result', 'half an ans', 'cancelled')];
  assert.deepEqual(viewedBranch(stopped, 'q').map(({ id }) => id), ['q', 'call', 'result', 'partial']);
  assert.deepEqual(chatBranch([node('q', 'user', null), node('partial', 'assistant', 'q', 'half', 'failed')]).map(({ id }) => id),
    ['q', 'partial']);
});

test('reading a conversation again keeps the branch being viewed and adds what was written to it', () => {
  const later = [...tree, node('q3', 'user', 'a1'), node('a3', 'assistant', 'q3')];
  assert.deepEqual(viewedBranch(later, 'a2').map(({ id }) => id), ['q1', 'a1b', 'q2', 'a2']);
  assert.deepEqual(viewedBranch(later, 'a1').map(({ id }) => id), ['q1', 'a1', 'q3', 'a3']);
  assert.deepEqual(viewedBranch(later, 'deleted').map(({ id }) => id), ['q1', 'a1', 'q3', 'a3']);
  assert.deepEqual(viewedBranch(later).map(({ id }) => id), ['q1', 'a1', 'q3', 'a3']);
});

test('a branch is switched at each sent message and once per reply, tool rounds included', () => {
  const branch = chatBranch(tree);
  assert.deepEqual([...branchPoints(branch)], [['q1', 'q1'], ['a1b', 'a1b'], ['q2b', 'q2b'], ['a2b', 'call']]);
  const handed = [node('q', 'user', null), node('call', 'assistant', 'q'), node('result', 'tool', 'call'),
    node('note', 'user', 'result', [{ type: 'brazier_blob' }]), node('a', 'assistant', 'note')];
  assert.deepEqual([...branchPoints(handed)], [['q', 'q'], ['a', 'call']], 'media the host hands the model stays inside the reply');
  assert.deepEqual([...branchPoints([node('q', 'user', null)])], [['q', 'q']]);
});

test('attachments are saved as the desktop app saves them, sent to the host, and restored for an edit', () => {
  const file = { id: 'one', name: 'notes.pdf', type: 'application/pdf', sha256: sha };
  assert.equal(userContent('plain'), 'plain');
  const part = { type: 'brazier_blob', brazier_blob: { sha256: sha, mime_type: 'application/pdf', name: 'notes.pdf' } };
  assert.deepEqual(userContent('read this', [file]), [{ type: 'text', text: 'read this' }, part]);
  assert.deepEqual(userContent('', [file]), [part]);
  assert.deepEqual(attachmentsOf(userContent('read this', [file])).map(({ id: _, ...rest }) => rest),
    [{ name: 'notes.pdf', type: 'application/pdf', sha256: sha }]);
  assert.equal(attachmentsOf([{ type: 'brazier_blob', brazier_blob: { sha256: sha, mime_type: 'image/png' } }])[0].name, 'image');
  assert.deepEqual(attachmentsOf('text'), []);
  const sent = node('q', 'user', null, userContent('read this', [file]));
  assert.deepEqual(chatContext([sent, node('a', 'assistant', 'q', 'done'), node('q2', 'user', 'a', [part])]), [
    { role: 'user', content: 'read this', parts: [{ type: 'text', text: 'read this' }, part] },
    { role: 'assistant', content: 'done' },
    { role: 'user', content: '', parts: [part] },
  ]);
  assert.equal(regenerationPoint([sent, node('a', 'assistant', 'q', 'done')])?.user.id, 'q', 'a reply to a message with files can be written again');
});

test('a host is sent attachments as message content, and uploads name the file', async () => {
  const bodies: Record<string, unknown> = {};
  const deleted: string[] = [];
  const client = daemonClient(async (url, init) => {
    const path = url.slice(origin.length);
    if (init.body) bodies[path] = JSON.parse(init.body);
    if (path === '/api/v1/blobs') return Response.json({ sha256: sha, mime_type: 'image/jpeg', created: true }, { status: 201 });
    if (init.method === 'DELETE') { deleted.push(path); return Response.json({ error: { message: 'gone' } }, { status: deleted.length > 1 ? 405 : 200 }); }
    if (path === '/api/v1/capabilities') return Response.json({ features: { video_preprocess: true, audio_interfaces: { batch_asr: { available: false } } } });
    return new Response('data: [DONE]\n\n');
  }, credential);
  const stored = await client.uploadAttachment({ base64: 'AAAA', mimeType: 'image/jpeg', name: 'IMG_1.jpg' });
  assert.deepEqual(bodies['/api/v1/blobs'], { mime_type: 'image/jpeg', data_base64: 'AAAA', filename: 'IMG_1.jpg' });
  assert.deepEqual({ ...stored, id: '' }, { id: '', name: 'IMG_1.jpg', type: 'image/jpeg', sha256: sha, created: true });
  await client.deleteAttachment(sha);
  await client.deleteAttachment(sha);
  assert.deepEqual(deleted, [`/api/v1/blobs/${sha}`, `/api/v1/blobs/${sha}`], 'a host too old to delete uploads is not an error');
  const parts = userContent('what is this?', [stored]);
  await client.chat('m', chatContext([node('q', 'user', null, parts)]), new AbortController().signal, () => undefined);
  assert.deepEqual((bodies['/v1/chat/completions'] as { messages: unknown }).messages, [{ role: 'user', content: parts }]);
  const vision = { id: 'v', capabilities: { output_modalities: ['text'], input_modalities: ['text', 'image'] } };
  assert.deepEqual(await client.attachmentSupport(vision), { image: true, audio: false, video: true });
  assert.deepEqual(await client.attachmentSupport({ id: 't', capabilities: { output_modalities: ['text'], audio_input: 'native' } }),
    { image: false, audio: true, video: false });
});

test('Zots API methods hit the automations endpoints, stream SSE events, and build turn watches', async () => {
  const calls: Array<[string, string, unknown]> = [];
  const pin = 'a'.repeat(64);
  const pinnedCred = { ...credential, certificateSha256: pin };
  const client = daemonClient(async (url, init) => {
    const path = url.slice(origin.length);
    const body = init.body ? JSON.parse(init.body) : undefined;
    calls.push([init.method ?? 'GET', path, body]);
    if (path === '/api/v1/automations/overview') {
      return Response.json({
        host_name: 'Host', host_instance_id: 'known-host', daemon_version: '0.1.0',
        settings: { persistent_agent_enabled: true, notify_webhook_url: 'https://ntfy.sh/test' },
        agents: [{ id: 'zot-1', name: 'Zot', is_primary: true, status: 'active' }],
        goals: [], activity: [], usage_today: { runs_today: 0, tokens_today: 0, active_runs: 0 },
        unread_counts: { 'zot-1': 2 },
      });
    }
    if (path.startsWith('/api/v1/automations/agents/zot-1/messages?limit=')) {
      return Response.json({ data: [{ id: 'm1', agent_id: 'zot-1', role: 'assistant', kind: 'proactive', content: 'Hi', tool_events: [], created_at_ms: 1000, created_at: '2026-12-10' }] });
    }
    if (path === '/api/v1/automations/agents/zot-1/messages/read') {
      return Response.json({ marked_read: 2 });
    }
    if (path === '/api/v1/automations/agents/zot-1/messages/read?through=last%2Fseen') {
      return Response.json({ marked_read: 1, remaining_unread: 1 });
    }
    if (path === '/api/v1/automations/agents/zot-1/messages/stream') {
      const encoder = new TextEncoder();
      const stream = new ReadableStream<Uint8Array>({
        start(controller) {
          controller.enqueue(encoder.encode(
            'data: {"type":"user_message","message":{"id":"u1","agent_id":"zot-1","role":"user","kind":"chat","content":"Ping","tool_events":[],"created_at_ms":1001,"created_at":"2026-12-10"}}\n\n'
            + 'data: {"type":"tool","event":{"name":"check","summary":"Checked status","ok":true}}\n\n'
            + 'data: {"type":"delta","content":"Pong"}\n\n'
            + 'data: {"type":"assistant_message","message":{"id":"a1","agent_id":"zot-1","role":"assistant","kind":"chat","content":"Pong","tool_events":[],"created_at_ms":1002,"created_at":"2026-12-10"}}\n\n'
            + 'data: {"type":"done"}\n\n',
          ));
          controller.close();
        },
      });
      return new Response(stream);
    }
    if (path === '/api/v1/automations/agents/zot-1/turn?wait=20') {
      return Response.json({ active: true });
    }
    if (path === '/api/v1/automations/agents/old-zot/turn') {
      return Response.json({ error: { message: 'Not found' } }, { status: 404 });
    }
    if (path === '/api/v1/automations/goals/g-1/steer') return Response.json({ id: 'g-1', status: 'active' });
    if (path === '/api/v1/automations/goals/g-1/run') return Response.json({ id: 'act-1', status: 'running' });
    if (path === '/api/v1/automations/goals/g-1') return Response.json({ id: 'g-1', status: 'paused' });
    if (path === '/api/v1/automations/settings') return Response.json({ persistent_agent_enabled: true, notify_webhook_url: 'https://ntfy.sh/new' });
    return Response.json({});
  }, pinnedCred);

  const overview = await client.automationsOverview();
  assert.equal(overview.settings.persistent_agent_enabled, true);
  assert.equal(overview.unread_counts?.['zot-1'], 2);

  const msgs = await client.zotMessages('zot-1', 50);
  assert.equal(msgs.length, 1);
  const older = await client.zotMessagePage('zot-1', 50, 100);
  assert.deepEqual(older.data, msgs);
  assert.deepEqual(await client.markZotMessagesRead('zot-1'), { marked_read: 2 });
  assert.deepEqual(await client.markZotMessagesRead('zot-1', 'last/seen'), { marked_read: 1, remaining_unread: 1 });

  const events: string[] = [];
  await client.streamZotMessage('zot-1', 'Ping', (ev) => events.push(ev.type));
  assert.deepEqual(events, ['user_message', 'tool', 'delta', 'assistant_message', 'done']);

  assert.deepEqual(client.zotTurnWatch('zot-1'), {
    url: `${origin}/api/v1/automations/agents/zot-1/turn?wait=3600`,
    headers: { Authorization: `Bearer ${credential.apiKey}` },
    pin,
  });
  assert.equal(await client.zotTurnActive('zot-1', 20), true);
  assert.equal(await client.zotTurnActive('old-zot'), false);

  await client.steerGoal('g-1', 'Focus on top 3');
  await client.runGoal('g-1');
  await client.updateGoal('g-1', { status: 'paused' });
  await client.updateAutomationSettings({ notify_webhook_url: 'https://ntfy.sh/new' });

  assert.deepEqual(calls.map(([method, path]) => [method, path]), [
    ['GET', '/api/v1/automations/overview'],
    ['GET', '/api/v1/automations/agents/zot-1/messages?limit=50'],
    ['GET', '/api/v1/automations/agents/zot-1/messages?limit=50&offset=100'],
    ['POST', '/api/v1/automations/agents/zot-1/messages/read'],
    ['POST', '/api/v1/automations/agents/zot-1/messages/read?through=last%2Fseen'],
    ['POST', '/api/v1/automations/agents/zot-1/messages/stream'],
    ['GET', '/api/v1/automations/agents/zot-1/turn?wait=20'],
    ['GET', '/api/v1/automations/agents/old-zot/turn'],
    ['POST', '/api/v1/automations/goals/g-1/steer'],
    ['POST', '/api/v1/automations/goals/g-1/run'],
    ['PATCH', '/api/v1/automations/goals/g-1'],
    ['PUT', '/api/v1/automations/settings'],
  ]);
  assert.deepEqual(calls.at(-4)?.[2], { note: 'Focus on top 3' });
  assert.deepEqual(calls.at(-2)?.[2], { status: 'paused' });
  assert.deepEqual(calls.at(-1)?.[2], { notify_webhook_url: 'https://ntfy.sh/new' });
});

test('remote model and in-progress chat are recovered from the host', async () => {
  const preview = { text: 'partial', reasoning: 'thinking', calls: [
    { name: 'read', arguments: '{}', call_id: 'a', output: 'result', is_error: false },
  ] };
  const client = daemonClient(async url => {
    if (url.endsWith('/api/v1/models/loaded')) return Response.json({ model_id: 'm' });
    assert.equal(url, origin + '/api/v1/conversations/c%201/turn?preview=true');
    return Response.json({ active: true, preview });
  }, credential);
  assert.equal(await client.loadedModel(), 'm');
  assert.deepEqual(await client.turnProgress('c 1'), { active: true, preview });
});

test('reasoning stays expandable once per user turn across many tool rounds', () => {
  const steps = Array.from({ length: 100 }, (_, i) => [
    { key: String(i), role: 'assistant', reasoning: 'step ' + i },
    { key: 't' + i, role: 'tool', reasoning: '' },
  ]).flat();
  const groups = turnReasoning([...steps, { key: 'u', role: 'user', reasoning: '' },
    { key: 'answer', role: 'assistant', reasoning: 'next' }], row => row);
  assert.deepEqual([...groups.keys()], ['0', 'answer']);
  assert.equal(groups.get('0'), steps.filter(row => row.reasoning).map(row => row.reasoning).join('\n\n'));
  assert.equal(groups.get('answer'), 'next');
});

test('only an explicit model refresh asks the host to rescan', async () => {
  const urls: string[] = [];
  const client = daemonClient(async (url) => {
    urls.push(url);
    return Response.json({ data: [{ id: 'remote:desk/demo' }, { id: 'whisper:base', operations: ['transcribe'] }] });
  }, { origin: 'http://host:1', instanceId: 'i', apiKey: 'key' });
  await client.models();
  assert.deepEqual((await client.models(true)).map(({ id }) => id), ['remote:desk/demo']);
  assert.deepEqual(urls, ['http://host:1/v1/models', 'http://host:1/v1/models?refresh=true']);
});

test('a Zot stream needs a saved reply from the requested Zot, even on a clean close', async () => {
  const events: string[] = [];
  const read = (frames: unknown[]) => consumeZotStream(
    new Response(frames.map(frame => 'data: ' + JSON.stringify(frame) + '\n\n').join('')).body!,
    new AbortController().signal, event => events.push(event.type), undefined, 'selected',
  );
  const reply = { type: 'assistant_message', message: { id: 'saved', agent_id: 'selected' } };
  await assert.rejects(read([]), /before the reply was confirmed/);
  await assert.rejects(read([{ type: 'delta', content: 'partial' }]), /before the reply was confirmed/);
  await assert.rejects(read([
    { ...reply, message: { id: 'other', agent_id: 'other' } }, { type: 'done' },
  ]), /before the reply was confirmed/);
  assert.deepEqual(events, ['delta', 'done']);
  await read([reply]);
  assert.equal(events.at(-1), 'assistant_message');
  await assert.rejects(read([{ type: 'error', message: 'Quota exhausted' }]), /Quota exhausted/);
});
