// Only the installer formats use electron-builder. Its prepackaged input is
// a fresh directory containing native binaries and their license notices.
import { chmodSync, copyFileSync, mkdirSync, mkdtempSync, writeFileSync } from 'node:fs'
import { basename, resolve, join } from 'node:path'
import { pathToFileURL } from 'node:url'
import { binaryNames } from '../../scripts/daemon-artifact.mjs'

export function stageDesktop(root, platform) {
  if (!['win32', 'linux'].includes(platform)) throw new Error('Expected Windows or Linux')
  const windows = platform === 'win32'
  const target = windows ? 'windows-x64' : 'linux-x64'
  const stage = mkdtempSync(resolve(root, 'target/gpui-'))
  // NSIS finalization copies elevate.exe here even for a prepackaged app.
  if (windows) mkdirSync(join(stage, 'resources'))
  for (const name of [windows ? 'brazier.exe' : 'brazier', ...binaryNames(target)]) {
    const file = join(stage, name)
    copyFileSync(resolve(root, 'target/release', name), file)
    chmodSync(file, 0o755)
  }
  for (const file of ['LICENSE', 'THIRD_PARTY_NOTICES.md', 'target/THIRD_PARTY_LICENSES.txt']) {
    copyFileSync(join(root, file), join(stage, basename(file)))
  }
  return stage
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const stage = stageDesktop(process.cwd(), process.platform)
  writeFileSync(process.env.GITHUB_ENV, 'GPUI_STAGE=' + stage + '\n', { flag: 'a' })
}
