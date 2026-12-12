#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
profile="${1:-debug}"
case "$profile" in
    debug) cargo build --locked -p brazier -p brazierd --features brazierd/voice -p brazier-safety ;;
    release)
        if [[ -n "${BRAZIER_VERIFIED_DAEMON_DIR:-}" ]]; then
            cargo build --locked --release -p brazier
        else
            cargo build --locked --release -p brazier -p brazierd --features brazierd/voice -p brazier-safety
        fi ;;
    *) echo "Expected debug or release" >&2; exit 1 ;;
esac
bin="${CARGO_TARGET_DIR:-target}/$profile"
name="Brazier GPUI"
identifier=com.brazier.gpui
if [[ "$profile" == release ]]; then
    name=Brazier
    identifier=com.brazier.desktop
fi
app="apps/gpui/dist/$name.app"
daemons="${BRAZIER_VERIFIED_DAEMON_DIR:-$bin}"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
install -m 755 "$bin/brazier" "$daemons/brazierd" "$app/Contents/MacOS/"
install -m 644 LICENSE THIRD_PARTY_NOTICES.md "$app/Contents/Resources/"
install -m 755 "$daemons/brazier-safety" "$app/Contents/MacOS/"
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
<key>CFBundleVersion</key><string>${GITHUB_RUN_NUMBER:-1}</string>
<key>NSMicrophoneUsageDescription</key><string>Brazier uses your microphone when you dictate a message or start a voice call.</string>
<key>NSLocalNetworkUsageDescription</key><string>Brazier connects to paired devices and model hosts on your network.</string>
<key>NSHighResolutionCapable</key><true/>
</dict></plist>
PLIST
icons="apps/gpui/dist/Brazier.iconset"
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
