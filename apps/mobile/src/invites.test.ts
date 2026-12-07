import assert from 'node:assert/strict';
import test from 'node:test';
import { parsePairingInvite } from '../../../packages/pairing/src/invite.ts';
import type { ManagedUser } from './api.ts';
import { agentBlock, inviteScopes, inviteText, type InviteHost } from './invites.ts';

const host: InviteHost = { origin: 'https://studio.example', hostName: 'Studio', scopes: ['inference', 'management', 'agent'] };
const sam: ManagedUser = { id: 'u1', name: 'Sam', role: 'member', agent_allowed: false, device_count: 0 };
const owner: ManagedUser = { id: 'admin', name: 'Owner', role: 'admin', agent_allowed: true, device_count: 1 };

test('an invite asks only for what the user may have and this phone may grant', () => {
  assert.deepEqual(inviteScopes(sam, host, { agent: false, management: false }), ['inference']);
  // Agent is off for Sam, so asking for it is dropped rather than refused by the host.
  assert.deepEqual(inviteScopes(sam, host, { agent: true, management: false }), ['inference']);
  assert.match(agentBlock(sam, host), /Agent is off for Sam/);
  assert.deepEqual(inviteScopes({ ...sam, agent_allowed: true }, host, { agent: true, management: true }),
    ['inference', 'agent', 'management']);
  assert.equal(agentBlock(owner, host), '');
  const limited = { ...host, scopes: ['inference', 'management'] as InviteHost['scopes'] };
  assert.match(agentBlock(owner, limited), /does not have Agent access/);
  assert.deepEqual(inviteScopes(owner, limited, { agent: true, management: true }), ['inference', 'management']);
});

test('the invite text is one the pairing screen reads back', () => {
  const created = { pairing: { id: 'p-1', scopes: ['inference' as const], expires_at: 2_000_000_000 }, code: 'c-1' };
  const pinned = { ...host, certificateSha256: 'a'.repeat(64) };
  assert.deepEqual(parsePairingInvite(inviteText(pinned, created)), {
    version: 1, origin: 'https://studio.example', pairingId: 'p-1', code: 'c-1', hostName: 'Studio',
    scopes: ['inference'], expiresAt: 2_000_000_000, certificateSha256: 'a'.repeat(64),
  });
  // A development host on plain HTTP still gets an invite the pairing screen accepts.
  assert.deepEqual(parsePairingInvite(inviteText({ ...host, origin: 'http://10.0.2.2:8080' }, created)),
    { version: 0, origin: 'http://10.0.2.2:8080', pairingId: 'p-1', code: 'c-1' });
});
