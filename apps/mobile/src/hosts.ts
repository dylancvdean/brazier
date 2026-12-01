import type { Credential } from './api.ts';
import type { ThemePreference } from './theme.ts';

/** Who this phone is on a host, as last heard from it. `shared`: the owner's phone knows the host has other users. */
export type HostIdentity = { id?: string; name: string; role: 'admin' | 'member'; shared?: boolean };
export type HostEntry = { id: string; name: string; user?: HostIdentity };
export type HostIndex = { active: string | null; hosts: HostEntry[] };
/** Tools are on unless listed in `disabledTools`, so tools a host adds later start enabled. */
export type Preferences = {
  theme: ThemePreference; disabledTools: string[];
  /** The same for the tools that run on this device, kept apart because they share the hosts' tool names. */
  disabledLocalTools: string[];
};

/** The built-in "This device" entry. Host ids never contain "@", so it cannot collide with one. */
export const DEVICE_ID = '@device';

export const emptyIndex: HostIndex = { active: null, hosts: [] };
export const defaultPreferences: Preferences = { theme: 'system', disabledTools: [], disabledLocalTools: [] };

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
  }).map(({ id, name, user }) => {
    const identity = parseIdentity(user);
    return { id, name, ...(identity ? { user: identity } : {}) };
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

/**
 * Whether pairing as `next` puts a different person on a host this phone already knows. What the phone kept
 * from that host then belongs to someone else. A host paired before users was its owner's.
 */
export function changesUser(index: HostIndex, id: string, next: { id: string } | undefined): boolean {
  const entry = index.hosts.find((host) => host.id === id);
  if (!entry || !next) return false;
  return (entry.user?.id ?? (entry.user?.role === 'member' ? '' : ADMIN_USER_ID)) !== next.id;
}

/** The part of a screen's key that changes when the phone becomes another person on the same host. */
export function userKey(user: HostIdentity | undefined): string {
  return user?.id && user.id !== ADMIN_USER_ID ? `:${user.id}` : '';
}

/** Records who this phone is on a host; the same index when nothing changed. */
export function identifyHost(index: HostIndex, id: string, user: HostIdentity | undefined): HostIndex {
  const entry = index.hosts.find((host) => host.id === id);
  const next = parseIdentity(user);
  if (!entry || JSON.stringify(entry.user) === JSON.stringify(next)) return index;
  return { ...index, hosts: index.hosts.map((host) => host.id !== id ? host : { id, name: host.name, ...(next ? { user: next } : {}) }) };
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

export function renameHost(index: HostIndex, id: string, name: string): HostIndex {
  const trimmed = name.trim();
  if (!trimmed) return index;
  return { ...index, hosts: index.hosts.map((host) => host.id === id ? { ...host, name: trimmed } : host) };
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
    return {
      disabledLocalTools: names(value.disabledLocalTools),
      theme: value.theme === 'dark' || value.theme === 'light' ? value.theme : 'system',
      disabledTools: Array.isArray(value.disabledTools)
        ? value.disabledTools.filter((name): name is string => typeof name === 'string') : [],
    };
  } catch {
    return defaultPreferences;
  }
}
