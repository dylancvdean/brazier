// Writes the licence texts of everything a build ships: the Rust crates linked into the daemon binaries, the
// npm packages a workspace package depends on, and the native components listed beside the mobile app.
// The desktop list also holds its build tools, since the bundler does not say which packages reach the output.
//
//   node scripts/third-party-licenses.mjs desktop <out.txt>   crates + every @brazier/desktop package, as text
//   node scripts/third-party-licenses.mjs mobile <out.json>   @brazier/mobile run-time packages + native components, as JSON
//
// Components with the same licence text share one entry. Run after `pnpm install`.
import { execFileSync } from 'node:child_process';
import { existsSync, readdirSync, readFileSync, writeFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = join(dirname(fileURLToPath(import.meta.url)), '..');
// pnpm is a .cmd shim on Windows, which only a shell can start.
const run = (command, args) => execFileSync(command, args, {
  cwd: root, encoding: 'utf8', maxBuffer: 256 * 1024 * 1024, shell: process.platform === 'win32',
});
const licenceFile = /^(licen[sc]e|copying|notice|unlicense)/i;

/** The licence and notice files at the top of a package directory, joined. */
function textIn(directory) {
  if (!existsSync(directory)) return '';
  return readdirSync(directory, { withFileTypes: true }).filter((entry) => entry.isFile() && licenceFile.test(entry.name))
    .map((entry) => entry.name).sort()
    .map((name) => readFileSync(join(directory, name), 'utf8').replace(/\r\n/g, '\n').trim()).filter(Boolean).join('\n\n');
}

/** Crates the shipped binaries link, following normal dependencies only (not build or dev dependencies). */
function crates(binaries) {
  const host = run('rustc', ['-vV']).match(/^host: (\S+)/m)[1];
  const metadata = JSON.parse(run('cargo', ['metadata', '--format-version', '1', '--locked', '--filter-platform', host]));
  const packages = new Map(metadata.packages.map((item) => [item.id, item]));
  const nodes = new Map(metadata.resolve.nodes.map((node) => [node.id, node]));
  const seen = new Set();
  const queue = metadata.packages.filter((item) => binaries.includes(item.name)).map((item) => item.id);
  while (queue.length) {
    const id = queue.pop();
    if (seen.has(id)) continue;
    seen.add(id);
    for (const dep of nodes.get(id).deps) {
      if (dep.dep_kinds.some(({ kind }) => kind === null)) queue.push(dep.pkg);
    }
  }
  const members = new Set(metadata.workspace_members);
  return [...seen].filter((id) => !members.has(id)).map((id) => {
    const item = packages.get(id);
    return {
      name: item.name, version: item.version, license: item.license ?? 'see text', source: item.repository ?? '',
      // Include notices for assets that are embedded in the native executable.
      text: [textIn(dirname(item.manifest_path)), item.name === 'audiopus_sys'
        ? readFileSync(join(dirname(item.manifest_path), 'opus/COPYING'), 'utf8') : '', item.name === 'ratex-katex-fonts'
        ? ['OFL.txt', 'FONT_NOTICE.txt'].map((file) => readFileSync(join(dirname(item.manifest_path), 'fonts', file), 'utf8')).join('\n\n')
        : ''].filter(Boolean).join('\n\n'),
    };
  });
}

/** The npm packages a workspace package depends on: all of them, or only its run-time dependencies. */
function packages(filter, scope) {
  const listed = JSON.parse(run('pnpm', ['--filter', filter, 'licenses', 'list', ...(scope === 'runtime' ? ['--prod'] : []), '--json']));
  return Object.values(listed).flat().flatMap((item) => (item.paths ?? []).map((path, index) => ({
    name: item.name, version: item.versions?.[index] ?? item.versions?.[0] ?? '', license: item.license ?? 'see text',
    source: item.homepage ?? '', text: textIn(path),
  })));
}

/** Native code compiled into the mobile app that no package manager lists: licence texts kept in the repository. */
function native() {
  const directory = join(root, 'apps/mobile/third-party');
  return JSON.parse(readFileSync(join(directory, 'index.json'), 'utf8')).map((item) => ({
    name: item.name, version: '', license: item.license, source: item.source,
    text: readFileSync(join(directory, item.file), 'utf8').trim(),
  }));
}

/** One entry per distinct licence text, each with the components it covers. */
function grouped(components) {
  const groups = new Map();
  const unique = new Map(components.map((item) => [`${item.name}@${item.version}`, item]));
  for (const item of [...unique.values()].sort((a, b) => a.name.localeCompare(b.name))) {
    const text = item.text || `Licensed under ${item.license}. The package ships no licence file${item.source ? `; see ${item.source}` : ''}.`;
    const group = groups.get(text) ?? { components: [], text };
    group.components.push({ name: item.name, version: item.version, license: item.license, source: item.source });
    groups.set(text, group);
  }
  return [...groups.values()];
}

const [target, output] = process.argv.slice(2);
if (!output || (target !== 'gpui' && target !== 'desktop' && target !== 'mobile')) {
  console.error('usage: third-party-licenses.mjs gpui|desktop|mobile <output file>');
  process.exit(2);
}
const groups = grouped(target === 'gpui' ? crates(['brazier', 'brazierd', 'brazier-safety', 'brazier-input-guard']) : target === 'desktop'
  // The desktop bundler compiles devDependencies (React, KaTeX, Inter, ...) into the application, so they all count.
  ? [...crates(['brazierd', 'brazier-safety', 'brazier-input-guard']), ...packages('@brazier/desktop', 'all')]
  : [...packages('@brazier/mobile', 'runtime'), ...native()]);
const count = groups.reduce((total, group) => total + group.components.length, 0);
if (target === 'mobile') {
  writeFileSync(output, `${JSON.stringify(groups)}\n`);
} else {
  const rule = '='.repeat(78);
  writeFileSync(output, [
    `Third-party software distributed with Brazier or used to build it (${count} components).`,
    target === 'gpui' ? 'GPUI desktop' : 'Electron and Chromium notices are in LICENSES.chromium.html beside the application.',
    ...groups.map((group) => [rule, ...group.components.map((item) =>
      `${item.name} ${item.version} (${item.license})${item.source ? ` ${item.source}` : ''}`), rule, '', group.text].join('\n')),
  ].join('\n\n') + '\n');
}
console.log(`${output}: ${count} components, ${groups.length} licence texts`);
