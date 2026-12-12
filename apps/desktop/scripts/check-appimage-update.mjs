import assert from 'node:assert/strict'
import { createHash } from 'node:crypto'
import { readFileSync } from 'node:fs'
import { findFile, parseUpdateInfo, resolveFiles } from 'electron-updater/out/providers/Provider.js'

// Exercise the same manifest parser and file selection as the shipped Linux
// Electron client. Keep electron-builder's embedded block map for delta updates.
export function checkAppImageUpdate(version, manifest, image) {
  const base = new URL(`https://github.com/dylancvdean/brazier/releases/download/v${version}/`)
  const info = parseUpdateInfo(manifest, 'latest-linux.yml', new URL('latest-linux.yml', base))
  assert.equal(info.version, version, 'Wrong Linux update version')
  const file = findFile(resolveFiles(info, base), 'AppImage', ['rpm', 'deb', 'pacman'])
  assert.equal(file?.url.href, new URL('Brazier.AppImage', base).href, 'Wrong AppImage URL')
  assert.equal(file.info.size, image.length, 'Wrong AppImage size')
  assert.equal(file.info.sha512, createHash('sha512').update(image).digest('base64'), 'Wrong AppImage SHA-512')
  const blockMapSize = image.readUInt32BE(image.length - 4)
  assert.ok(blockMapSize > 0 && blockMapSize < image.length - 4, 'Invalid embedded block map size')
  assert.equal(file.info.blockMapSize, blockMapSize, 'Wrong AppImage block map size')
}

if (import.meta.main) {
  const { version } = JSON.parse(readFileSync(new URL('../../../package.json', import.meta.url), 'utf8'))
  checkAppImageUpdate(
    version,
    readFileSync(new URL('../dist/latest-linux.yml', import.meta.url), 'utf8'),
    readFileSync(new URL('../dist/Brazier.AppImage', import.meta.url))
  )
}
