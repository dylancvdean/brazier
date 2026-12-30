import assert from 'node:assert/strict';
import test from 'node:test';
import {
  createBackgroundWait,
  notificationDestination,
  parseNotificationTarget,
  resolveAuthorization,
  type NotificationTarget,
  type WaitNativeModule,
} from './backgroundWaitCore.ts';

function mockNative(prepare = async () => true) {
  const calls: Array<{ op: string; args: unknown[] }> = [];
  let pendingTap: { screen?: unknown; targetId?: unknown } | null = null;
  let tapListener: ((raw: unknown) => void) | null = null;
  const mod: WaitNativeModule = {
    async prepare() {
      calls.push({ op: 'prepare', args: [] });
      return prepare();
    },
    async wait(jobId, url, authorization, title, body, screen, targetId, pin) {
      calls.push({ op: 'wait', args: [jobId, url, authorization, title, body, screen, targetId, pin] });
    },
    async cancel(jobId) {
      calls.push({ op: 'cancel', args: [jobId] });
    },
    async cancelAll() {
      calls.push({ op: 'cancelAll', args: [] });
    },
    async consumePendingNotificationTap() {
      const tap = pendingTap;
      pendingTap = null;
      return tap;
    },
  };
  const controller = createBackgroundWait(() => mod, (listener) => {
    tapListener = listener;
    return () => { tapListener = null; };
  });
  return {
    calls,
    controller,
    setPendingTap: (tap: { screen?: unknown; targetId?: unknown } | null) => { pendingTap = tap; },
    emitTap: (raw: unknown) => tapListener?.(raw),
  };
}

test('registers multi-job keyed watches with deep-link targets and cancels individually or all', () => {
  const { calls, controller } = mockNative();
  controller.allowCompletionNotice();
  controller.noticeWhenDone(
    'chat:c-1',
    { url: 'https://host.local/api/v1/conversations/c-1/turn?wait=3600', apiKey: 'k1', pin: 'abc' },
    'Reply ready',
    'My chat',
    { screen: 'chat', targetId: 'c-1' },
  );
  controller.noticeWhenDone(
    'zot:z-1',
    { url: 'https://host.local/api/v1/automations/agents/z-1/turn?wait=3600', headers: { Authorization: 'Bearer k2' }, pin: 'def' },
    'Zot replied',
    'Tap to view',
    { screen: 'zots', targetId: 'z-1' },
  );
  controller.cancelCompletionNotice('chat:c-1');
  controller.cancelCompletionNotice();
  controller.cancelAllCompletionNotices();

  assert.deepEqual(calls, [
    { op: 'prepare', args: [] },
    {
      op: 'wait',
      args: ['chat:c-1', 'https://host.local/api/v1/conversations/c-1/turn?wait=3600', 'Bearer k1', 'Reply ready', 'My chat', 'chat', 'c-1', 'abc'],
    },
    {
      op: 'wait',
      args: ['zot:z-1', 'https://host.local/api/v1/automations/agents/z-1/turn?wait=3600', 'Bearer k2', 'Zot replied', 'Tap to view', 'zots', 'z-1', 'def'],
    },
    { op: 'cancel', args: ['chat:c-1'] },
    { op: 'cancelAll', args: [] },
    { op: 'cancelAll', args: [] },
  ]);
});

test('respects completionNotificationsEnabled toggle when scheduling notices', () => {
  const { calls, controller } = mockNative();
  assert.equal(controller.isCompletionNotificationsEnabled(), true);
  controller.setCompletionNotificationsEnabled(false);
  assert.equal(controller.isCompletionNotificationsEnabled(), false);

  controller.allowCompletionNotice();
  controller.noticeWhenDone('generate:active', { url: 'https://host/active', apiKey: 'k' }, 'Done', 'Ready');
  assert.equal(calls.length, 0);

  controller.setCompletionNotificationsEnabled(true);
  controller.noticeWhenDone('generate:active', { url: 'https://host/active', apiKey: 'k' }, 'Done', 'Ready', { screen: 'generate' });
  assert.equal(calls.length, 1);
  assert.equal(calls[0]?.op, 'wait');
});

test('a second host job cannot interrupt the task with another permission request', () => {
  const { calls, controller } = mockNative();
  controller.allowCompletionNotice();
  controller.allowCompletionNotice();
  controller.setCompletionNotificationsEnabled(true);
  controller.allowCompletionNotice();
  assert.deepEqual(calls.map(c => c.op), ['prepare']);
  controller.setCompletionNotificationsEnabled(false);
  controller.setCompletionNotificationsEnabled(true);
  controller.allowCompletionNotice();
  assert.deepEqual(calls.map(c => c.op), ['prepare', 'prepare']);
});

test('a denied notification stops watches and stays off until the user re-enables alerts', async () => {
  let saved = true;
  let granted = false;
  const { calls, controller } = mockNative(async () => granted);
  controller.setCompletionNotificationsEnabled(true, () => { saved = false; });
  assert.equal(await controller.allowCompletionNotice(), false);
  assert.equal(saved, false);
  assert.equal(controller.isCompletionNotificationsEnabled(), false);
  controller.noticeWhenDone('agent:1', { url: 'https://host/agent' }, 'Done', 'Task');
  await controller.allowCompletionNotice();
  assert.deepEqual(calls.map(c => c.op), ['prepare', 'cancelAll']);
  granted = true;
  controller.setCompletionNotificationsEnabled(true);
  assert.equal(await controller.allowCompletionNotice(), true);
  controller.noticeWhenDone('agent:2', { url: 'https://host/agent' }, 'Done', 'Task');
  assert.deepEqual(calls.map(c => c.op), ['prepare', 'cancelAll', 'prepare', 'wait']);
});

test('late permission decisions and missing foreground activities do not persist a denial', async () => {
  let attempt = 0;
  const { controller } = mockNative(async () => {
    attempt++;
    if (attempt === 2) throw new Error('background');
    return attempt > 2;
  });
  const reject = () => assert.fail('unexpected denial');
  controller.setCompletionNotificationsEnabled(true, reject);
  const old = controller.allowCompletionNotice();
  controller.setCompletionNotificationsEnabled(false);
  controller.setCompletionNotificationsEnabled(true, reject);
  assert.equal(await old, undefined);
  assert.equal(await controller.allowCompletionNotice(), undefined);
  assert.equal(await controller.allowCompletionNotice(), true);
  assert.equal(controller.isCompletionNotificationsEnabled(), true);
});

test('consumes pending notification taps and delivers live tap events safely', async () => {
  const { controller, setPendingTap, emitTap } = mockNative();
  setPendingTap({ screen: 'zots', targetId: 'zot-42' });
  assert.deepEqual(await controller.consumePendingNotificationTap(), { screen: 'zots', targetId: 'zot-42' });
  assert.equal(await controller.consumePendingNotificationTap(), null);

  setPendingTap({ screen: 'unknown', targetId: 'x' });
  assert.equal(await controller.consumePendingNotificationTap(), null);

  const received: NotificationTarget[] = [];
  const unsubscribe = controller.onNotificationTap((target) => received.push(target));
  emitTap({ screen: 'chat', targetId: 'conv-7' });
  emitTap({ screen: 'generate' });
  emitTap({ screen: 'invalid' });
  unsubscribe();
  emitTap({ screen: 'chat', targetId: 'conv-8' });

  assert.deepEqual(received, [
    { screen: 'chat', targetId: 'conv-7' },
    { screen: 'generate' },
  ]);
});

test('gracefully no-ops when native module is absent and normalizes headers and targets', async () => {
  const absent = createBackgroundWait(() => undefined, () => () => undefined);
  absent.allowCompletionNotice();
  absent.noticeWhenDone('chat:1', { url: 'https://host/turn', apiKey: 'k' }, 'Title', 'Body');
  absent.cancelCompletionNotice('chat:1');
  absent.cancelAllCompletionNotices();
  assert.equal(await absent.consumePendingNotificationTap(), null);
  const unsub = absent.onNotificationTap(() => assert.fail('should not fire'));
  unsub();

  assert.equal(resolveAuthorization({ url: 'https://host', headers: { authorization: 'Bearer abc' } }), 'Bearer abc');
  assert.equal(resolveAuthorization({ url: 'https://host', apiKey: 'xyz' }), 'Bearer xyz');
  assert.equal(parseNotificationTarget(null), null);
  assert.deepEqual(parseNotificationTarget({ screen: 'generate', targetId: '  ' }), { screen: 'generate' });
});


test('cold and warm completion taps retain their host, user and opaque item IDs', async () => {
  const { calls, controller, emitTap, setPendingTap } = mockNative();
  const target = { screen: 'chat', account: 'office:member', targetId: 'brazier:1:abc/Δ' } as const;
  controller.noticeWhenDone('chat:1', { url: 'https://host.local/task', apiKey: 'private-key' }, 'Finished', 'Chat', target);
  const [, , , , , screen, targetId] = calls[0].args;
  assert.equal(typeof targetId, 'string');
  assert.ok(!String(targetId).includes('private-key'));
  assert.ok(!String(targetId).includes('host.local'));
  setPendingTap({ screen, targetId });
  assert.deepEqual(await controller.consumePendingNotificationTap(), target);
  const taps: NotificationTarget[] = [];
  const unsubscribe = controller.onNotificationTap(value => taps.push(value));
  emitTap({ screen, targetId });
  unsubscribe();
  assert.deepEqual(taps, [target]);
  for (const value of ['broken', '[]', '["", "x"]', '["a", {}]']) {
    assert.equal(parseNotificationTarget({ screen, targetId: 'brazier:1:' + value }), null);
  }
});

test('a notification can only open on its own account and ambiguous legacy taps do not send an ID', () => {
  const office = { id: 'office', name: 'Office', user: { id: 'member', name: 'Alex', role: 'member' as const } };
  const home = { id: 'home', name: 'Home' };
  const hosts = [home, office];
  const target = { screen: 'agent', targetId: 'task-id', account: 'office:member' } as const;
  assert.equal(notificationDestination(target, 'office:member', hosts), 'here');
  assert.equal(notificationDestination(target, 'home', hosts), office);
  assert.equal(notificationDestination(target, '@device', hosts), office);
  assert.equal(notificationDestination(target, 'home', [home]), 'unpaired');
  assert.equal(notificationDestination({ ...target, account: 'office:else' }, 'office:member', hosts), 'unpaired');
  const legacy = { screen: 'zots', targetId: 'zot' } as const;
  assert.equal(notificationDestination(legacy, 'home', hosts), 'unknown');
  assert.equal(notificationDestination(legacy, '@device', [home]), 'unknown');
  assert.equal(notificationDestination(legacy, 'home', [home]), 'here');
});
