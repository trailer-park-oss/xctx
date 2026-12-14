#!/bin/sh
# Rebuild xctx from the branch checked out in the xctx repo (not origin/main),
# build the local xctx-harness working tree, and install both into /Applications/xctx.app.
#
# Usage:
#   scripts/reinstall.sh [--no-pull] [--no-open]
#
# Overrides: XCTX_DIR, HARNESS_DIR, INSTALL_APP
set -eu

XCTX_DIR="${XCTX_DIR:-$(CDPATH= cd "$(dirname "$0")/.." && pwd)}"
HARNESS_DIR="${HARNESS_DIR:-$(CDPATH= cd "$XCTX_DIR/../xctx-harness" && pwd)}"
INSTALL_APP="${INSTALL_APP:-/Applications/xctx.app}"

pull=1
open_app=1
for arg in "$@"; do
    case "$arg" in
        --no-pull) pull=0 ;;
        --no-open) open_app=0 ;;
        *)
            echo "usage: $0 [--no-pull] [--no-open]" >&2
            exit 2
            ;;
    esac
done

[ -d "$XCTX_DIR/.git" ] || {
    echo "xctx repo not found: $XCTX_DIR" >&2
    exit 1
}
[ -f "$HARNESS_DIR/Cargo.toml" ] || {
    echo "harness repo not found: $HARNESS_DIR" >&2
    exit 1
}

cd "$XCTX_DIR"
branch=$(git branch --show-current)
[ -n "$branch" ] || {
    echo "xctx is in detached HEAD; check out your branch first" >&2
    exit 1
}
echo "xctx: $branch at $(git rev-parse --short HEAD) ($XCTX_DIR)"

if [ "$pull" -eq 1 ]; then
    git pull --ff-only
    echo "xctx: now $(git rev-parse --short HEAD)"
fi

mise run build
mise run tools

echo "harness: building $HARNESS_DIR"
(cd "$HARNESS_DIR" && cargo build --release --locked -p harness)
mkdir -p "$XCTX_DIR/shell/bin"
install -m 755 "$HARNESS_DIR/target/release/harness" "$XCTX_DIR/shell/bin/harness"
rev=$(git -C "$HARNESS_DIR" rev-parse HEAD)
if [ -n "$(git -C "$HARNESS_DIR" status --porcelain)" ]; then
    rev="${rev}-dirty"
fi
printf '%s\n' "$rev" >"$XCTX_DIR/shell/bin/.harness.rev"
echo "harness: installed ($rev)"

# Run the bundle script directly. `mise run bundle` depends on `harness`, which
# checks out xctx-harness main and would replace the binary just installed.
sh mise-tasks/bundle

if pgrep -x xctx >/dev/null 2>&1; then
    echo "quitting xctx"
    osascript -e 'tell application "xctx" to quit' || true
    i=0
    while pgrep -x xctx >/dev/null 2>&1 && [ "$i" -lt 30 ]; do
        sleep 0.2
        i=$((i + 1))
    done
    if pgrep -x xctx >/dev/null 2>&1; then
        echo "xctx did not quit; killing it" >&2
        killall xctx || true
        sleep 0.5
    fi
fi

rm -rf "$INSTALL_APP"
ditto "$XCTX_DIR/xctx.app" "$INSTALL_APP"
echo "installed $INSTALL_APP"
echo "  xctx    $branch $(git rev-parse --short HEAD)"
echo "  harness $rev"

if [ "$open_app" -eq 1 ]; then
    open "$INSTALL_APP"
fi
