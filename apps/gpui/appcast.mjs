import { verify } from 'node:crypto'
import { parseReleaseVersion } from '../../scripts/release-version.mjs'

export function nativeMigrationAppcast({ version, build }) {
  parseReleaseVersion(version)
  if (!/^[1-9][0-9]*$/.test(build)) throw new Error('Invalid Sparkle build number')
  return `<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:sparkle="http://www.andymatuschak.org/xml-namespaces/sparkle">
<channel>
  <title>Brazier Native for macOS</title>
  <item>
    <title>Move to Brazier ${version}</title>
    <sparkle:version>${build}</sparkle:version>
    <sparkle:shortVersionString>${version}</sparkle:shortVersionString>
    <sparkle:minimumSystemVersion>14.0</sparkle:minimumSystemVersion>
    <description>Brazier Native has been replaced by Brazier. Download and install the new app to continue receiving updates.</description>
    <link>https://github.com/dylancvdean/brazier/releases/download/v${version}/Brazier.dmg</link>
  </item>
</channel>
</rss>
`
}

export function appcast({ version, build, bytes, publicKey, signature }) {
  const { beta } = parseReleaseVersion(version)
  if (!/^[1-9][0-9]*$/.test(build)) throw new Error('Invalid Sparkle build number')
  // Catch mismatched CI keys before publishing an update no installed client can verify.
  const key = { kty: 'OKP', crv: 'Ed25519', x: Buffer.from(publicKey, 'base64').toString('base64url') }
  if (!/^[A-Za-z0-9+/]{86}==$/.test(signature) ||
      !verify(null, bytes, { key, format: 'jwk' }, Buffer.from(signature, 'base64'))) {
    throw new Error('Invalid Sparkle signature for the bundled public key')
  }
  const url = `https://github.com/dylancvdean/brazier/releases/download/v${version}/Brazier-${version}-arm64-mac.zip`
  return `<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:sparkle="http://www.andymatuschak.org/xml-namespaces/sparkle">
<channel>
  <title>Brazier for macOS</title>
  <item>
    <title>Brazier ${version}</title>
    <sparkle:version>${build}</sparkle:version>
    <sparkle:shortVersionString>${version}</sparkle:shortVersionString>
    ${beta == null ? '' : '<sparkle:channel>beta</sparkle:channel>'}
    <sparkle:minimumSystemVersion>14.0</sparkle:minimumSystemVersion>
    <enclosure url="${url}" length="${bytes.length}" type="application/octet-stream" sparkle:edSignature="${signature}"/>
  </item>
</channel>
</rss>
`
}
