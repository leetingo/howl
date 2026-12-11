#!/bin/sh
# Prints the jitter case table, the link runs and the howl-audio test results
# for the jitter.rs of each git revision given, or of the working tree when
# none is given. Each runs in a copy of the tree in a temp dir, with the
# working tree's tests, so an edit saved meanwhile stays as it is.
# Usage: crates/howl-audio/jitter-table.sh [REVISION...]
set -eu
crate=$(cd "$(dirname "$0")" && pwd)
root=$(git -C "$crate" rev-parse --show-toplevel)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
git -C "$root" archive HEAD | tar -x -C "$tmp"
cp -R "$crate/." "$tmp/crates/howl-audio"
src=$tmp/crates/howl-audio/src/jitter.rs
# A target dir of its own: cargo judges a build fresh by file times, so a
# copy built into the tree's would stand in for the tree's own build.
export CARGO_TARGET_DIR="$root/target/jitter-table"
cd "$tmp"
for rev in "${@:-}"; do
  case $rev in
  '') cp "$crate/src/jitter.rs" "$src" ;;
  *) git -C "$root" show "$rev:crates/howl-audio/src/jitter.rs" >"$src" ;;
  esac
  # The table is a child of the jitter module, so it sees a restart.
  rg -q 'mod cases;' "$src" ||
    printf '\n#[cfg(test)]\n#[path = "jitter_cases.rs"]\nmod cases;\n' >>"$src"
  echo "== ${rev:-working tree}"
  cargo test -q -j 4 -p howl-audio --lib cases -- --ignored --nocapture | rg '^\|'
  cargo test -q -j 4 -p howl-audio --test audio the_delay -- --nocapture --test-threads 1 2>&1 |
    rg -o 'SIM .*|panicked.*' || true
  cargo test -q -j 4 -p howl-audio 2>&1 | rg '^test result|^test .* FAILED|panicked' || true
done
