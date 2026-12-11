import { createHash } from 'node:crypto'
import { chmodSync, copyFileSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'
import { pathToFileURL } from 'node:url'

export function binaryNames(target) {
  if (target === 'windows-x64') return ['brazierd.exe', 'brazier-safety.exe']
  if (target === 'macos-arm64') return ['brazierd', 'brazier-safety']
  if (target === 'linux-x64') return ['brazierd', 'brazier-safety', 'brazier-input-guard']
  throw new Error(`Unknown daemon target: ${target}`)
}
const digest = (path) => createHash('sha256').update(readFileSync(path)).digest('hex')

export function pack({ source, output, sha, target }) {
  if (!/^[a-f0-9]{40}$/.test(sha)) throw new Error('Expected an exact source commit.')
  mkdirSync(output, { recursive: true })
  const files = {}
  for (const name of binaryNames(target)) {
    copyFileSync(join(source, name), join(output, name))
    files[name] = digest(join(output, name))
  }
  writeFileSync(join(output, 'daemon-build.json'), JSON.stringify({ sha, target, files }))
}

export function verify({ directory, sha, target }) {
  const build = JSON.parse(readFileSync(join(directory, 'daemon-build.json'), 'utf8'))
  if (build.sha !== sha || build.target !== target) throw new Error('Daemon artifact does not match this release commit and platform.')
  for (const name of binaryNames(target)) {
    if (build.files[name] !== digest(join(directory, name))) throw new Error(`Daemon artifact checksum mismatch: ${name}`)
    if (target !== 'windows-x64') chmodSync(join(directory, name), 0o755)
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const [mode, directory] = process.argv.slice(2)
  const options = { sha: process.env.DAEMON_REF, target: process.env.DAEMON_TARGET }
  if (mode === 'pack') pack({ ...options, source: 'target/release', output: directory })
  else if (mode === 'verify') verify({ ...options, directory })
  else throw new Error('Usage: daemon-artifact.mjs pack|verify <directory>')
}
