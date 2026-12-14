#!/bin/sh
# Build xctx with Chromium and assemble target/debug/xctx-dev.app, the bundle it must run from, then run it.
#
#   scripts/chromium-dev.sh [--no-run]
#
# The first build downloads Chromium (about 360 MB) into $CEF_PATH (default ~/.cache/xctx/cef) and builds the
# CEF wrapper, which needs cmake and ninja; later builds reuse both.
set -eu
cd "$(dirname "$0")/.."

export CEF_PATH="${CEF_PATH:-$HOME/.cache/xctx/cef}"
cargo build -p xctx --no-default-features --features chromium -p xctx-chromium

APP=target/debug/xctx-dev.app
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp target/debug/xctx "$APP/Contents/MacOS/xctx"
ln -s "$(pwd)/shell" "$APP/Contents/Resources/shell"
cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key><string>xctx</string>
    <key>CFBundleIdentifier</key><string>dev.xctx.app</string>
    <key>CFBundleExecutable</key><string>xctx</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>LSEnvironment</key><dict><key>MallocNanoZone</key><string>0</string></dict>
    <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
PLIST
CEF_DIR=$(find "$CEF_PATH" -maxdepth 2 -type d -name "cef_macos_*" | head -1)
sh scripts/chromium-bundle.sh "$APP" target/debug/xctx-helper "$CEF_DIR"
codesign --force --sign - "$APP" >/dev/null 2>&1 || true
echo "built $APP"
[ "${1:-}" = "--no-run" ] || exec "$APP/Contents/MacOS/xctx"
