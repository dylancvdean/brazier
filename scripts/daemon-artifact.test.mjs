import assert from 'node:assert/strict'
import { mkdirSync, mkdtempSync, readdirSync, writeFileSync, statSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import test from 'node:test'
import { binaryNames, pack, verify } from './daemon-artifact.mjs'

test('artifact verifies platform and exact source, preserves executables, and rejects corruption', () => {
  const source = mkdtempSync(join(tmpdir(), 'daemon-source-'))
  const output = mkdtempSync(join(tmpdir(), 'daemon-artifact-'))
  const sha = 'a'.repeat(40), target = 'macos-arm64'
  for (const name of binaryNames(target)) writeFileSync(join(source, name), name)
  pack({ source, output, sha, target })
  verify({ directory: output, sha, target })
  if (process.platform !== 'win32') assert.equal(statSync(join(output, 'brazierd')).mode & 0o777, 0o755)
  assert.throws(() => verify({ directory: output, sha: 'b'.repeat(40), target }), /does not match/)
  assert.throws(() => verify({ directory: output, sha, target: 'windows-x64' }), /does not match/)
  writeFileSync(join(output, 'brazierd'), 'corrupted')
  assert.throws(() => verify({ directory: output, sha, target }), /checksum mismatch/)
})

import { stageDesktop } from '../apps/gpui/stage.mjs'

for (const [platform, binaries] of Object.entries({
  linux: ['brazier', 'brazierd', 'brazier-safety', 'brazier-input-guard'],
  win32: ['brazier.exe', 'brazierd.exe', 'brazier-safety.exe'],
})) {
  test(platform + ' installer stages only the GPUI application, helpers and licenses', () => {
    const root = mkdtempSync(join(tmpdir(), 'gpui staging '))
    const release = join(root, 'target/release')
    mkdirSync(release, { recursive: true })
    for (const file of [...binaries, 'electron', 'app.asar']) writeFileSync(join(release, file), file)
    const licenses = ['LICENSE', 'THIRD_PARTY_NOTICES.md']
    for (const file of licenses) writeFileSync(join(root, file), file)
    assert.throws(() => stageDesktop(root, platform), /THIRD_PARTY_LICENSES/)
    writeFileSync(join(root, 'target/THIRD_PARTY_LICENSES.txt'), 'licenses')
    const stage = stageDesktop(root, platform)
    const expected = [...binaries, ...licenses, 'THIRD_PARTY_LICENSES.txt']
    if (platform === 'win32') {
      expected.push('resources')
      const helper = join(stage, 'resources/elevate.exe')
      writeFileSync(helper, 'NSIS helper')
      assert.deepEqual(readdirSync(join(stage, 'resources')), ['elevate.exe'])
    }
    assert.deepEqual(readdirSync(stage).sort(), expected.sort())
  })
}
