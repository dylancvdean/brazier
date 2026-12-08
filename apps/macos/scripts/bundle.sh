#!/usr/bin/env bash
set -euo pipefail

project="$(cd "$(dirname "$0")/.." && pwd)"
root="$(cd "$project/../.." && pwd)"
configuration="${CONFIGURATION:-release}"
output="${OUTPUT_DIR:-$project/dist}"
daemon="${BRAZIER_DAEMON_PATH:-$root/target/release/brazierd}"
app="$output/Brazier Native.app"
version="$(<"$project/version.txt")"
short_version="${version%%[-+]*}"
build="${NATIVE_BUILD_NUMBER:-1}"
plist="$app/Contents/Info.plist"
plistbuddy=/usr/libexec/PlistBuddy

test -x "$daemon" || { echo "Build brazierd first or set BRAZIER_DAEMON_PATH." >&2; exit 1; }
[[ "$build" =~ ^[1-9][0-9]*$ ]] || { echo "NATIVE_BUILD_NUMBER must be a positive integer." >&2; exit 1; }
lipo "$daemon" -verify_arch arm64

swift_args=(--package-path "$project" --arch arm64 -c "$configuration")
swift build "${swift_args[@]}" -Xlinker -rpath -Xlinker @executable_path/../Frameworks
binary_path="$(swift build "${swift_args[@]}" --show-bin-path)"
sparkle="$project/.build/artifacts/sparkle/Sparkle/Sparkle.xcframework/macos-arm64_x86_64/Sparkle.framework"

mkdir -p "$output"
rm -rf "$app"
mkdir -p "$app/Contents/"{MacOS,Resources,Frameworks}
install -m 0755 "$binary_path/BrazierMac" "$app/Contents/MacOS/BrazierMac"
install -m 0755 "$daemon" "$app/Contents/MacOS/brazierd"
ditto "$sparkle" "$app/Contents/Frameworks/Sparkle.framework"
install -m 0644 "$project/Info.plist" "$plist"
install -m 0644 "$root/LICENSE" "$app/Contents/Resources/LICENSE"

math="$app/Contents/Resources/Math"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
mkdir -p "$math"
curl --fail --location --silent --show-error \
  --output "$work/katex.tgz" 'https://registry.npmjs.org/katex/-/katex-0.19.1.tgz'
printf '%s\n' '24da5a599eb2fcede2e270b99a6ff48bca816beecc95feeb84e8cccbd1bb34fd  katex.tgz' \
  | (cd "$work" && shasum -a 256 -c -)
tar -xzf "$work/katex.tgz" -C "$math" --strip-components=2 \
  package/dist/katex.min.js package/dist/katex.min.css package/dist/fonts
tar -xzf "$work/katex.tgz" -C "$math" --strip-components=1 package/LICENSE
install -m 0644 "$project/math.html" "$math/math.html"
install -m 0644 "$project/markdown.js" "$math/markdown.js"
bundle_script() {
  local package="$1" version="$2" hash="$3" entry="$4" output="$5"
  curl --fail --location --silent --show-error \
    --output "$work/$package.tgz" "https://registry.npmjs.org/$package/-/$package-$version.tgz"
  printf '%s  %s\n' "$hash" "$package.tgz" | (cd "$work" && shasum -a 256 -c -)
  tar -xOzf "$work/$package.tgz" "package/$entry" > "$math/$output"
  tar -xOzf "$work/$package.tgz" package/LICENSE > "$math/$package-LICENSE"
}
bundle_script marked 18.4.0 884ef2bbccd03318b73667dfdf2fea215bd5b9017f6eaca07ed72f302a815cfd lib/marked.umd.js marked.js
bundle_script dompurify 3.4.12 4fd255d4cd435ffc74d59b7ffa8b4a92f8e4a7fc84faf1d0f9d298cd7d741616 dist/purify.min.js purify.js

iconset="$output/Brazier.iconset"
mkdir -p "$iconset"
for size in 16 32 128 256 512; do
  sips -z "$size" "$size" "$root/assets/brazier-logo.png" --out "$iconset/icon_${size}x${size}.png" >/dev/null
  double=$((size * 2))
  sips -z "$double" "$double" "$root/assets/brazier-logo.png" --out "$iconset/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil --convert icns "$iconset" --output "$app/Contents/Resources/Brazier.icns"
rm -rf "$iconset"

"$plistbuddy" -c "Set :CFBundleShortVersionString $short_version" "$plist"
"$plistbuddy" -c "Set :CFBundleVersion $build" "$plist"
"$plistbuddy" -c "Add :BrazierVersion string $version" "$plist"
if [[ -n "${SPARKLE_PUBLIC_KEY:-}" ]]; then
  [[ "$SPARKLE_PUBLIC_KEY" =~ ^[A-Za-z0-9+/]{43}=$ ]] || { echo "Invalid Sparkle public key." >&2; exit 1; }
  "$plistbuddy" -c "Add :SUPublicEDKey string $SPARKLE_PUBLIC_KEY" "$plist"
  "$plistbuddy" -c 'Add :SUFeedURL string https://github.com/dylancvdean/brazier/releases/latest/download/BrazierNative-appcast.xml' "$plist"
fi
plutil -lint "$plist"
printf '%s\n' "$app"
