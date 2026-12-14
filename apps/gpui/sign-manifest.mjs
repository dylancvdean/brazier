// Sign the version and both package digests as a single immutable update record.
import { createHash, createPrivateKey, sign, verify } from 'node:crypto'
import { existsSync, readFileSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'

// RFC 8410 PKCS#8 DER prefix for a raw 32-byte Ed25519 private key seed.
const ED25519_PKCS8_PREFIX = Buffer.from('302e020100300506032b657004220420', 'hex')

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
const rawKey = Buffer.from((process.env.SPARKLE_PRIVATE_KEY ?? '').trim(), 'base64')
if (rawKey.length !== 32) {
  throw new Error(`Expected a 32-byte base64 Ed25519 seed in SPARKLE_PRIVATE_KEY, got ${rawKey.length} bytes`)
}
const privateKey = createPrivateKey({
  key: Buffer.concat([ED25519_PKCS8_PREFIX, rawKey]),
  format: 'der',
  type: 'pkcs8',
})
const signature = sign(null, Buffer.from(manifest), privateKey).toString('base64')
const key = readFileSync(new URL('update-key.txt', import.meta.url), 'utf8')
const jwk = { kty: 'OKP', crv: 'Ed25519', x: Buffer.from(key, 'base64').toString('base64url') }
if (!verify(null, Buffer.from(manifest), { key: jwk, format: 'jwk' }, Buffer.from(signature, 'base64'))) {
  throw new Error('Update signing key does not match the bundled public key')
}
writeFileSync(path + '.sig', signature)
