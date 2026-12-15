// Existing Electron installations discover the GPUI app via electron-updater.
// GPUI uses the same ZIP for Sparkle. SwiftUI migrates through a download link.
import { execFileSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import { readFileSync, writeFileSync } from 'node:fs'
import { basename, join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { parseReleaseVersion } from '../../scripts/release-version.mjs'
import { appcast, nativeMigrationAppcast } from './appcast.mjs'

const [app, output] = process.argv.slice(2)
const root = fileURLToPath(new URL('../../package.json', import.meta.url))
const { version } = JSON.parse(readFileSync(root, 'utf8'))
parseReleaseVersion(version)
const plist = join(app, 'Contents/Info.plist')
const field = key => execFileSync('plutil', ['-extract', key, 'raw', plist], { encoding: 'utf8' }).trim()
if (basename(app) !== 'Brazier.app' || field('CFBundleName') !== 'Brazier' ||
    field('CFBundleDisplayName') !== 'Brazier' || field('CFBundleIdentifier') !== 'com.brazier.desktop' ||
    field('CFBundleShortVersionString') !== version.split('-')[0] || field('BrazierVersion') !== version) {
  throw new Error('Expected the GPUI release app for this version')
}
const build = field('CFBundleVersion')

const run = (cmd, args) => execFileSync(cmd, args, { stdio: 'inherit' })
run('codesign', ['--verify', '--deep', '--strict', app])
run('xcrun', ['stapler', 'validate', app])
const name = `Brazier-${version}-arm64-mac.zip`
const archive = join(output, name)
run('ditto', ['-c', '-k', '--keepParent', app, archive])
const bytes = readFileSync(archive)
const digest = createHash('sha512').update(bytes).digest('base64')
writeFileSync(join(output, 'latest-mac.yml'), `version: ${version}
files:
  - url: ${name}
    sha512: ${digest}
    size: ${bytes.length}
path: ${name}
sha512: ${digest}
releaseDate: '${new Date().toISOString()}'
`)
writeFileSync(join(output, 'BrazierNative-appcast.xml'), nativeMigrationAppcast({ version, build }))

if (process.env.SPARKLE_PRIVATE_KEY) {
  const signer = fileURLToPath(new URL('../macos/.build/artifacts/sparkle/Sparkle/bin/sign_update', import.meta.url))
  const signature = execFileSync(signer, ['--ed-key-file', '-', '-p', archive], {
    input: process.env.SPARKLE_PRIVATE_KEY.trim() + '\n', encoding: 'utf8'
  }).trim()
  const xml = appcast({
    version, build, publicKey: field('SUPublicEDKey'), bytes, signature
  })
  writeFileSync(join(output, 'Brazier-appcast.xml'), xml)
}
