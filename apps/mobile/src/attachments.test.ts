import assert from 'node:assert/strict';
import test from 'node:test';
import { acceptAttachments, attachmentSizeError, attachmentType, MAX_ATTACHMENT_BYTES } from './attachments.ts';

const file = (name: string, mimeType = attachmentType(name)) => ({ name, mimeType });
const none = { image: false, audio: false, video: false };

test('a file without a reported type is typed by its name', () => {
  assert.equal(attachmentType('Report.PDF', null), 'application/pdf');
  assert.equal(attachmentType('notes.md', 'application/octet-stream'), 'text/markdown');
  assert.equal(attachmentType('photo.bin', 'IMAGE/PNG'), 'image/png');
  assert.equal(attachmentType('archive'), 'application/octet-stream');
});

test('documents always attach; media needs a model and a host that can read it', () => {
  const files = [file('a.pdf'), file('b.txt'), file('c.png'), file('d.mp3'), file('e.mp4'), file('data', 'text/x-log')];
  const all = acceptAttachments(files, { image: true, audio: true, video: true });
  assert.deepEqual(all, { accepted: files, error: '' });
  const text = acceptAttachments(files, none);
  assert.deepEqual(text.accepted.map(({ name }) => name), ['a.pdf', 'b.txt', 'data']);
  assert.equal(text.error, 'Cannot attach that file yet. Need: vision model for images; ' +
    'batch ASR (whisper.cpp + Whisper model) or a native-audio chat model; ffmpeg + vision model for video.');
  assert.equal(acceptAttachments([file('c.png')], { image: false, audio: true, video: false }).error,
    'Cannot attach that file yet. Need: vision model for images.');
});

test('a HEIC file and a file of no known kind are refused with the reason', () => {
  const heic = acceptAttachments([file('IMG_1.HEIC'), file('a.pdf')], { image: true, audio: false, video: false });
  assert.deepEqual(heic.accepted.map(({ name }) => name), ['a.pdf']);
  assert.equal(heic.error, 'IMG_1.HEIC could not be converted to JPEG. Choose HEIC photos from Photos instead.');
  assert.equal(acceptAttachments([file('app.zip', 'application/zip')], none).error,
    'Cannot attach app.zip: not a document, image, audio or video file.');
});

test('a file over the host limit is refused before it is read', () => {
  assert.equal(attachmentSizeError('a.pdf', MAX_ATTACHMENT_BYTES), null);
  assert.match(attachmentSizeError('a.pdf', MAX_ATTACHMENT_BYTES + 1)!, /^a\.pdf is larger than 50 MB/);
});
