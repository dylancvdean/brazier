#!/usr/bin/env bash
set -euo pipefail

project="$(cd "$(dirname "$0")/.." && pwd)"
output="${OUTPUT_DIR:-$project/dist}"
version="$(<"$project/version.txt")"
app="$output/Brazier Native.app"
zip="$output/BrazierNative-$version-arm64.zip"
dmg="$output/BrazierNative-macOS-arm64.dmg"
feed="$output/BrazierNative-appcast.xml"
sign_update="$project/.build/artifacts/sparkle/Sparkle/bin/sign_update"

: "${CSC_LINK:?macOS signing certificate is required}"
: "${CSC_KEY_PASSWORD:?macOS certificate password is required}"
: "${APPLE_ID:?Apple ID is required}"
: "${APPLE_APP_SPECIFIC_PASSWORD:?Apple app-specific password is required}"
: "${APPLE_TEAM_ID:?Apple team ID is required}"
: "${NATIVE_BUILD_NUMBER:?The release workflow build number is required}"

source "$project/../../scripts/apple-signing.sh"

if [[ -n "${SPARKLE_PUBLIC_KEY:-}" && -n "${SPARKLE_PRIVATE_KEY:-}" ]]; then
  export SPARKLE_PUBLIC_KEY
elif [[ -n "${SPARKLE_PUBLIC_KEY:-}${SPARKLE_PRIVATE_KEY:-}" ]]; then
  echo "Set both the native Sparkle public and private keys, or neither." >&2
  exit 1
else
  echo "::warning::Native Sparkle keys are not configured; this build has no update feed."
fi

bash "$project/scripts/bundle.sh"
sign() { codesign --force --sign "$identity" --keychain "$keychain" --timestamp --options runtime "$1"; }
sparkle="$app/Contents/Frameworks/Sparkle.framework"
version_dir="$sparkle/Versions/Current"
sign "$version_dir/Autoupdate"
sign "$version_dir/Updater.app"
for service in "$version_dir"/XPCServices/*.xpc; do
  if [[ -d "$service" ]]; then sign "$service"; fi
done
sign "$sparkle"
sign "$app/Contents/MacOS/brazierd"
codesign --force --sign "$identity" --keychain "$keychain" --timestamp --options runtime \
  --entitlements "$project/Microphone.entitlements" "$app"
codesign --verify --deep --strict "$app"

notarize() {
  xcrun notarytool submit "$1" --apple-id "$APPLE_ID" --password "$APPLE_APP_SPECIFIC_PASSWORD" \
    --team-id "$APPLE_TEAM_ID" --wait
}
ditto -c -k --keepParent "$app" "$work/notarization.zip"
notarize "$work/notarization.zip"
xcrun stapler staple "$app"
ditto -c -k --keepParent "$app" "$zip"

mkdir -p "$work/dmg"
ditto "$app" "$work/dmg/Brazier Native.app"
ln -s /Applications "$work/dmg/Applications"
hdiutil create -ov -format UDZO -volname "Brazier Native" -srcfolder "$work/dmg" "$dmg"
codesign --force --sign "$identity" --keychain "$keychain" --timestamp "$dmg"
notarize "$dmg"
xcrun stapler staple "$dmg"

if [[ -n "${SPARKLE_PRIVATE_KEY:-}" ]]; then
  signature="$(printf '%s\n' "$SPARKLE_PRIVATE_KEY" | "$sign_update" --ed-key-file - -p "$zip")"
  [[ "$signature" =~ ^[A-Za-z0-9+/]{86}==$ ]] || { echo "Sparkle did not return an EdDSA signature." >&2; exit 1; }
  size="$(stat -f %z "$zip")"
  printf '%s\n' '<?xml version="1.0" encoding="UTF-8"?>' \
    '<rss version="2.0" xmlns:sparkle="http://www.andymatuschak.org/xml-namespaces/sparkle"><channel>' \
    '<title>Brazier Native for macOS</title><item>' \
    "<title>Brazier Native $version</title>" \
    "<sparkle:version>$NATIVE_BUILD_NUMBER</sparkle:version>" \
    "<sparkle:shortVersionString>$version</sparkle:shortVersionString>" \
    '<sparkle:minimumSystemVersion>14.0</sparkle:minimumSystemVersion>' \
    "<enclosure url=\"https://github.com/dylancvdean/brazier/releases/download/v$version/$(basename "$zip")\" length=\"$size\" type=\"application/octet-stream\" sparkle:edSignature=\"$signature\"/>" \
    '</item></channel></rss>' > "$feed"
fi
