import assert from 'node:assert/strict';
import test from 'node:test';
import { strToU8, zipSync } from 'fflate';
import { chatContext, attachmentsOf, regenerationPoint, userContent } from '../api.ts';
import { docxText, extractText, htmlText, inlineText, MAX_ATTACHED_CHARS, rtfText } from './documents.ts';

const bytes = (text: string) => new TextEncoder().encode(text);

test('a text file is read as it is, and binary is refused', () => {
  const file = extractText('notes.md', 'text/markdown', bytes('\uFEFF# Title\r\n\r\nBody — ünï\n'));
  assert.deepEqual(file, { name: 'notes.md', mime_type: 'text/markdown', text: '# Title\n\nBody — ünï', lines: 3, characters: 19, truncated: false });
  assert.equal(extractText('data.csv', 'application/octet-stream', bytes('a,b\n1,2')).text, 'a,b\n1,2');
  assert.throws(() => extractText('blob.txt', 'text/plain', Uint8Array.of(0, 1, 2, 0, 255, 254, 0, 0)), /blob\.txt is not a text file/);
  assert.throws(() => extractText('empty.txt', 'text/plain', bytes('  \n')), /empty\.txt has no text/);
  assert.throws(() => extractText('scan.pdf', 'application/pdf', bytes('%PDF-1.7')), /need a paired host/);
});

test('a long file is cut to what a model on the phone can hold, and says so', () => {
  const file = extractText('long.txt', 'text/plain', bytes('é'.repeat(MAX_ATTACHED_CHARS + 50)));
  assert.equal(Array.from(file.text).length, MAX_ATTACHED_CHARS);
  assert.equal(file.characters, MAX_ATTACHED_CHARS + 50);
  assert.equal(file.truncated, true);
  assert.match(inlineText(file), /^\[Contents of long\.txt — 1 lines, 6050 characters\] \[truncated to fit the attachment budget\]\né/);
});

test('the text of Word, RTF and HTML documents is extracted', () => {
  const xml = '<?xml version="1.0"?><w:document><w:body><w:p><w:r><w:t>Tom &amp; Jerry</w:t></w:r></w:p>' +
    '<w:p><w:r><w:t xml:space="preserve">Second </w:t><w:tab/><w:t>line</w:t><w:br/><w:t>after break</w:t></w:r></w:p></w:body></w:document>';
  const docx = zipSync({ 'word/document.xml': strToU8(xml), '[Content_Types].xml': strToU8('<Types/>') });
  assert.equal(docxText(docx), 'Tom & Jerry\nSecond \tline\nafter break');
  assert.equal(extractText('letter.docx', 'application/octet-stream', docx).text, 'Tom & Jerry\nSecond \tline\nafter break');
  assert.throws(() => docxText(bytes('not a zip')), /could not be read/);
  // A small file that would unpack to more than the phone has is refused before it is inflated.
  const bomb = zipSync({ 'word/document.xml': new Uint8Array(33 * 1024 * 1024) });
  assert.ok(bomb.length < 100_000);
  assert.throws(() => docxText(bomb), /could not be read/);

  const rtf = String.raw`{\rtf1\ansi{\fonttbl{\f0 Helvetica;}}{\colortbl;\red0\green0\blue0;}{\*\generator Riched20;}` +
    String.raw`\f0\fs24 Hello \b bold\b0  caf\'e9 \u8364?5 \{braces\}\par Second line\tab end}`;
  assert.equal(rtfText(rtf), 'Hello bold café €5 {braces}\nSecond line\tend');
  // Windows-1252 punctuation, and Unicode characters with no fallback (`\uc0`) or a two-byte one (`\uc2`).
  assert.equal(rtfText(String.raw`{\rtf1\ansi \'93quoted\'94 \'805 it\'92s \uc0\u8212 dash \uc2\u26085\'93\'fa sun}`), '\u201Cquoted\u201D \u20AC5 it\u2019s \u2014dash \u65E5 sun');

  assert.equal(htmlText('<html><head><title>T</title><style>p{}</style></head><body><h1>Head</h1><p>One &lt; two&nbsp;&#233;</p>' +
    '<script>x()</script><ul><li>a</li><li>b</li></ul></body></html>'), 'Head\nOne < two é\na\nb');
});

test('a file read on this device is saved in the message and given to the model as text', () => {
  const text = extractText('notes.txt', 'text/plain', bytes('MANGO-739'));
  const content = userContent('what is the code?', [{ id: 'one', name: 'notes.txt', type: 'text/plain', sha256: '', text }]);
  assert.deepEqual(content, [{ type: 'text', text: 'what is the code?' }, { type: 'brazier_text', brazier_text: text }]);
  const sent = { id: 'q', parent_id: null, role: 'user', content };
  assert.deepEqual(chatContext([sent]), [{ role: 'user', content: 'what is the code?\n\n[Contents of notes.txt — 1 lines, 9 characters]\nMANGO-739' }]);
  assert.deepEqual(attachmentsOf(content).map(({ name, text: file }) => [name, file?.text]), [['notes.txt', 'MANGO-739']]);
  assert.equal(regenerationPoint([sent, { id: 'a', parent_id: 'q', role: 'assistant', content: 'MANGO-739' }])?.user.id, 'q');
  assert.deepEqual(chatContext([{ ...sent, content: userContent('', attachmentsOf(content)) }]),
    [{ role: 'user', content: '[Contents of notes.txt — 1 lines, 9 characters]\nMANGO-739' }]);
});
