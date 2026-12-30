import type { Credential, InviteInput } from './api.ts';
import type { ThemePreference } from './theme.ts';

/** Who this phone is on a host, as last heard from it. `shared`: the owner's phone knows the host has other users. */
export type HostIdentity = { id?: string; name: string; role: 'admin' | 'member'; shared?: boolean };
/** `renamed`: the name was typed on this phone, so it stays when the host is renamed. */
export type HostEntry = { id: string; name: string; renamed?: true; user?: HostIdentity };
export type HostIndex = { active: string | null; hosts: HostEntry[] };
/** Tools are on unless listed in `disabledTools`, so tools a host adds later start enabled. */
export type Preferences = {
  hiddenModes?: string[];
  asr?: 'batch' | 'streaming';
  titles?: 'always' | 'fast' | 'never';
  accent?: string;
  theme: ThemePreference; disabledTools: string[];
  /** The same for the tools that run on this device, kept apart because they share the hosts' tool names. */
  disabledLocalTools: string[];
  /** Most rounds of tool calls a reply written on this device may take. Unset, there is no limit. */
  toolRounds?: number;
  /** Whether background completion notifications are enabled (defaults to true when unset). */
  completionNotificationsEnabled?: boolean;
};

/** The built-in "This device" entry. Host ids never contain "@", so it cannot collide with one. */
export const DEVICE_ID = '@device';

export const emptyIndex: HostIndex = { active: null, hosts: [] };
export const defaultPreferences: Preferences = { theme: 'system', disabledTools: [], disabledLocalTools: [] };

type HostTrust = Pick<Credential, 'origin' | 'certificateSha256'>;

/** Credentials and invites already have normalized origins. The native network
 * stack shares one trust policy per host and port, including background tasks. */
export function conflictingTrust(target: HostTrust, saved: Record<string, HostTrust>) {
  return Object.values(saved).some(known => known.origin === target.origin &&
    known.certificateSha256 !== target.certificateSha256);
}

export function pairingTarget(input: InviteInput, saved: Record<string, HostTrust>): InviteInput {
  // A manually entered pairing code has no certificate field. Preserve the
  // existing pin both during review and when storing the new credential.
  const known = Object.values(saved).find(host => host.origin === input.origin);
  const target = !input.certificateSha256 && known?.certificateSha256
    ? { ...input, certificateSha256: known.certificateSha256 } : input;
  if (conflictingTrust(target, saved)) {
    throw new Error('The host certificate differs from the one saved for this address. Confirm the change with the owner. If the host was replaced, remove its old entry in Settings before pairing again.');
  }
  return target;
}

/** One saved credential per host: pairing again with the same host replaces it. */
export function hostId(credential: Pick<Credential, 'instanceId'>): string {
  return credential.instanceId.replace(/[^A-Za-z0-9._-]/g, '_');
}

export function parseIndex(raw: string | null): HostIndex {
  if (!raw) return emptyIndex;
  const value = JSON.parse(raw) as HostIndex;
  if (!Array.isArray(value?.hosts)) throw new Error('Invalid saved host list.');
  const seen = new Set<string>();
  const hosts = value.hosts.filter((host) => {
    if (typeof host?.id !== 'string' || !host.id || typeof host.name !== 'string' || seen.has(host.id)) return false;
    seen.add(host.id);
    return true;
  }).map(({ id, name, renamed, user }) => {
    const identity = parseIdentity(user);
    return { id, name, ...(renamed === true ? { renamed: true as const } : {}), ...(identity ? { user: identity } : {}) };
  });
  const active = value.active === DEVICE_ID || hosts.some(({ id }) => id === value.active)
    ? value.active : hosts[0]?.id ?? null;
  return { active, hosts };
}

/** The id every host gives its owner. */
const ADMIN_USER_ID = 'admin';

function parseIdentity(value: unknown): HostIdentity | undefined {
  const user = value as Partial<HostIdentity> | null | undefined;
  if (typeof user?.name !== 'string' || !user.name.trim()) return undefined;
  return {
    ...(typeof user.id === 'string' && user.id ? { id: user.id } : {}),
    name: user.name.trim(), role: user.role === 'admin' ? 'admin' : 'member', ...(user.shared === true ? { shared: true } : {}),
  };
}

/**
 * The name to show this phone's user by on a host, or '' when it would tell nothing: a host with one
 * person has only its owner, and says nothing new by naming them.
 */
export function identityName(user: HostIdentity | undefined): string {
  return user && (user.role === 'member' || user.shared) ? user.name : '';
}

/** What tells this phone's user on a host apart from another it was paired as there; empty for the owner. */
export function userKey(user: HostIdentity | undefined): string {
  return user?.id && user.id !== ADMIN_USER_ID ? `:${user.id}` : '';
}

/** Records who this phone is on a host; the same index when nothing changed. */
export function identifyHost(index: HostIndex, id: string, user: HostIdentity | undefined): HostIndex {
  const entry = index.hosts.find((host) => host.id === id);
  const next = parseIdentity(user);
  if (!entry || JSON.stringify(entry.user) === JSON.stringify(next)) return index;
  return { ...index, hosts: index.hosts.map((host) => host.id !== id ? host : { id, name: host.name, ...(host.renamed ? { renamed: true as const } : {}), ...(next ? { user: next } : {}) }) };
}

/** Add or replace a host and make it the active one. */
export function upsertHost(index: HostIndex, entry: HostEntry): HostIndex {
  const existing = index.hosts.some(({ id }) => id === entry.id);
  return {
    active: entry.id,
    hosts: existing ? index.hosts.map((host) => host.id === entry.id ? entry : host) : [...index.hosts, entry],
  };
}

export function removeHost(index: HostIndex, id: string): HostIndex {
  const hosts = index.hosts.filter((host) => host.id !== id);
  return { active: index.active === id ? hosts[0]?.id ?? null : index.active, hosts };
}

/** Give a host a name of this phone's own, which outlasts the host being renamed. */
export function renameHost(index: HostIndex, id: string, name: string): HostIndex {
  const trimmed = name.trim();
  if (!trimmed) return index;
  return { ...index, hosts: index.hosts.map((host) => host.id === id ? { ...host, name: trimmed, renamed: true as const } : host) };
}

/** Drop this phone's own name for a host, so it goes by the host's again once that is next heard. */
export function unnameHost(index: HostIndex, id: string): HostIndex {
  return { ...index, hosts: index.hosts.map((host) => {
    if (host.id !== id || !host.renamed) return host;
    const { renamed: _renamed, ...rest } = host;
    return rest;
  }) };
}

/** Take the name a host gives itself, unless this phone named it; the same index when nothing changed. */
export function followHostName(index: HostIndex, id: string, hostName: string): HostIndex {
  const name = hostName.trim();
  const entry = index.hosts.find((host) => host.id === id);
  if (!entry || entry.renamed || !name || entry.name === name) return index;
  return { ...index, hosts: index.hosts.map((host) => host.id === id ? { ...host, name } : host) };
}

export type LocationChoice = { id: string; name: string; detail: string; selected: boolean };

/** Where inference can run, this device first: the choices of the switch at the top of the chat. */
export function locationChoices(index: HostIndex, credentials: Readonly<Record<string, Pick<Credential, 'origin'>>>): LocationChoice[] {
  return [
    { id: DEVICE_ID, name: 'This device', detail: 'Models on this phone', selected: index.active === DEVICE_ID },
    ...index.hosts.flatMap(({ id, name, user }) => {
      const origin = credentials[id]?.origin;
      if (!origin) return [];
      const address = new URL(origin).host;
      const as = identityName(user);
      return [{ id, name: name || address, detail: as ? `${address}  ·  as ${as}` : address, selected: index.active === id }];
    }),
  ];
}

export function selectHost(index: HostIndex, id: string): HostIndex {
  return id === DEVICE_ID || index.hosts.some((host) => host.id === id) ? { ...index, active: id } : index;
}

export function parsePreferences(raw: string | null): Preferences {
  if (!raw) return defaultPreferences;
  try {
    const value = JSON.parse(raw) as Partial<Preferences>;
    const names = (list: unknown) => Array.isArray(list)
      ? list.filter((name): name is string => typeof name === 'string') : [];
    const rounds = value.toolRounds;
    return {
      ...(typeof rounds === 'number' && Number.isInteger(rounds) && rounds > 0 ? { toolRounds: rounds } : {}),
      ...(typeof value.completionNotificationsEnabled === 'boolean'
        ? { completionNotificationsEnabled: value.completionNotificationsEnabled } : {}),
      ...(Array.isArray(value.hiddenModes) ? { hiddenModes: names(value.hiddenModes) } : {}),
      ...(value.asr === 'batch' || value.asr === 'streaming' ? { asr: value.asr } : {}),
      ...(value.titles === 'always' || value.titles === 'fast' || value.titles === 'never' ? { titles: value.titles } : {}),
      ...(typeof value.accent === 'string' ? { accent: value.accent } : {}),
      disabledLocalTools: names(value.disabledLocalTools),
      theme: value.theme === 'dark' || value.theme === 'light' ? value.theme : 'system',
      disabledTools: Array.isArray(value.disabledTools)
        ? value.disabledTools.filter((name): name is string => typeof name === 'string') : [],
    };
  } catch {
    return defaultPreferences;
  }
}
