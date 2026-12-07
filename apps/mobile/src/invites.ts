import { encodePairingInvite, type PairingScope } from '../../../packages/pairing/src/invite.ts';
import type { ManagedUser } from './api.ts';

/** What an invite made on this phone carries besides the host's answer: how the new device reaches the host. */
export type InviteHost = { origin: string; hostName: string; scopes: PairingScope[]; certificateSha256?: string };
export type CreatedPairing = { pairing: { id: string; scopes: PairingScope[]; expires_at: number }; code: string };

/** Why a device for this user cannot be given Agent, or '' when it can. A phone grants only what it holds itself. */
export function agentBlock(user: ManagedUser, host: InviteHost): string {
  if (!host.scopes.includes('agent')) return 'This phone does not have Agent access on this host, so it cannot give it to another device.';
  if (user.role === 'member' && !user.agent_allowed) return `Agent is off for ${user.name}. Turn it on above to include it.`;
  return '';
}

/** The scopes to ask for: chat always, Agent and host management when chosen and this phone may grant them. */
export function inviteScopes(user: ManagedUser, host: InviteHost, want: { agent: boolean; management: boolean }): PairingScope[] {
  return [
    'inference' as const,
    ...(want.agent && !agentBlock(user, host) ? ['agent' as const] : []),
    ...(want.management && host.scopes.includes('management') ? ['management' as const] : []),
  ];
}

/** The text the new device scans or pastes. */
export function inviteText(host: InviteHost, created: CreatedPairing): string {
  try {
    return encodePairingInvite({
      version: 1, origin: host.origin, pairingId: created.pairing.id, code: created.code, hostName: host.hostName,
      scopes: created.pairing.scopes, expiresAt: created.pairing.expires_at,
      ...(host.certificateSha256 ? { certificateSha256: host.certificateSha256 } : {}),
    });
  } catch {
    // Only a development host on plain HTTP gets here; the plain form carries its address as it is.
    return `Daemon URL: ${host.origin}\nPairing id: ${created.pairing.id}\nPairing code: ${created.code}`;
  }
}
