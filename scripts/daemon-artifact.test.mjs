import assert from 'node:assert/strict'
import { mkdtempSync, writeFileSync, statSync } from 'node:fs'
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
