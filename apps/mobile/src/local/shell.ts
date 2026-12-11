/**
 * A small text workspace. A path here is a Map key only. There are no OS
 * commands, environment variables, user-supplied regexes or native paths.
 */
const MAX_SCRIPT = 8_192;
const MAX_TEXT = 32_768;
const MAX_ENTRIES = 64;
const MAX_TOTAL = 131_072;
const MAX_STAGES = 12;
type Entry = string | null;
type Files = Map<string, Entry>;

export const SHELL_HELP = 'Text shell rooted at /. Commands: pwd cd ls mkdir [-p] touch cat echo printf head tail grep [-i] (literal) sort uniq wc cut -d D -f N cp mv rm date help. Use quotes, |, > or >>. No expansion, scripts or network.';
function check(value: unknown, message: string): asserts value {
  if (!value) throw new Error(message);
}

function pathOf(cwd: string, name: string): string {
  check(name && !/[\x00-\x1f\x7f]/.test(name), 'Invalid path.');
  const parts: string[] = [];
  for (const part of (name.startsWith('/') ? name : cwd + '/' + name).split('/')) {
    if (!part || part === '.') continue;
    if (part === '..') {
      check(parts.length, 'Cannot leave the workspace.');
      parts.pop();
    } else parts.push(part);
  }
  const path = '/' + parts.join('/');
  check(path.length <= 240, 'Path too long.');
  return path;
}
const parent = (path: string) => path.slice(0, path.lastIndexOf('/')) || '/';

function validate(files: Files, cwd: string) {
  check(files.size <= MAX_ENTRIES, 'Too many files or directories.');
  check(files.get('/') === null && files.get(cwd) === null, 'Missing working directory.');
  let total = 0;
  for (const [path, data] of files) {
    check(typeof path === 'string' && pathOf('/', path) === path && files.get(parent(path)) === null, 'Invalid entry.');
    if (data !== null) {
      check(typeof data === 'string' && data.length <= MAX_TEXT, 'File too large.');
      total += data.length;
    }
  }
  check(total <= MAX_TOTAL, 'Workspace is full.');
}

type Stage = { words: string[]; redirect?: { append: boolean; name: string } };

/** Parse literal words first, so quoted operators stay data. */
function parse(script: string): Stage[] {
  check(script.length <= MAX_SCRIPT, 'Command too long.');
  const pipeline: Stage[] = [];
  let words: string[] = [];
  let word = '';
  let started = false;
  let quote = '';
  let redirect: number | null = null;
  let append = false;
  const flush = () => {
    if (started) words.push(word);
    word = ''; started = false;
  };
  const finish = () => {
    flush();
    check(words.length && words.length <= 128 && pipeline.length < MAX_STAGES, 'Expected a short pipeline.');
    if (redirect !== null) {
      check(redirect > 0 && words.length === redirect + 1, 'Expected a single file after > or >>.');
      pipeline.push({ words, redirect: { append, name: words.pop()! } });
    } else pipeline.push({ words });
    words = [];
  };
  for (let i = 0; i < script.length; i++) {
    const c = script[i];
    if (c === '\\' && quote !== "'") {
      check(++i < script.length, 'Incomplete escape.');
      word += script[i]; started = true;
    } else if (quote) {
      if (c === quote) quote = '';
      else word += c;
    } else if (c === '"' || c === "'") {
      quote = c; started = true;
    } else if (c === '|') {
      check(redirect === null, 'Redirect only at the end.');
      finish();
    } else if (c === '>') {
      check(redirect === null, 'Only one redirect is supported.');
      flush(); redirect = words.length;
      append = script[i + 1] === '>';
      if (append) i++;
    } else if (/[;&<`$()\r\n]/.test(c)) throw new Error('Use one pipeline. Quote special characters for literal text.');
    else if (/\s/.test(c)) flush();
    else { started = true; word += c; }
  }
  check(!quote, 'Unclosed quote.');
  finish();
  return pipeline;
}

function lines(text: string) {
  return text.length ? text.replace(/\n$/, '').split('\n') : [];
}
const outputLines = (items: string[]) => items.length ? items.join('\n') + '\n' : '';

export function workspace(raw: string | null = null) {
  let cwd = '/';
  let files: Files = new Map([['/', null]]);
  if (raw !== null) {
    const value = JSON.parse(raw);
    check(Array.isArray(value?.entries) && typeof value.cwd === 'string', 'Cannot read workspace.');
    files = new Map(value.entries);
    cwd = value.cwd;
    validate(files, cwd);
  }
  return {
    snapshot: () => JSON.stringify({ cwd, entries: [...files] }),
    cwd: () => cwd,
    files: () => [...files].flatMap(([path, data]) => data === null ? [] : [{ path, data }]),
    // Execute against a copy so an invalid pipeline cannot partly change files.
    execute(command: string) {
      const next = new Map(files);
      let dir = cwd;
      const path = (name: string) => pathOf(dir, name);
      const read = (name: string) => {
        const value = next.get(path(name));
        check(typeof value === 'string', 'Expected a text file: ' + name);
        return value;
      };
      const write = (name: string, data: string, append = false) => {
        const key = path(name);
        check(next.get(parent(key)) === null, 'Missing directory: ' + parent(key));
        check(next.get(key) !== null, 'Cannot overwrite a directory.');
        next.set(key, append ? (next.get(key) ?? '') + data : data);
      };
      function run([cmd, ...args]: string[], stdin: string): string {
        const input = () => {
          let result = '';
          for (const file of args) {
            result += read(file);
            check(result.length <= MAX_TEXT, 'Input too large.');
          }
          return args.length ? result : stdin;
        };
        switch (cmd) {
          case 'help': return SHELL_HELP;
          case 'pwd': return dir + '\n';
          case 'date': return new Date().toISOString() + '\n';
          case 'cd': {
            const target = path(args[0] ?? '/');
            check(next.get(target) === null, 'Expected a directory.');
            dir = target;
            return '';
          }
          case 'ls': {
            if (['-a', '-l', '-la', '-al'].includes(args[0])) args.shift();
            const target = path(args[0] ?? '.');
            check(next.has(target), 'No such path.');
            if (next.get(target) !== null) return target + '\n';
            return outputLines([...next].flatMap(([key, data]) => key !== '/' && parent(key) === target
              ? [key.slice(key.lastIndexOf('/') + 1) + (data === null ? '/' : '')] : []).sort());
          }
          case 'mkdir': {
            const parents = args[0] === '-p';
            if (parents) args.shift();
            check(args.length === 1, 'Use mkdir [-p] directory.');
            const target = path(args[0]);
            const missing = [];
            for (let key = target; !next.has(key); key = parent(key)) missing.push(key);
            check(parents || missing.length === 1, 'Directory exists or parent missing.');
            check(!next.has(target) || next.get(target) === null, 'File exists.');
            for (const key of missing.reverse()) next.set(key, null);
            return '';
          }
          case 'touch': check(args.length === 1, 'Use touch file.'); write(args[0], '', true); return '';
          case 'cp': case 'mv': {
            check(args.length === 2, 'Expected a source and destination file.');
            const data = read(args[0]);
            write(args[1], data);
            if (cmd === 'mv' && path(args[0]) !== path(args[1])) next.delete(path(args[0]));
            return '';
          }
          case 'rm':
            check(args.length === 1 && !args[0].startsWith('-'), 'Use rm file.');
            read(args[0]); next.delete(path(args[0])); return '';
          case 'echo': return args.join(' ') + '\n';
          case 'printf': {
            const format = args.shift() ?? '';
            return format.replace(/\\[nt]|%[s%]/g, (match) =>
              match === '\\n' ? '\n' : match === '\\t' ? '\t' : match === '%%' ? '%' : args.shift() ?? '');
          }
          case 'cat': return input();
          case 'head': case 'tail': {
            const count = args[0] === '-n' ? Number(args.splice(0, 2)[1]) : 10;
            check(Number.isSafeInteger(count) && count >= 0, 'Expected a line count.');
            const items = lines(input());
            return outputLines(cmd === 'head' ? items.slice(0, count) : items.slice(Math.max(0, items.length - count)));
          }
          case 'grep': {
            const ignore = args[0] === '-i';
            if (ignore) args.shift();
            const pattern = args.shift();
            check(pattern && pattern.length <= 256, 'Expected a short search term.');
            const needle = ignore ? pattern.toLowerCase() : pattern;
            return outputLines(lines(input()).filter((line) => (ignore ? line.toLowerCase() : line).includes(needle)));
          }
          case 'sort': return outputLines(lines(input()).sort());
          case 'uniq': return outputLines(lines(input()).filter((line, i, all) => !i || line !== all[i - 1]));
          case 'wc': {
            const flag = args[0]?.startsWith('-') ? args.shift() : '';
            const data = input();
            const counts = [data.split('\n').length - 1, data.match(/\S+/g)?.length ?? 0, Array.from(data).length];
            const index = ['-l', '-w', '-m'].indexOf(flag ?? '');
            check(!flag || index >= 0, 'Use wc [-l|-w|-m].');
            return (flag ? counts[index] : counts.join(' ')) + '\n';
          }
          case 'cut': {
            const [d, delimiter, f, n] = args.splice(0, 4);
            check(d === '-d' && delimiter?.length === 1 && f === '-f' && /^\d+$/.test(n) && Number(n) > 0, 'Use cut -d , -f 2.');
            return outputLines(lines(input()).map((line) => line.split(delimiter)[Number(n) - 1] ?? ''));
          }
          default: throw new Error('Unknown command. ' + SHELL_HELP);
        }
      }
      let result = '';
      for (const { words, redirect } of parse(command.trim())) {
        result = run(words, result);
        check(result.length <= MAX_TEXT, 'Output too large.');
        if (redirect) { write(redirect.name, result, redirect.append); result = ''; }
        validate(next, dir);
      }
      files = next; cwd = dir;
      return result;
    },
  };
}
