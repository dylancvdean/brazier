#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
profile="${1:-debug}"
case "$profile" in
    debug) cargo build --locked -p brazier -p brazierd ;;
    release) cargo build --locked --release -p brazier -p brazierd ;;
    *) echo "Expected debug or release" >&2; exit 1 ;;
esac
bin="${CARGO_TARGET_DIR:-target}/$profile"
app="apps/gpui/dist/Brazier GPUI.app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
install -m 755 "$bin/brazier" "$bin/brazierd" "$app/Contents/MacOS/"
install -m 644 LICENSE THIRD_PARTY_NOTICES.md "$app/Contents/Resources/"
version="$(awk -F '"' '/^version = / {print $2;exit}' Cargo.toml)"
cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>CFBundleName</key><string>Brazier GPUI</string>
<key>CFBundleExecutable</key><string>brazier</string>
<key>CFBundleIdentifier</key><string>com.brazier.gpui</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleIconFile</key><string>Brazier.icns</string>
<key>CFBundleShortVersionString</key><string>${version%%-*}</string>
<key>CFBundleVersion</key><string>1</string>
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
codesign --force --sign - "$app"
codesign --verify --deep --strict "$app"
echo "$app"
