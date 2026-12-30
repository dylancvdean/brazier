import assert from 'node:assert/strict';
import { test } from 'node:test';
import { addressAction, checkFrame, deviceFromBoot, deviceLabel, followScreen, gestureAction, linkedScreen, screenLink, screenPoint, screenTarget, stoppedAvds, supportedScreens } from './computer.ts';
import { argsPreview, defaultTools, editTools, selectableTools, type AgentCapabilities, type AgentTool } from './state.ts';

const tool = (name: string, flags?: Partial<AgentTool>): AgentTool =>
  ({ name, label: name, description: '', risk: 'read', needs_workspace: true, ...flags });
const catalog = [tool('read', { light_tool: true }), tool('mcp/demo/lookup'), tool('git_status'),
  tool('git_blame', { power_tool: true }), tool('computer_use', { power_tool: true, opt_in: true }),
  tool('list_agents'), tool('unknown_opt_in', { opt_in: true })];
const caps = { power_tools: ['git_blame', 'computer_use'], can_use_computer: true, sandbox_trusted: true } as AgentCapabilities;

test('the host platform decides which screens a phone can open', () => {
  assert.deepEqual(supportedScreens(['android', 'browser', 'isolated']), ['browser', 'android']);
  assert.deepEqual(supportedScreens(['android']), ['android']);
  assert.deepEqual(supportedScreens(['browser', 'android', 'ios_simulator']), supportedScreens());
});

test('connected emulators keep their AVD identity and lose the duplicate boot action', () => {
  const device = { serial: 'emulator-5556', state: 'device', online: true, model: 'sdk_gphone', is_emulator: true };
  const android = { available: true, avds: ['Pixel', 'Tablet'], devices: [device] };
  assert.deepEqual(stoppedAvds(android), android.avds);
  assert.deepEqual(stoppedAvds({ ...android, devices: [{ ...device, avd_name: 'Pixel' }] }), ['Tablet']);
  assert.throws(() => deviceFromBoot({ target: 'android', device: { serial: ' ' } }, 'android'), /booted device/);
});

test('Light and Heavy inherit actual host defaults, including per-user access and opt-in rules', () => {
  const light = ['read', 'mcp/demo/lookup'];
  const heavy = [...light, 'git_status', 'git_blame'];
  assert.deepEqual(defaultTools(catalog, 'light', caps, 'ask'), light);
  assert.deepEqual(defaultTools(catalog, 'heavy', caps, 'ask'), [...heavy, 'computer_use']);
  assert.deepEqual(defaultTools(catalog, 'heavy', caps, 'sandbox-only'), heavy);
  assert.deepEqual(defaultTools(catalog, 'heavy', { ...caps, sandbox_trusted: false }, 'ask'), heavy);
  assert.deepEqual(defaultTools(catalog, 'heavy', { ...caps, can_use_computer: false }, 'ask'), heavy);
  assert.deepEqual(selectableTools(catalog, null, 'light', caps).map(t => t.name), [...light, 'computer_use']);
  assert.deepEqual(selectableTools(catalog, null, 'light', null).map(t => t.name), light);
});

test('tool changes keep desktop-only grants and never silently opt into Computer Use', () => {
  const offered = selectableTools(catalog, null, 'light', caps);
  const selections = ['legacy', 'read', 'computer_use'];
  assert.deepEqual(editTools(selections, offered, { toggle: 'read' }), ['legacy', 'computer_use']);
  assert.deepEqual(editTools(selections, offered, 'none'), ['legacy']);
  assert.deepEqual(editTools([], offered, 'all'), ['read', 'mcp/demo/lookup']);
  assert.deepEqual(editTools([], offered, { toggle: 'computer_use' }), ['computer_use']);
  const hidden = selectableTools(catalog, selections, 'light', { ...caps, can_use_computer: false });
  assert.deepEqual(editTools(selections, hidden, 'none'), ['legacy', 'computer_use']);
  assert.equal(argsPreview('computer_use', { target: 'android', action: 'type', device_id: 'adb', text: 'private' }),
    'type · android · adb');
});

test('screen taps and swipes account for bars, rotation, invalid sizes and edge pixels', () => {
  const box = { width: 400, height: 400 };
  const portrait = { width: 1080, height: 2160 };
  const rotated = { width: 2160, height: 1080 };
  assert.deepEqual(screenPoint(200, 200, box, portrait), { x: 500, y: 500 });
  assert.deepEqual(screenPoint(300, 400, box, portrait), { x: 1000, y: 1000 });
  assert.deepEqual(screenPoint(0, 100, box, rotated), { x: 0, y: 0 });
  assert.equal(screenPoint(0, 100, box, portrait), null);
  assert.equal(screenPoint(100, 2, box, rotated), null);
  assert.equal(screenPoint(100, 2, { width: 0, height: 1 }, rotated), null);
  assert.equal(screenPoint(NaN, 2, box, portrait), null);
  const tap = { x: 200, y: 200 };
  assert.deepEqual(gestureAction(tap, { x: 202, y: 201 }, box, portrait), { type: 'left_click', x: 500, y: 500 });
  assert.deepEqual(gestureAction(tap, { x: 300, y: 100 }, box, portrait),
    { type: 'left_click_drag', start_x: 500, start_y: 500, end_x: 1000, end_y: 250 });
  assert.equal(gestureAction(tap, { x: 0, y: 0 }, box, portrait), null);
});

test('a transcript shortcut watches only one matching screen and ignores power actions', () => {
  const one = { id: 'one', target: 'android' as const, device_id: 'emulator-5554', viewport: { width: 320, height: 560 } };
  const two = { ...one, id: 'two', device_id: 'emulator-5556' };
  const browser = { ...one, id: 'web', target: 'browser' as const, device_id: undefined };
  const list = [browser, one, two];
  assert.equal(linkedScreen(list, screenLink({ action: 'screenshot', target: 'android', device_id: two.device_id })!), two);
  assert.equal(linkedScreen(list, screenLink({ action: 'type', target: 'browser' })!), browser);
  assert.equal(linkedScreen([one], screenLink({ action: 'screenshot' })!), one);
  assert.equal(linkedScreen(list, { target: 'android' }), undefined);
  assert.equal(linkedScreen(list, { target: 'android', device: 'gone' }), undefined);
  assert.equal(linkedScreen(list, { target: 'browser', device: one.device_id }), undefined);
  assert.equal(screenLink({ action: 'screenshot', target: 'isolated' }), null);
  for (const action of ['list_devices', 'boot_device', 'shutdown_device']) {
    assert.equal(screenLink({ action, target: 'android' }), null);
  }
});

test('screen labels include the device ID once even on hosts with identical models', () => {
  const session = { id: 'screen', viewport: { width: 100, height: 100 } };
  assert.equal(deviceLabel({ ...session, target: 'ios_simulator', device_name: 'Phone', device_id: '12345678-9999' }),
    'Phone · 12345678');
  assert.equal(deviceLabel({ ...session, target: 'android', device_name: 'Pixel (emulator-5554)', device_id: 'emulator-5554' }),
    'Pixel (emulator-5554)');
  assert.equal(deviceLabel({ ...session, target: 'browser', url: 'about:blank' }), 'New tab');
});

test('the viewer only drives supported screens and checks that launch and boot addresses match', () => {
  assert.equal(screenTarget('desktop'), false);
  assert.equal(screenTarget('__proto__'), false);
  assert.equal(screenTarget('android'), true);
  assert.deepEqual(addressAction('browser', 'example.org'), { type: 'visit_url', url: 'https://example.org' });
  assert.deepEqual(addressAction('android', 'http://10.0.2.2:8080'), { type: 'visit_url', url: 'http://10.0.2.2:8080' });
  assert.deepEqual(addressAction('ios_simulator', ' com.example.Test '), { type: 'launch_app', command: 'com.example.Test' });
  assert.equal(addressAction('android', 'not a package'), null);
  assert.equal(addressAction('browser', 'file:///tmp/test'), null);
  assert.equal(deviceFromBoot({ target: 'android', device: { serial: 'emulator-5580' } }, 'android'), 'emulator-5580');
  assert.throws(() => deviceFromBoot({ target: 'android', device: { serial: 'x' } }, 'ios_simulator'));
  assert.throws(() => deviceFromBoot({ target: 'ios_simulator', device: {} }, 'ios_simulator'));
  assert.throws(() => checkFrame({ status: 'refused', message: 'off' }), /off/);
  assert.throws(() => checkFrame({ status: 'needs_approval', needs_approval: true }), /approval/);
});

test('cancelling preview discards a late frame without starting another request', async () => {
  const read = new AbortController();
  let calls = 0;
  const run = followScreen(async () => {
    calls++;
    return { status: 'ok', screenshot_base64: 'frame' };
  }, read.signal, () => assert.fail('stale frame'));
  read.abort();
  await run;
  assert.equal(calls, 1);
  await assert.rejects(followScreen(async () => ({ status: 'ok' }), new AbortController().signal, () => {}),
    /empty screen/);
});

test('conditional previews display only changed screens and reject a mismatched reference', async () => {
  const read = new AbortController();
  const requests: string[] = [], displayed: string[] = [];
  await followScreen(async (_signal, since) => {
    requests.push(since);
    if (requests.length === 1) return { status: 'ok', frame_id: 'a', screenshot_base64: 'portrait' };
    if (requests.length === 2) return { status: 'ok', frame_id: 'a', unchanged: true };
    return { status: 'ok', frame_id: 'b', screenshot_base64: 'rotated' };
  }, read.signal, frame => {
    displayed.push(frame.screenshot_base64!);
    if (displayed.length === 2) read.abort();
  });
  assert.deepEqual(requests, ['', 'a', 'a']);
  assert.deepEqual(displayed, ['portrait', 'rotated']);
  await assert.rejects(followScreen(async () => ({ status: 'ok', frame_id: 'stale', unchanged: true }),
    new AbortController().signal, () => assert.fail('stale frame')), /reconnect/);
});

test('invalid frames and unsafe addresses never become input targets', () => {
  assert.throws(() => checkFrame({ status: 'ok', viewport: { width: 0, height: 10 } }), /screen size/);
  for (const address of ['https://', 'http://example.org', 'example.org:xyz', 'https://account:secret@host.com', 'javascript:alert(1)']) {
    assert.equal(addressAction('browser', address), null);
  }
  assert.equal(addressAction('ios_simulator', 'http://account@host.com'), null);
  assert.deepEqual(addressAction('browser', 'localhost:8080/path'), { type: 'visit_url', url: 'https://localhost:8080/path' });
});

test('a navigation can change the address without sending new pixels', async () => {
  const read = new AbortController();
  const addresses: string[] = [];
  await followScreen(async (_, since) => since
    ? { status: 'ok', frame_id: since, unchanged: true, url: 'https://example.org/' }
    : { status: 'ok', frame_id: 'white', screenshot_base64: 'pixels', url: 'about:blank' },
  read.signal, frame => {
    assert.equal(frame.screenshot_base64, 'pixels');
    addresses.push(frame.url!);
    if (addresses.length === 2) read.abort();
  });
  assert.deepEqual(addresses, ['about:blank', 'https://example.org/']);
});
