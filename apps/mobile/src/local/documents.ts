import { unzipSync } from 'fflate';

/** A model on this device has a small context: this much of a file's text is kept, about 1,500 tokens. */
export const MAX_ATTACHED_CHARS = 6000;

/** The most a Word document's text part may unpack to. */
const MAX_DOCUMENT_XML_BYTES = 32 * 1024 * 1024;

/** A file whose text was read on this phone, as it is saved in the message. */
export type TextAttachment = { name: string; mime_type: string; text: string; lines: number; characters: number; truncated: boolean };

const extension = (name: string) => name.includes('.') ? name.split('.').pop()!.toLowerCase() : '';
const entities: Record<string, string> = { amp: '&', lt: '<', gt: '>', quot: '"', apos: "'", nbsp: ' ' };
const decodeEntities = (text: string) => text.replace(/&(#x[0-9a-f]+|#\d+|[a-z]+);/gi, (whole, code: string) => {
  if (code[0] !== '#') return entities[code.toLowerCase()] ?? whole;
  const point = code[1].toLowerCase() === 'x' ? parseInt(code.slice(2), 16) : parseInt(code.slice(1), 10);
  return point > 0 && point <= 0x10ffff ? String.fromCodePoint(point) : whole;
});
const tidy = (text: string) => text.replace(/\r\n?/g, '\n').replace(/[ \t]+\n/g, '\n').replace(/\n{3,}/g, '\n\n').trim();

function decodeUtf8(bytes: Uint8Array, name: string): string {
  const text = new TextDecoder().decode(bytes).replace(/^\uFEFF/, '');
  // Bytes that are not text decode to NULs and replacement characters.
  const broken = (text.match(/[\u0000\uFFFD]/g) ?? []).length;
  if (broken > Math.max(2, text.length / 100)) throw new Error(`${name} is not a text file.`);
  return text;
}

export function htmlText(html: string): string {
  return tidy(decodeEntities(html
    .replace(/<(script|style|head)\b[\s\S]*?<\/\1>/gi, '')
    .replace(/<br\s*\/?>/gi, '\n')
    .replace(/<\/(p|div|h[1-6]|li|tr|section|article|blockquote|pre|table|ul|ol)>/gi, '\n')
    .replace(/<[^>]*>/g, '')));
}

/** The paragraphs of a Word document, from its `word/document.xml`. */
export function docxText(bytes: Uint8Array): string {
  let xml: Uint8Array | undefined;
  try {
    // The size is checked before anything is inflated: a small file can unpack to more than the phone has.
    xml = unzipSync(bytes, { filter: (file) => file.name === 'word/document.xml' && file.originalSize <= MAX_DOCUMENT_XML_BYTES })['word/document.xml'];
  } catch { /* not a zip */ }
  if (!xml) throw new Error('This Word document could not be read.');
  return tidy(decodeEntities(new TextDecoder().decode(xml)
    .replace(/<w:tab\b[^>]*\/>/g, '\t')
    .replace(/<w:(br|cr)\b[^>]*\/>/g, '\n')
    .replace(/<\/w:p>/g, '\n')
    .replace(/<[^>]*>/g, '')));
}

// Groups that hold fonts, colours, styles, pictures and other things that are not the document's text.
const rtfSkipped = /^\\(?:\*|(?:fonttbl|colortbl|stylesheet|info|pict|header|footer|footnote|generator|themedata|datastore|listtable|listoverridetable|rsidtbl|xmlnstbl|object)\b)/;

// What Windows-1252 has at 0x80 to 0x9F, where Latin-1 has control characters.
const cp1252 = '\u20AC\u0081\u201A\u0192\u201E\u2026\u2020\u2021\u02C6\u2030\u0160\u2039\u0152\u008D\u017D\u008F\u0090\u2018\u2019\u201C\u201D\u2022\u2013\u2014\u02DC\u2122\u0161\u203A\u0153\u009D\u017E\u0178';

export function rtfText(rtf: string): string {
  let out = '';
  let depth = 0;
  // The depth at which a skipped group began; everything is dropped until it closes.
  let skipFrom = 0;
  let skipAfterUnicode = 0;
  // How many fallback characters follow each Unicode one (`\\ucN`), for readers without Unicode.
  let fallbacks = 1;
  for (let at = 0; at < rtf.length; at += 1) {
    const char = rtf[at];
    if (char === '{') {
      depth += 1;
      if (!skipFrom && rtfSkipped.test(rtf.slice(at + 1, at + 24))) skipFrom = depth;
    } else if (char === '}') {
      if (skipFrom === depth) skipFrom = 0;
      depth -= 1;
    } else if (char === '\\') {
      const next = rtf[at + 1];
      if (next === '\\' || next === '{' || next === '}') { if (!skipFrom) out += next; at += 1; continue; }
      if (next === "'") {
        const code = parseInt(rtf.slice(at + 2, at + 4), 16);
        at += 3;
        if (skipAfterUnicode) skipAfterUnicode -= 1;
        else if (!skipFrom && !Number.isNaN(code)) out += code >= 0x80 && code <= 0x9f ? cp1252[code - 0x80] : String.fromCharCode(code);
        continue;
      }
      const word = /^([a-z]+)(-?\d+)? ?/i.exec(rtf.slice(at + 1, at + 40));
      if (!word) { at += 1; continue; }
      at += word[0].length;
      const [, name, number] = word;
      if (name === 'uc' && number) fallbacks = Math.max(0, Number(number));
      if (skipFrom) continue;
      if (name === 'par' || name === 'line' || name === 'sect' || name === 'page') out += '\n';
      else if (name === 'tab') out += '\t';
      else if (name === 'u' && number) {
        const code = Number(number);
        out += String.fromCharCode(code < 0 ? code + 65536 : code);
        skipAfterUnicode = fallbacks;
      }
    } else if (char !== '\r' && char !== '\n' && !skipFrom) {
      if (skipAfterUnicode) skipAfterUnicode -= 1; else out += char;
    }
  }
  return tidy(out);
}

const textExtensions = ['txt', 'md', 'markdown', 'csv', 'tsv', 'json', 'xml', 'yaml', 'yml', 'log', 'ini', 'toml'];
const textTypes = ['application/json', 'application/xml', 'application/yaml', 'application/x-yaml', 'application/toml'];

/**
 * The text of a file, read on this phone: text files as they are, and the text of Word (.docx), RTF and HTML
 * documents. Anything else is refused with what to do instead; a PDF needs a paired host.
 */
export function extractText(name: string, mimeType: string, bytes: Uint8Array): TextAttachment {
  const kind = extension(name);
  let text: string;
  if (kind === 'docx' || mimeType === 'application/vnd.openxmlformats-officedocument.wordprocessingml.document') text = docxText(bytes);
  else if (kind === 'rtf' || mimeType === 'application/rtf' || mimeType === 'text/rtf') text = rtfText(decodeUtf8(bytes, name));
  else if (kind === 'html' || kind === 'htm' || mimeType === 'text/html') text = htmlText(decodeUtf8(bytes, name));
  else if (mimeType.startsWith('text/') || textTypes.includes(mimeType) || textExtensions.includes(kind)) text = tidy(decodeUtf8(bytes, name));
  else {
    throw new Error(`Cannot attach ${name}: a model on this device reads text files and Word (.docx), RTF and HTML documents. ` +
      'Other files, such as PDF and images, need a paired host.');
  }
  if (!text) throw new Error(`${name} has no text.`);
  const all = Array.from(text);
  const truncated = all.length > MAX_ATTACHED_CHARS;
  return {
    name, mime_type: mimeType, lines: text.split('\n').length, characters: all.length, truncated,
    text: truncated ? all.slice(0, MAX_ATTACHED_CHARS).join('').trimEnd() : text,
  };
}

/** The file as the model reads it, in the words a host uses for an attached text document. */
export function inlineText({ name, text, lines, characters, truncated }: TextAttachment): string {
  return `[Contents of ${name} — ${lines} lines, ${characters} characters]${truncated ? ' [truncated to fit the attachment budget]' : ''}\n${text}`;
}
