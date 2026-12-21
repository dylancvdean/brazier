#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
profile="${1:-debug}"
export BRAZIER_MAC_BUNDLE=1
export MACOSX_DEPLOYMENT_TARGET="${MACOSX_DEPLOYMENT_TARGET:-14.0}"
sparkle_dir=
if [[ "$profile" == release ]]; then
    # Pin the production verification key for local release bundles too.
    SPARKLE_PUBLIC_KEY="${SPARKLE_PUBLIC_KEY:-$(cat apps/gpui/update-key.txt)}"
    [[ "$SPARKLE_PUBLIC_KEY" =~ ^[A-Za-z0-9+/]{43}=$ ]] || { echo "Invalid Sparkle public key" >&2; exit 1; }
    sparkle_dir="$PWD/apps/gpui/dist/.sparkle"
    mkdir -p "$sparkle_dir"
    sparkle_archive="$(mktemp "$sparkle_dir/Sparkle.XXXXXXXX")"
    trap 'rm -f "$sparkle_archive"' EXIT
    curl --fail --silent --show-error --location --retry 3 --output "$sparkle_archive" \
        https://github.com/sparkle-project/Sparkle/releases/download/2.9.6/Sparkle-for-Swift-Package-Manager.zip
    printf '%s  %s\n' 8d5fb41d960b43f4a68aa14126bf62b098544ec8d191cdcc73eb14e63a8e7606 "$sparkle_archive" | shasum -a 256 -c -
    rm -rf "$sparkle_dir/Sparkle.xcframework" "$sparkle_dir/bin"
    ditto -x -k "$sparkle_archive" "$sparkle_dir"
    export BRAZIER_SPARKLE_DIR="$sparkle_dir/Sparkle.xcframework/macos-arm64_x86_64"
else
    unset BRAZIER_SPARKLE_DIR
fi
case "$profile" in
    debug) cargo build --locked -p brazier -p brazierd --features brazierd/voice -p brazier-safety ;;
    release) cargo build --locked --release -p brazier -p brazierd --features brazierd/voice -p brazier-safety ;;
    *) echo "Expected debug or release" >&2; exit 1 ;;
esac
bin="${CARGO_TARGET_DIR:-target}/$profile"
# Development builds keep their own identifier, so they install beside the
# released app and macOS remembers their permissions separately.
name="Brazier Dev"
identifier=com.brazier.gpui
if [[ "$profile" == release ]]; then
    name=Brazier
    identifier=com.brazier.desktop
fi
output="${OUTPUT_DIR:-apps/gpui/dist}"
app="$output/$name.app"
# Do not carry a framework over from a previous Sparkle-enabled build.
if [[ "$profile" == release && -d "$app/Contents/Frameworks/Sparkle.framework" ]]; then
    rm -rf "$app/Contents/Frameworks/Sparkle.framework"
    rm -f "$app/Contents/Resources/Sparkle-LICENSE"
fi
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
install -m 755 "$bin/brazier" "$bin/brazierd" "$app/Contents/MacOS/"
install -m 644 LICENSE THIRD_PARTY_NOTICES.md "$app/Contents/Resources/"
install -m 755 "$bin/brazier-safety" "$app/Contents/MacOS/"
codesign --force --sign - "$app/Contents/MacOS/brazier-safety"
if [[ "$profile" == release ]]; then
    node scripts/third-party-licenses.mjs gpui "$app/Contents/Resources/THIRD_PARTY_LICENSES.txt"
fi
version="$(awk -F '"' '/^version = / {print $2;exit}' Cargo.toml)"
cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>CFBundleName</key><string>$name</string>
<key>CFBundleDisplayName</key><string>$name</string>
<key>CFBundleExecutable</key><string>brazier</string>
<key>CFBundleIdentifier</key><string>$identifier</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleIconFile</key><string>Brazier.icns</string>
<key>CFBundleShortVersionString</key><string>${version%%-*}</string>
<key>BrazierVersion</key><string>$version</string>
<key>CFBundleVersion</key><string>${GITHUB_RUN_NUMBER:-1}</string>
<key>NSMicrophoneUsageDescription</key><string>Brazier uses your microphone when you dictate a message or start a voice call.</string>
<key>NSCameraUsageDescription</key><string>Brazier uses the camera only when you scan a pairing QR code. Frames stay on this Mac.</string>
<key>NSLocalNetworkUsageDescription</key><string>Brazier connects to paired devices and model hosts on your network.</string>
<key>NSBonjourServices</key><array><string>_brazier._tcp</string></array>
<key>NSHighResolutionCapable</key><true/>
<key>LSMinimumSystemVersion</key><string>14.0</string>
</dict></plist>
PLIST
if [[ -n "${BRAZIER_SPARKLE_DIR:-}" ]]; then
    ditto "$BRAZIER_SPARKLE_DIR/Sparkle.framework" "$app/Contents/Frameworks/Sparkle.framework"
    install -m 644 "$sparkle_dir/LICENSE" "$app/Contents/Resources/Sparkle-LICENSE"
    plutil -insert SUPublicEDKey -string "$SPARKLE_PUBLIC_KEY" "$app/Contents/Info.plist"
    plutil -insert SUFeedURL -string https://github.com/dylancvdean/brazier/releases/latest/download/Brazier-appcast.xml "$app/Contents/Info.plist"
fi
icons="$output/Brazier.iconset"
mkdir -p "$icons"
for size in 16 32 128 256 512; do
    double=$((size * 2))
    sips -z "$size" "$size" assets/brazier-logo.png --out "$icons/icon_${size}x${size}.png" >/dev/null
    sips -z "$double" "$double" assets/brazier-logo.png --out "$icons/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil --convert icns "$icons" --output "$app/Contents/Resources/Brazier.icns"
codesign --force --sign - "$app/Contents/MacOS/brazierd"
codesign --force --sign - --entitlements apps/gpui/entitlements.plist "$app"
codesign --verify --deep --strict "$app"
echo "$app"
