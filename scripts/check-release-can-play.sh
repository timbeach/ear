#!/usr/bin/env bash
# Fails if a normal (non-test) build of ear or ear-desk would carry the
# forbid-real-player feature, which makes the engine refuse the real player.
# Test builds get it through dev-dependencies only, which keeps it out of
# normal builds under resolver 2. This checks the manifest, the dependency
# graph, and what rustc is actually given in a release build (made in a
# scratch target folder, so target/release is left alone).
# Usage: scripts/check-release-can-play.sh
set -uo pipefail
cd "$(dirname "$0")/.."

fail=0
say() { echo "$1: $2"; [ "$1" = ok ] || fail=1; }

if grep -Eq '^[[:space:]]*resolver[[:space:]]*=[[:space:]]*"2"' Cargo.toml; then
    say ok 'Cargo.toml sets resolver = "2"'
else
    say FAIL 'Cargo.toml does not set resolver = "2"; dev-dependency features would reach normal builds'
fi

for pkg in ear ear-desk; do
    if ! tree=$(cargo tree --quiet -e no-dev,features -p "$pkg" 2>&1); then
        say FAIL "cargo tree failed for $pkg"
    elif grep -q 'forbid-real-player' <<<"$tree"; then
        say FAIL "the normal dependency graph of $pkg enables forbid-real-player"
    else
        say ok "the normal dependency graph of $pkg leaves forbid-real-player off"
    fi
done

scratch=target/release-check
# Clean only our own crates there, so rustc runs for them and shows its flags.
cargo clean --quiet --release --target-dir "$scratch" -p ear -p ear-desk 2>/dev/null || true
if ! log=$(CARGO_TARGET_DIR="$scratch" cargo build --release --workspace -v 2>&1); then
    say FAIL "cargo build --release --workspace failed (log: rerun with CARGO_TARGET_DIR=$scratch)"
else
    ours=$(grep -E 'Running `rustc --crate-name (ear|ear_cli) ' <<<"$log")
    n=$(grep -c . <<<"$ours")
    if [ "$n" -lt 3 ]; then
        say FAIL "expected rustc runs for the ear lib, ear-cli and the desk, saw $n"
    elif grep -q -- "--cfg 'feature=\"forbid-real-player\"'" <<<"$ours"; then
        say FAIL "a release build compiles the workspace with forbid-real-player"
    else
        say ok "a release build compiles all $n workspace crates without forbid-real-player"
    fi
fi

if [ "$fail" -eq 0 ]; then echo ok; else echo FAIL; fi
exit "$fail"
