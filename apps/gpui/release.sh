#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
source scripts/apple-signing.sh
app="apps/gpui/dist/Brazier.app"
dmg="apps/gpui/dist/Brazier.dmg"
: "${SPARKLE_PRIVATE_KEY:?The bundled Sparkle updater requires a signing key}"
sign_sparkle "$app/Contents/Frameworks/Sparkle.framework"
for file in "$app/Contents/MacOS/brazierd" "$app/Contents/MacOS/brazier-safety"; do
    codesign --force --sign "$identity" --keychain "$keychain" --timestamp --options runtime "$file"
done
codesign --force --sign "$identity" --keychain "$keychain" --timestamp --options runtime --entitlements apps/gpui/entitlements.plist "$app"
codesign --verify --deep --strict "$app"
notarize() {
  xcrun notarytool submit "$1" --apple-id "$APPLE_ID" --password "$APPLE_APP_SPECIFIC_PASSWORD" \
    --team-id "$APPLE_TEAM_ID" --wait
}
ditto -c -k --keepParent "$app" "$work/notarization.zip"
notarize "$work/notarization.zip"
xcrun stapler staple "$app"
node apps/gpui/mac-update.mjs "$app" apps/gpui/dist

mkdir -p "$work/dmg"
ditto "$app" "$work/dmg/Brazier.app"
ln -s /Applications "$work/dmg/Applications"
hdiutil create -ov -format UDZO -volname "Brazier" -srcfolder "$work/dmg" "$dmg"
codesign --force --sign "$identity" --keychain "$keychain" --timestamp "$dmg"
notarize "$dmg"
xcrun stapler staple "$dmg"
