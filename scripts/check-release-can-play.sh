#!/usr/bin/env bash
# Fails if a normal (non-test) build of ear or ear-desk would carry the
# forbid-real-player feature, which makes the engine refuse the real player.
# Test builds get it through dev-dependencies only; this checks that it
# stays there. Usage: scripts/check-release-can-play.sh
set -euo pipefail
cd "$(dirname "$0")/.."

status=0
for pkg in ear ear-desk; do
    # no-dev: the dependency graph of a normal build, dev-dependencies left out.
    if tree=$(cargo tree --quiet -e no-dev,features -p "$pkg"); then :; else
        echo "FAIL: cargo tree failed for $pkg" >&2
        exit 2
    fi
    if grep -q 'forbid-real-player' <<<"$tree"; then
        echo "FAIL: a normal build of $pkg enables forbid-real-player; it could not play:" >&2
        grep 'forbid-real-player' <<<"$tree" >&2
        status=1
    else
        echo "ok: a normal build of $pkg does not enable forbid-real-player"
    fi
done
exit $status
