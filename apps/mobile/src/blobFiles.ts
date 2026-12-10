import { fetch } from 'expo/fetch';
import { Directory, File, Paths } from 'expo-file-system';
import * as MediaLibrary from 'expo-media-library';
import * as Sharing from 'expo-sharing';
import type { Credential } from './api.ts';
import { hostId } from './hosts.ts';
import { historyClient, historyStore } from './history.ts';
import { blobFileName, mediaClient, type Generator, type MediaBlob } from './media.ts';

// Images, the video player, Photos and the share sheet cannot send the bearer
// key or use the host's pinned certificate. Blobs are therefore downloaded
// through expo/fetch, which does both, and shown from the app's cache. A blob
// is named by its hash, so a cached copy never goes stale. The bytes are not
// checked against that hash, so each host has its own cache: a host can then
// only supply the media shown for itself.
// Each user of a host has their own copy too: a phone paired again as someone else must not show, or lose,
// what it kept for the person before. The host's owner keeps the unsuffixed names used before hosts had users.
const owners = new Map<string, string>();
/**
 * Says whose media and Generate history a pairing keeps; `key` is `userKey(...)`. Held by the pairing's own key, so
 * work still running for an earlier pairing of the same host keeps writing to that pairing's user.
 */
export function keepMediaFor(credential: Credential, key: string): void {
  owners.set(credential.apiKey, key);
}
const hostKey = (credential: Credential) =>
  (hostId(credential) + (owners.get(credential.apiKey) ?? '')).replace(/[^A-Za-z0-9_-]/g, '_');

const directory = (credential: Credential) => {
  const cache = new Directory(Paths.cache, 'blobs', hostKey(credential));
  if (!cache.exists) cache.create({ intermediates: true, idempotent: true });
  return cache;
};

const downloads = new Map<string, Promise<string>>();

async function download(credential: Credential, blob: MediaBlob): Promise<string> {
  const target = new File(directory(credential), blobFileName(blob));
  if (target.exists) return target.uri;
  const partial = new File(directory(credential), `${blob.sha256}.${Date.now()}.part`);
  let moved = false;
  try {
    const reader = (await mediaClient(fetch, credential).blob(blob.sha256)).getReader();
    partial.create();
    const handle = partial.open();
    try {
      for (;;) {
        const { done, value } = await reader.read();
        if (done) break;
        if (value?.length) handle.writeBytes(value);
      }
    } finally {
      handle.close();
    }
    if (!target.exists) {
      // move() repoints `partial` at the destination, so it must not be deleted below.
      partial.move(target);
      moved = true;
    }
    return target.uri;
  } finally {
    if (!moved && partial.exists) partial.delete();
  }
}

/** URI of a local copy of the blob, downloading it from the host if needed. */
export function blobFile(credential: Credential, blob: MediaBlob): Promise<string> {
  const name = `${hostKey(credential)}/${blobFileName(blob)}`;
  let pending = downloads.get(name);
  if (!pending) {
    pending = download(credential, blob).finally(() => downloads.delete(name));
    downloads.set(name, pending);
  }
  return pending;
}

/** Removes the phone's copies of a host's file, in whichever type it was shown, including one still on its way. */
export function forgetBlobFile(credential: Credential, sha256: string): void {
  const remove = () => {
    try {
      for (const entry of directory(credential).list()) {
        if (entry instanceof File && entry.name.startsWith(`${sha256}.`)) entry.delete();
      }
    } catch { /* a cache file; the system clears it eventually */ }
  };
  remove();
  for (const [name, pending] of downloads) {
    if (name.startsWith(`${hostKey(credential)}/${sha256}.`)) void pending.then(remove, remove);
  }
}

export async function saveToPhotos(uri: string): Promise<void> {
  const permission = await MediaLibrary.requestPermissionsAsync(true, ['photo', 'video']);
  if (!permission.granted) throw new Error('Allow Brazier to add to Photos in the system settings, then try again.');
  await MediaLibrary.saveToLibraryAsync(uri);
}

export async function share(uri: string, mimeType: string): Promise<void> {
  if (!await Sharing.isAvailableAsync()) throw new Error('Sharing is not available on this device.');
  await Sharing.shareAsync(uri, { mimeType });
}

const historyFile = (credential: Credential) =>
  new File(Paths.document, `generate-history-${hostKey(credential)}.json`);

/** The Generate screen for a paired host. */
export function hostGenerator(credential: Credential): Generator {
  const api = mediaClient(fetch, credential);
  const history = historyStore({
    async read() {
      const file = historyFile(credential);
      return file.exists ? file.text() : null;
    },
    async write(text) {
      const file = historyFile(credential);
      if (!file.exists) file.create({ intermediates: true });
      file.write(text);
    },
  }, historyClient(fetch, credential));
  return {
    local: false, models: api.models, generate: api.generate, upload: api.upload, active: api.active, queued: api.queued, cancel: api.cancel,
    watch: {
      url: `${credential.origin}/api/v1/generate/active?wait=3600`,
      apiKey: credential.apiKey,
      ...(credential.certificateSha256 ? { pin: credential.certificateSha256 } : {}),
    },
    file: (blob) => blobFile(credential, blob),
    history: history.list, addHistory: history.add,
    async removeHistory(entry) {
      const left = await history.remove(entry);
      // The phone's copy goes with the entry, unless another entry shows the same file.
      if (!left.some(({ blob }) => blob.sha256 === entry.blob.sha256)) {
        try {
          const cached = new File(directory(credential), blobFileName(entry.blob));
          if (cached.exists) cached.delete();
        } catch { /* a cache file; the system clears it eventually */ }
      }
      return left;
    },
  };
}
