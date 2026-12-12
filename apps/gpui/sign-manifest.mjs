// Sign the version and both package digests as a single immutable update record.
import { execFileSync } from 'node:child_process'
import { createHash, verify } from 'node:crypto'
import { existsSync, readFileSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'

const dir = process.argv[2]
const { version } = JSON.parse(readFileSync(new URL('../../package.json', import.meta.url)))
const sha512 = {}
for (const name of ['Brazier.AppImage', 'Brazier-Setup.exe']) {
  const path = join(dir, name)
  if (name.endsWith('.exe') && !existsSync(path)) continue
  sha512[name] = createHash('sha512').update(readFileSync(path)).digest('hex')
}
const manifest = JSON.stringify({
  frontend: 'gpui', version, windows_signed: process.env.WINDOWS_SIGNED === 'true', sha512
})
const path = join(dir, 'gpui.json')
writeFileSync(path, manifest)
const signer = fileURLToPath(new URL('../macos/.build/artifacts/sparkle/Sparkle/bin/sign_update', import.meta.url))
const signature = execFileSync(signer, ['--ed-key-file', '-', '-p', path], {
  input: process.env.SPARKLE_PRIVATE_KEY.trim() + '\n', encoding: 'utf8'
}).trim()
const key = readFileSync(new URL('update-key.txt', import.meta.url), 'utf8')
const jwk = { kty: 'OKP', crv: 'Ed25519', x: Buffer.from(key, 'base64').toString('base64url') }
if (!verify(null, Buffer.from(manifest), { key: jwk, format: 'jwk' }, Buffer.from(signature, 'base64'))) {
  throw new Error('Update signing key does not match the bundled public key')
}
writeFileSync(path + '.sig', signature)
