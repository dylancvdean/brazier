import { test } from 'node:test'
import assert from 'node:assert/strict'
import { generateKeyPairSync, sign } from 'node:crypto'
import { appcast, nativeMigrationAppcast } from './appcast.mjs'

const { privateKey, publicKey } = generateKeyPairSync('ed25519')
const bytes = Buffer.from('test zip')
const release = {
  version: '1.2.3-beta.4', build: '56', bytes,
  publicKey: publicKey.export({ format: 'jwk' }).x,
  signature: sign(null, bytes, privateKey).toString('base64')
}

test('GPUI publishes the notarized Electron migration ZIP on the correct Sparkle channel', () => {
  const xml = appcast(release)
  assert.ok(xml.includes('<sparkle:version>56</sparkle:version>'))
  assert.ok(xml.includes('<sparkle:shortVersionString>1.2.3-beta.4</sparkle:shortVersionString>'))
  assert.ok(xml.includes('<sparkle:channel>beta</sparkle:channel>'))
  assert.ok(xml.includes('/v1.2.3-beta.4/Brazier-1.2.3-beta.4-arm64-mac.zip" length="8"'))
  assert.ok(xml.includes(`sparkle:edSignature="${release.signature}"`))
  assert.ok(!appcast({ ...release, version: '1.2.3' }).includes('sparkle:channel'))
})

test('refuse invalid builds and signatures for other keys or archives', () => {
  assert.throws(() => appcast({ ...release, build: '0' }))
  assert.throws(() => appcast({ ...release, version: 'foo' }))
  assert.throws(() => appcast({ ...release, bytes: Buffer.from('other zip') }))
  assert.throws(() => appcast({ ...release, publicKey: Buffer.alloc(32).toString('base64') }))
})

test('Native clients see a link to the GPUI DMG without a cross-bundle install', () => {
  const xml = nativeMigrationAppcast(release)
  assert.match(xml, /<sparkle:version>56<\/sparkle:version>/)
  assert.match(xml, /<link>https:\/\/github\.com\/dylancvdean\/brazier\/releases\/download\/v1\.2\.3-beta\.4\/Brazier\.dmg<\/link>/)
  assert.doesNotMatch(xml, /<enclosure|<sparkle:channel>/)
  assert.throws(() => nativeMigrationAppcast({ ...release, build: '0' }))
})
