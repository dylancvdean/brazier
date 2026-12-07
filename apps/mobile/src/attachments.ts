import type { AttachmentSupport } from './api.ts';

/** A host takes uploads of up to 70 MB as base64, which is about this much file. */
export const MAX_ATTACHMENT_BYTES = 50 * 1024 * 1024;

export function attachmentSizeError(name: string, bytes: number): string | null {
  return bytes > MAX_ATTACHMENT_BYTES ? `${name} is larger than 50 MB, the most a host takes as an attachment.` : null;
}

const byExtension: Record<string, string> = {
  pdf: 'application/pdf', rtf: 'application/rtf', doc: 'application/msword',
  docx: 'application/vnd.openxmlformats-officedocument.wordprocessingml.document',
  txt: 'text/plain', md: 'text/markdown', csv: 'text/csv', json: 'application/json', xml: 'application/xml',
  html: 'text/html', htm: 'text/html',
  jpg: 'image/jpeg', jpeg: 'image/jpeg', png: 'image/png', gif: 'image/gif', webp: 'image/webp', heic: 'image/heic', heif: 'image/heif',
  mp3: 'audio/mpeg', m4a: 'audio/mp4', wav: 'audio/wav', ogg: 'audio/ogg', flac: 'audio/flac',
  mp4: 'video/mp4', mov: 'video/quicktime', webm: 'video/webm',
};
const extension = (name: string) => name.includes('.') ? name.split('.').pop()!.toLowerCase() : '';

/** The file's type; a document provider that does not say is answered from the file's name. */
export function attachmentType(name: string, reported?: string | null): string {
  const type = reported?.trim().toLowerCase();
  return type && type !== 'application/octet-stream' ? type : byExtension[extension(name)] ?? 'application/octet-stream';
}

export const isHeic = (mimeType: string) => /^image\/hei[cf]/.test(mimeType);

// The documents the desktop app attaches.
const documentTypes = ['application/pdf', 'application/json', 'application/xml', 'application/rtf', 'application/msword',
  'application/vnd.openxmlformats-officedocument.wordprocessingml.document'];
const documentExtensions = ['pdf', 'rtf', 'doc', 'docx', 'txt', 'md', 'csv', 'json', 'xml', 'html', 'htm'];
const isDocument = (file: { name: string; mimeType: string }) =>
  documentTypes.includes(file.mimeType) || file.mimeType.startsWith('text/') || documentExtensions.includes(extension(file.name));

/**
 * The files that can be sent to the chosen model, and what to say about those that cannot. Images need a vision
 * model, audio a host that transcribes or a model that hears, video a host with ffmpeg and a vision model:
 * the desktop app's rules, in its words.
 */
export function acceptAttachments<T extends { name: string; mimeType: string }>(
  files: readonly T[], support: AttachmentSupport,
): { accepted: T[]; error: string } {
  // A host does not read HEIC. Photos hands one over as a JPEG, and one from the Files app is converted when it
  // is picked; what is still HEIC here could not be converted.
  const heic = files.filter(({ mimeType }) => isHeic(mimeType));
  const rest = files.filter((file) => !heic.includes(file));
  const accepted = rest.filter((file) => {
    if (file.mimeType.startsWith('image/')) return support.image;
    if (file.mimeType.startsWith('audio/')) return support.audio;
    if (file.mimeType.startsWith('video/')) return support.video;
    return isDocument(file);
  });
  const refused = rest.filter((file) => !accepted.includes(file));
  const kind = (prefix: string) => refused.some(({ mimeType }) => mimeType.startsWith(prefix));
  const reasons = [
    ...(kind('image/') ? ['vision model for images'] : []),
    ...(kind('audio/') ? ['batch ASR (whisper.cpp + Whisper model) or a native-audio chat model'] : []),
    ...(kind('video/') ? ['ffmpeg + vision model for video'] : []),
  ];
  const named = (list: readonly T[]) => list.map(({ name }) => name).join(', ');
  const unknown = refused.filter(({ mimeType }) => !/^(image|audio|video)\//.test(mimeType));
  const error = [
    heic.length ? `${named(heic)} could not be converted to JPEG. Choose HEIC photos from Photos instead.` : '',
    reasons.length ? `Cannot attach that file yet. Need: ${reasons.join('; ')}.` : '',
    unknown.length ? `Cannot attach ${named(unknown)}: not a document, image, audio or video file.` : '',
  ].filter(Boolean).join(' ');
  return { accepted, error };
}

/** The mark shown before an attachment's name. */
export const attachmentGlyph = (type: string) =>
  type.startsWith('image/') ? '🖼' : type.startsWith('audio/') ? '♪' : type.startsWith('video/') ? '▶' : '📄';
