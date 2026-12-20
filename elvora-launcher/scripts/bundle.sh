#!/bin/sh
# Builds Elvora.app: the SwiftUI launcher, its fonts, texts and phone page, the WebRTC
# frameworks, and the Rust programs built into the launcher: the unlock helper, the conversion
# backend, the ARCANE engine, the original Elvora: Open Road title, the Xbox preflight and the
# KRYPTA CLI. No engine toolkit is required to boot; set
# ELVORA_TOOLKIT (or CONCORDIA_TOOLKIT) to a toolkit folder to carry one inside the app for unlocking games.
#
#     scripts/bundle.sh [output/Elvora.app]
set -eu

root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"
. "$root/scripts/release-version.sh"
# Reject an explicitly supplied unsafe version before the numeric fallback below can
# turn it into 0.1.0 and make the bad value look accepted.
if [ -n "${ELVORA_VERSION:-}" ] && ! is_safe_version_token "$ELVORA_VERSION"; then
    echo "version '$ELVORA_VERSION' is not a safe bundle version" >&2
    exit 2
fi
if [ -n "${CONCORDIA_VERSION:-}" ] && ! is_safe_version_token "$CONCORDIA_VERSION"; then
    echo "version '$CONCORDIA_VERSION' is not a safe bundle version" >&2
    exit 2
fi
configuration="${CONFIGURATION:-release}"
app="${1:-$root/dist/Elvora.app}"
version="${ELVORA_VERSION:-${CONCORDIA_VERSION:-$(git describe --tags --always 2>/dev/null | sed 's/^v//')}}"
# A commit hash is not a bundle version; use a numeric fallback until a tag exists.
case "$version" in
    [0-9]*.[0-9]*) ;;
    *) version="0.1.0" ;;
esac
if ! is_safe_version_token "$version"; then
    echo "version '$version' is not a safe bundle version" >&2
    exit 2
fi

"$root/scripts/build-rust.sh" >/dev/null
astrix="$root/rust/target/release/libelvora_astrix.a"
[ -f "$astrix" ] || { echo "the Rust ASTRIX Vision engine library was not built" >&2; exit 1; }
swift build -c "$configuration" --product Elvora
swift build -c "$configuration" --product elvora-cli
swift build -c "$configuration" --product elvora-tool
products="$(swift build -c "$configuration" --show-bin-path | tail -1)"
helper="$root/rust/target/release/elvora-unlocker"
[ -x "$helper" ] || { echo "the Rust unlock helper was not built" >&2; exit 1; }
backend="$root/rust/target/release/elvora-backend"
[ -x "$backend" ] || { echo "the Rust conversion backend was not built" >&2; exit 1; }
engine="$root/rust/target/release/arcane"
[ -x "$engine" ] || { echo "the ARCANE engine was not built" >&2; exit 1; }
openroad="$root/rust/target/release/elvora-openroad"
[ -x "$openroad" ] || { echo "the Elvora: Open Road title was not built" >&2; exit 1; }
xbox="$root/rust/target/release/xbox-compat"
[ -x "$xbox" ] || { echo "the Xbox preflight was not built" >&2; exit 1; }
krypta="$root/rust/target/release/krypta"
[ -x "$krypta" ] || { echo "the KRYPTA CLI was not built" >&2; exit 1; }

rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources" "$app/Contents/Frameworks"
cp "$products/Elvora" "$app/Contents/MacOS/Elvora"
# The app's executable is `Elvora`; macOS compares names case-insensitively, so a public `elvora`
# beside it would be the same path. The command line lives under Resources/cli and a small wrapper
# gives it the public name, carrying ELVORA_APP so it can find the app bundle's toolkit and version.
mkdir -p "$app/Contents/Resources/cli"
cp "$products/elvora-cli" "$app/Contents/Resources/cli/elvora-cli"
cp "$products/elvora-tool" "$app/Contents/Resources/cli/elvora-tool"
chmod +x "$app/Contents/Resources/cli/elvora-cli" "$app/Contents/Resources/cli/elvora-tool"
mkdir -p "$app/Contents/Resources/cli/bin"
cat > "$app/Contents/Resources/cli/bin/elvora" <<'CLI'
#!/bin/sh
app="$(cd "$(dirname "$0")/../../../.." && pwd)"
ELVORA_APP="$app" exec "$app/Contents/Resources/cli/elvora-cli" "$@"
CLI
cat > "$app/Contents/Resources/cli/bin/elvora-tool" <<'CLI'
#!/bin/sh
app="$(cd "$(dirname "$0")/../../../.." && pwd)"
ELVORA_APP="$app" exec "$app/Contents/Resources/cli/elvora-tool" "$@"
CLI
chmod +x "$app/Contents/Resources/cli/bin/elvora" "$app/Contents/Resources/cli/bin/elvora-tool"
cp "$helper" "$app/Contents/Resources/elvora-unlocker"
cp "$backend" "$app/Contents/Resources/elvora-backend"
cp "$engine" "$app/Contents/Resources/arcane"
cp "$openroad" "$app/Contents/Resources/elvora-openroad"
# The built-in Rust title is a real .app so NSWorkspace returns an NSRunningApplication and the
# launcher's start, stop, front and exit lifecycle works without its own special case.
openroad_app="$app/Contents/Resources/Elvora Open Road.app"
mkdir -p "$openroad_app/Contents/MacOS"
cp "$openroad" "$openroad_app/Contents/MacOS/elvora-openroad"
chmod +x "$openroad_app/Contents/MacOS/elvora-openroad"
cat > "$openroad_app/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key><string>Elvora: Open Road</string>
    <key>CFBundleDisplayName</key><string>Elvora: Open Road</string>
    <key>CFBundleIdentifier</key><string>org.elvora.openroad</string>
    <key>CFBundleExecutable</key><string>elvora-openroad</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
    <key>CFBundleShortVersionString</key><string>1.0</string>
    <key>CFBundleVersion</key><string>1.0</string>
    <key>LSMinimumSystemVersion</key><string>14.0</string>
    <key>NSHighResolutionCapable</key><true/>
    <key>NSPrincipalClass</key><string>NSApplication</string>
</dict>
</plist>
PLIST
cp "$xbox" "$app/Contents/Resources/xbox-compat"
cp "$krypta" "$app/Contents/Resources/krypta"
chmod +x "$app/Contents/Resources/elvora-unlocker" "$app/Contents/Resources/elvora-backend" \
    "$app/Contents/Resources/arcane" "$app/Contents/Resources/elvora-openroad" \
    "$app/Contents/Resources/xbox-compat" "$app/Contents/Resources/krypta"
cat > "$app/Contents/Resources/cli/bin/krypta" <<'CLI'
#!/bin/sh
app="$(cd "$(dirname "$0")/../../../.." && pwd)"
exec "$app/Contents/Resources/krypta" "$@"
CLI
chmod +x "$app/Contents/Resources/cli/bin/krypta"

# WebRTC for party voice and LiveKit's renamed WebRTC + Rust helper for the optional media
# server. They sit beside the executable in the build; the app carries them in Frameworks.
for folder in "$products" "$products/PackageFrameworks"; do
    [ -d "$folder" ] || continue
    for framework in "$folder"/*.framework; do
        [ -d "$framework" ] || continue
        ditto "$framework" "$app/Contents/Frameworks/$(basename "$framework")"
    done
done
for name in WebRTC LiveKitWebRTC RustLiveKitUniFFI; do
    [ -d "$app/Contents/Frameworks/$name.framework" ] ||
        { echo "$name.framework was not found in $products" >&2; exit 1; }
done
if ! otool -l "$app/Contents/MacOS/Elvora" | grep -q "@executable_path/../Frameworks"; then
    install_name_tool -add_rpath "@executable_path/../Frameworks" "$app/Contents/MacOS/Elvora"
fi

cp -R "$root/Fonts" "$app/Contents/Resources/fonts"
cp -R "$root/l10n" "$app/Contents/Resources/l10n"
mkdir -p "$app/Contents/Resources/browser-pad"
cp "$root/BrowserPad/index.html" "$app/Contents/Resources/browser-pad/index.html"
cp "$root/../LICENSE" "$app/Contents/Resources/LICENSE"
cp "$root/THIRD_PARTY_NOTICES.md" "$app/Contents/Resources/THIRD_PARTY_NOTICES.md"
cp -R "$root/THIRD_PARTY_LICENSES" "$app/Contents/Resources/THIRD_PARTY_LICENSES"

scratch="$(mktemp -d)"
trap 'rm -rf "$scratch"' EXIT
[ -f "$root/Assets/ElvoraIcon.png" ] || { echo "missing Assets/ElvoraIcon.png" >&2; exit 1; }
cp "$root/Assets/ElvoraIcon.png" "$scratch/icon.png"
mkdir "$scratch/AppIcon.iconset"
for size in 16 32 128 256 512; do
    sips -z "$size" "$size" "$scratch/icon.png" --out "$scratch/AppIcon.iconset/icon_${size}x${size}.png" >/dev/null
    sips -z "$((size * 2))" "$((size * 2))" "$scratch/icon.png" --out "$scratch/AppIcon.iconset/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns "$scratch/AppIcon.iconset" -o "$app/Contents/Resources/AppIcon.icns"

toolkit="${ELVORA_TOOLKIT:-${CONCORDIA_TOOLKIT:-}}"
if [ -n "$toolkit" ]; then
    [ -x "$toolkit/relinker" ] || { echo "ELVORA_TOOLKIT has no relinker: $toolkit" >&2; exit 1; }
    mkdir -p "$app/Contents/Resources/toolkit"
    ditto "$toolkit" "$app/Contents/Resources/toolkit"
fi

cat > "$app/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key><string>Elvora</string>
    <key>CFBundleDisplayName</key><string>Elvora</string>
    <key>CFBundleIdentifier</key><string>org.elvora.launcher</string>
    <key>CFBundleExecutable</key><string>Elvora</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleIconFile</key><string>AppIcon</string>
    <key>CFBundleShortVersionString</key><string>$version</string>
    <key>CFBundleVersion</key><string>$version</string>
    <key>LSMinimumSystemVersion</key><string>14.0</string>
    <key>LSApplicationCategoryType</key><string>public.app-category.games</string>
    <key>NSHumanReadableCopyright</key><string>© 2026 Credo. All rights reserved. Source-available; see LICENSE.</string>
    <key>NSHighResolutionCapable</key><true/>
    <key>NSSupportsAutomaticGraphicsSwitching</key><true/>
    <key>GCSupportsControllerUserInteraction</key><true/>
    <key>NSMicrophoneUsageDescription</key><string>Elvora uses your microphone only while you record a clip.</string>
    <key>NSAppleEventsUsageDescription</key><string>Elvora asks Spotify and Music what is playing and sends them play, pause, next and previous for the Now playing card in the menu over a game.</string>
    <key>NSLocalNetworkUsageDescription</key><string>Elvora finds your phone on this network so it can be used as a controller.</string>
    <key>NSBonjourServices</key><array><string>_elvora-remote._tcp</string></array>
    <key>CFBundleURLTypes</key>
    <array>
        <dict>
            <key>CFBundleURLName</key><string>Elvora link</string>
            <key>CFBundleURLSchemes</key><array><string>elvora</string></array>
        </dict>
    </array>
    <key>CFBundleDocumentTypes</key>
    <array>
        <dict>
            <key>CFBundleTypeName</key><string>Folder</string>
            <key>CFBundleTypeRole</key><string>Viewer</string>
            <key>LSHandlerRank</key><string>Alternate</string>
            <key>LSItemContentTypes</key><array><string>public.folder</string></array>
        </dict>
    </array>
</dict>
</plist>
EOF

codesign --force --deep --sign - --entitlements "$root/Elvora.entitlements" "$app"
echo "$app"
