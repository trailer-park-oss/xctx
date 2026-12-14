#!/bin/sh
# Put Chromium into an app bundle: the framework, and the five helper apps Chromium starts for rendering, the
# GPU, plugins and alerts. Chromium finds them by their names and places, so those are fixed.
#
# Usage: scripts/chromium-bundle.sh <app> <xctx-helper binary> <cef dir> [sign identity] [entitlements]
#   <cef dir> is the downloaded Chromium distribution (the folder that holds "Chromium Embedded Framework.framework")
#   With a signing identity, every piece is signed inside-out; without one, the pieces are signed ad hoc.
set -eu

APP=$1
HELPER_BIN=$2
CEF_DIR=$3
IDENTITY=${4:--}
ENTITLEMENTS=${5:-}
APP_ID=${XCTX_BUNDLE_ID:-dev.xctx.app}
NAME=$(basename "$APP" .app)
EXE=$(/usr/libexec/PlistBuddy -c "Print :CFBundleExecutable" "$APP/Contents/Info.plist" 2>/dev/null || echo xctx)
FRAMEWORKS="$APP/Contents/Frameworks"
FRAMEWORK="Chromium Embedded Framework.framework"

[ -d "$CEF_DIR/$FRAMEWORK" ] || { echo "no $FRAMEWORK in $CEF_DIR" >&2; exit 1; }
[ -f "$HELPER_BIN" ] || { echo "no helper binary at $HELPER_BIN" >&2; exit 1; }

mkdir -p "$FRAMEWORKS"
rm -rf "$FRAMEWORKS/$FRAMEWORK"
ditto "$CEF_DIR/$FRAMEWORK" "$FRAMEWORKS/$FRAMEWORK"

sign() {
    if [ "$IDENTITY" = "-" ]; then
        codesign --force --sign - "$@" >/dev/null 2>&1
    else
        codesign --force --options runtime --timestamp --sign "$IDENTITY" "$@"
    fi
}

# Chromium's renderer compiles JavaScript to machine code, which the hardened runtime forbids without these.
helper_sign() {
    if [ "$IDENTITY" != "-" ] && [ -n "$ENTITLEMENTS" ]; then
        codesign --force --options runtime --timestamp --entitlements "$ENTITLEMENTS" --sign "$IDENTITY" "$1"
    else
        sign "$1"
    fi
}

for variant in "Helper (GPU):gpu" "Helper (Renderer):renderer" "Helper (Plugin):plugin" "Helper (Alerts):alerts" "Helper:"; do
    kind=${variant%%:*}
    suffix=${variant#*:}
    helper="$EXE $kind"
    dir="$FRAMEWORKS/$helper.app/Contents"
    id="$APP_ID.helper"
    [ -n "$suffix" ] && id="$id.$suffix"
    rm -rf "$FRAMEWORKS/$helper.app"
    mkdir -p "$dir/MacOS"
    cp "$HELPER_BIN" "$dir/MacOS/$helper"
    cat > "$dir/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key><string>$helper</string>
    <key>CFBundleDisplayName</key><string>$helper</string>
    <key>CFBundleIdentifier</key><string>$id</string>
    <key>CFBundleExecutable</key><string>$helper</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>0.1.0</string>
    <key>LSEnvironment</key><dict><key>MallocNanoZone</key><string>0</string></dict>
    <key>LSMinimumSystemVersion</key><string>13.0</string>
    <key>LSUIElement</key><string>1</string>
    <key>NSSupportsAutomaticGraphicsSwitching</key><true/>
</dict>
</plist>
PLIST
done

# Inside-out: the framework's own pieces were signed by Chromium's maintainers but not with our identity.
if [ "$IDENTITY" != "-" ]; then
    find "$FRAMEWORKS/$FRAMEWORK" -type f \( -name "*.dylib" -o -perm -u+x \) | while read -r f; do
        file "$f" | grep -q "Mach-O" && sign "$f"
    done
fi
sign "$FRAMEWORKS/$FRAMEWORK"
for helper in "$FRAMEWORKS"/*.app; do
    helper_sign "$helper"
done
echo "chromium: $(du -sh "$FRAMEWORKS" | cut -f1) added to $APP"
