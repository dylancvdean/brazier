#!/usr/bin/env bash
# Source after checking signing credentials. Owns the temporary keychain until exit.
work="$(mktemp -d)"
chmod 700 "$work"
keychain="$work/BrazierNative.keychain-db"
keychain_password="$(openssl rand -hex 24)"
original_keychains=()
while IFS= read -r line; do
  line="${line#"${line%%[![:space:]]*}"}"
  original_keychains+=("${line//\"/}")
done < <(security list-keychains -d user)
cleanup() {
  security list-keychains -d user -s "${original_keychains[@]}" >/dev/null 2>&1 || true
  security delete-keychain "$keychain" >/dev/null 2>&1 || true
  rm -rf "$work"
}
trap cleanup EXIT
printf '%s' "$CSC_LINK" | /usr/bin/base64 -D > "$work/certificate.p12"
security create-keychain -p "$keychain_password" "$keychain"
security set-keychain-settings -lut 21600 "$keychain"
security unlock-keychain -p "$keychain_password" "$keychain"
# codesign resolves identities through the user search list, even with --keychain.
security list-keychains -d user -s "$keychain" "${original_keychains[@]}"
security import "$work/certificate.p12" -k "$keychain" -P "$CSC_KEY_PASSWORD" -T /usr/bin/codesign
security set-key-partition-list -S apple-tool:,apple: -s -k "$keychain_password" "$keychain" >/dev/null
identity="$(security find-identity -v -p codesigning "$keychain" | awk '/Developer ID Application/ && !id { id=$2 } END { print id }')"
test -n "$identity"

sign_sparkle() {
  local framework="$1" component
  local current="$framework/Versions/Current"
  for component in "$current/Autoupdate" "$current/Updater.app" "$current"/XPCServices/*.xpc "$framework"; do
    [[ -e "$component" ]] || { echo "Missing Sparkle component $component" >&2; return 1; }
    codesign --force --sign "$identity" --keychain "$keychain" --timestamp --options runtime "$component"
  done
}
