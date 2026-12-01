import assert from 'node:assert/strict';
import test from 'node:test';
import {
  changesUser, DEVICE_ID, emptyIndex, hostId, identifyHost, identityName, locationChoices, userKey, parseIndex, parsePreferences, removeHost, renameHost, selectHost, upsertHost,
} from './hosts.ts';

test('pairing a host adds it and makes it active; pairing it again replaces it', () => {
  const one = upsertHost(emptyIndex, { id: 'a', name: 'Desk' });
  const two = upsertHost(one, { id: 'b', name: 'Laptop' });
  assert.deepEqual(two, { active: 'b', hosts: [{ id: 'a', name: 'Desk' }, { id: 'b', name: 'Laptop' }] });
  assert.deepEqual(upsertHost(two, { id: 'a', name: 'Desk 2' }),
    { active: 'a', hosts: [{ id: 'a', name: 'Desk 2' }, { id: 'b', name: 'Laptop' }] });
});

test('removing the active host falls back to another, and to none when it was the last', () => {
  const index = upsertHost(upsertHost(emptyIndex, { id: 'a', name: 'Desk' }), { id: 'b', name: 'Laptop' });
  assert.equal(removeHost(index, 'b').active, 'a');
  assert.equal(removeHost(index, 'a').active, 'b');
  assert.deepEqual(removeHost(removeHost(index, 'a'), 'b'), emptyIndex);
});

test('rename ignores blank names and select ignores unknown hosts', () => {
  const index = upsertHost(emptyIndex, { id: 'a', name: 'Desk' });
  assert.equal(renameHost(index, 'a', '  ').hosts[0].name, 'Desk');
  assert.equal(renameHost(index, 'a', ' Studio ').hosts[0].name, 'Studio');
  assert.equal(selectHost(index, 'missing').active, 'a');
});

test('a stored index drops malformed and duplicate entries and repairs the active host', () => {
  const raw = JSON.stringify({ active: 'gone', hosts: [{ id: 'a', name: 'Desk' }, { id: 'a', name: 'Dup' }, { id: 3 }, null] });
  assert.deepEqual(parseIndex(raw), { active: 'a', hosts: [{ id: 'a', name: 'Desk' }] });
  assert.deepEqual(parseIndex(null), emptyIndex);
  assert.throws(() => parseIndex('{"hosts":1}'));
});

test('host ids are safe storage keys and preferences fall back to the system theme', () => {
  assert.equal(hostId({ instanceId: 'ab:cd/ef-1' }), 'ab_cd_ef-1');
  assert.deepEqual(parsePreferences('{"theme":"light"}'), { theme: 'light', disabledTools: [], disabledLocalTools: [] });
  assert.deepEqual(parsePreferences('{"theme":"neon","disabledTools":["web_search",3],"disabledLocalTools":["fetch_url",null]}'),
    { theme: 'system', disabledTools: ['web_search'], disabledLocalTools: ['fetch_url'] });
  assert.deepEqual(parsePreferences('not json'), { theme: 'system', disabledTools: [], disabledLocalTools: [] });
});

test('"This device" can be the active entry with or without paired hosts', () => {
  assert.deepEqual(parseIndex(JSON.stringify({ active: DEVICE_ID, hosts: [] })), { active: DEVICE_ID, hosts: [] });
  assert.equal(selectHost(emptyIndex, DEVICE_ID).active, DEVICE_ID);
  const paired = upsertHost(selectHost(emptyIndex, DEVICE_ID), { id: 'a', name: 'A' });
  assert.equal(paired.active, 'a');
  assert.equal(removeHost(selectHost(paired, DEVICE_ID), 'a').active, DEVICE_ID);
  assert.equal(removeHost(paired, 'a').active, null);
});

test('the inference switch lists this device, then each host that still has a credential', () => {
  const index = { active: 'b', hosts: [{ id: 'a', name: 'Studio' }, { id: 'b', name: '' }, { id: 'gone', name: 'Gone' }] };
  const choices = locationChoices(index, { a: { origin: 'https://10.0.0.2:8443' }, b: { origin: 'https://desk.local:8443' } });
  assert.deepEqual(choices.map(({ id, name, detail, selected }) => [id, name, detail, selected]), [
    [DEVICE_ID, 'This device', 'Models on this phone', false],
    ['a', 'Studio', '10.0.0.2:8443', false],
    ['b', 'desk.local:8443', 'desk.local:8443', true],
  ]);
  assert.equal(locationChoices(emptyIndex, {})[0]!.selected, false);
});

test('a host remembers who this phone is on it, and names them only when the host is shared', () => {
  const index = upsertHost(emptyIndex, { id: 'a', name: 'Desk' });
  const owner = identifyHost(index, 'a', { name: 'Owner', role: 'admin' });
  assert.deepEqual(owner.hosts[0], { id: 'a', name: 'Desk', user: { name: 'Owner', role: 'admin' } });
  assert.equal(identifyHost(owner, 'a', { name: 'Owner', role: 'admin' }), owner);
  assert.equal(identifyHost(owner, 'missing', { name: 'Sam', role: 'member' }), owner);
  // One person alone on their host sees no name; the owner of a shared host and every member do.
  assert.equal(identityName(owner.hosts[0].user), '');
  assert.equal(identityName({ name: 'Owner', role: 'admin', shared: true }), 'Owner');
  assert.equal(identityName({ name: 'Sam', role: 'member' }), 'Sam');
  assert.equal(identityName(undefined), '');

  const member = identifyHost(index, 'a', { name: 'Sam', role: 'member' });
  assert.equal(renameHost(member, 'a', 'Studio').hosts[0].user?.name, 'Sam');
  assert.deepEqual(parseIndex(JSON.stringify(member)), member);
  assert.deepEqual(parseIndex(JSON.stringify({ active: 'a', hosts: [{ id: 'a', name: 'Desk', user: { name: 3 } }] })), index);
  const credentials = { a: { origin: 'https://desk.example:7614' } };
  assert.equal(locationChoices(member, credentials).find(({ id }) => id === 'a')?.detail, 'desk.example:7614  ·  as Sam');
  assert.equal(locationChoices(owner, credentials).find(({ id }) => id === 'a')?.detail, 'desk.example:7614');
  assert.equal(identifyHost(member, 'a', undefined).hosts[0].user, undefined);
});

test('pairing as another person on a known host is told apart from pairing again as the same one', () => {
  const before = upsertHost(emptyIndex, { id: 'a', name: 'Desk' });
  // A host paired before users belonged to its owner.
  assert.equal(changesUser(before, 'a', { id: 'admin' }), false);
  assert.equal(changesUser(before, 'a', { id: 'u1' }), true);
  assert.equal(changesUser(before, 'a', undefined), false);
  assert.equal(changesUser(before, 'new', { id: 'u1' }), false);
  const sam = identifyHost(before, 'a', { id: 'u1', name: 'Sam', role: 'member' });
  assert.equal(changesUser(sam, 'a', { id: 'u1' }), false);
  assert.equal(changesUser(sam, 'a', { id: 'u2' }), true);
  assert.equal(changesUser(sam, 'a', { id: 'admin' }), true);
  assert.equal(userKey(sam.hosts[0].user), ':u1');
  assert.equal(userKey({ id: 'admin', name: 'Owner', role: 'admin' }), '');
  assert.equal(userKey(undefined), '');
});
