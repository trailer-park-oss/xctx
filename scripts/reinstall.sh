#!/bin/sh
# Rebuild xctx and xctx-harness from their latest main and install both into /Applications/xctx.app.
#
# By default each repo is switched to main and fast-forwarded to origin/main first. A repo with uncommitted
# changes is never touched: the script stops and says so.
#
# Usage:
#   scripts/reinstall.sh [--no-pull] [--no-open]
#
#   --no-pull  build exactly what is checked out in both repos now (a feature branch, local changes), with no
#              git commands run
#   --no-open  install but do not launch the app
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

# Put the repo in $1 (named $2) on main, at origin/main. Refuses a repo with uncommitted changes to tracked files.
sync_main() {
    dir=$1
    name=$2
    if [ -n "$(git -C "$dir" status --porcelain --untracked-files=no)" ]; then
        echo "$name: uncommitted changes in $dir; commit or stash them, or pass --no-pull to build as is" >&2
        exit 1
    fi
    git -C "$dir" fetch --quiet origin main
    git -C "$dir" checkout --quiet main
    git -C "$dir" merge --ff-only --quiet origin/main
    echo "$name: main at $(git -C "$dir" rev-parse --short HEAD)"
}

if [ "$pull" -eq 1 ]; then
    sync_main "$XCTX_DIR" xctx
    sync_main "$HARNESS_DIR" harness
else
    echo "xctx: $(git -C "$XCTX_DIR" branch --show-current) at $(git -C "$XCTX_DIR" rev-parse --short HEAD) (not pulled)"
    echo "harness: $(git -C "$HARNESS_DIR" branch --show-current) at $(git -C "$HARNESS_DIR" rev-parse --short HEAD) (not pulled)"
fi

cd "$XCTX_DIR"
branch=$(git branch --show-current)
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
