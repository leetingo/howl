#!/usr/bin/env bash
# Cross-version check of two refs, a release step: every run must pass.
#
#   scripts/compat-e2e.sh <old-ref> <new-ref>
#
# For a release, <old-ref> is each released tag in the window of <new-ref>
# (its RELEASES, from MIN_PEER_REV on) and <new-ref> is the release
# commit, e.g. `scripts/compat-e2e.sh v0.1.0 HEAD`. Both refs must have
# crates/howl-proto/src/rev.rs: refs before 0.1.0 have no frozen
# handshake, and no build of the window talks to them. It needs git,
# cargo and rg, and builds two refs in debug: minutes on a cold cache.
#
# Runs, each on its own fresh server on 127.0.0.1:
#   1. old-server: the old ref's howl-server; one new and one old howl-client.
#   2. new-server: the new ref's howl-server; one new and one old howl-client.
# In each run the first client joins with the admin invite, asks for an invite
# and the second joins with it. Each says a line, and each must print the
# other's: login, Welcome, chat and the invite flow cross both versions.
#
# When <old-ref> speaks a revision below the floor of <new-ref>, each run
# instead passes when the client of the side that is too old prints a
# status naming the refusal (ClientTooOld or ServerTooOld).
#
# Each ref is checked out with `git worktree` into a temp directory and built
# (debug) into $COMPAT_E2E_DIR/target-<sha>, kept for later runs.
# $COMPAT_E2E_DIR defaults to $TMPDIR/howl-compat-e2e; the logs go to its out/.
# CARGO_BUILD_JOBS defaults to 4.
set -euo pipefail

[[ $# -eq 2 ]] || { sed -n '2,29p' "$0" | sed 's/^# \{0,1\}//'; exit 2; }
old_ref=$1
new_ref=$2
root=$(cd "$(dirname "$0")/.." && pwd)
base=${COMPAT_E2E_DIR:-${TMPDIR:-/tmp}/howl-compat-e2e}
mkdir -p "$base/out"
export CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS:-4}

run_dir=$(mktemp -d "$base/run.XXXXXX")
out=$(mktemp -d "$base/out/$(date -u +%Y%m%dT%H%M%SZ).XXXXXX")
worktrees=()
pids=()
cleanup() {
    for p in ${pids[@]+"${pids[@]}"}; do kill "$p" 2>/dev/null || true; done
    for w in ${worktrees[@]+"${worktrees[@]}"}; do
        git -C "$root" worktree remove --force "$w" >/dev/null 2>&1 || true
    done
    rm -rf "$run_dir"
}
trap cleanup EXIT

# Sets <prefix>_bin and <prefix>_rev for <ref>.
build() {
    local prefix=$1 ref=$2 sha src target
    sha=$(git -C "$root" rev-parse --verify "$ref^{commit}")
    src=$run_dir/$prefix
    target=$base/target-$sha
    git -C "$root" worktree add --quiet --detach "$src" "$sha"
    worktrees+=("$src")
    if [[ ! -f $src/crates/howl-proto/src/rev.rs ]]; then
        echo "compat-e2e: $ref predates the frozen handshake (0.1.0): no build of the window talks to it" >&2
        exit 2
    fi
    echo "compat-e2e: building $ref ($sha)" >&2
    (cd "$src" && CARGO_TARGET_DIR=$target cargo build --quiet --locked -p howl-server &&
        CARGO_TARGET_DIR=$target cargo build --quiet --locked -p howl-client --features cli)
    printf -v "${prefix}_bin" '%s' "$target/debug"
    printf -v "${prefix}_rev" '%s' "$(sed -n 's/^pub const WIRE_REV: u16 = \([0-9]*\);/\1/p' "$src/crates/howl-proto/src/rev.rs")"
    printf -v "${prefix}_min" '%s' "$(sed -n 's/^pub const MIN_PEER_REV: u16 = \([0-9]*\);/\1/p' "$src/crates/howl-proto/src/rev.rs")"
}

# Waits up to 30 s for a line matching <pattern> in <file>, and prints it.
await() {
    local file=$1 pattern=$2 i
    for ((i = 0; i < 300; i++)); do
        if rg -m1 -o "$pattern" "$file" 2>/dev/null; then return 0; fi
        sleep 0.1
    done
    return 1
}

status=0
fail() {
    echo "compat-e2e: $1 FAIL: $2" >&2
    status=1
}

# <name> <server bin dir> <first client bin dir> <second client bin dir> <expect: chat|refused>
scenario() {
    local name=$1 server=$2 first=$3 second=$4 expect=$5 dir=$out/$1 invite
    mkdir -p "$dir"
    echo "compat-e2e: $name" >&2
    "$server/howl-server" --listen 127.0.0.1:0 --db "$dir/server.db" --key "$dir/server.key" \
        >"$dir/server.out" 2>"$dir/server.err" &
    pids+=($!)
    invite=$(await "$dir/server.out" 'howl://[^ ]+') || { fail "$name" "no admin invite"; return; }
    mkfifo "$dir/a.in" "$dir/b.in"
    "$first/howl-client" --silent --invite "$invite" --name first --config "$dir/a" \
        <"$dir/a.in" >"$dir/a.out" 2>"$dir/a.err" &
    pids+=($!)
    exec 7>"$dir/a.in"
    if [[ $expect == refused ]]; then
        await "$dir/a.out" 'TooOld[^ ]*' >/dev/null || fail "$name" "the first client saw no refusal"
        exec 7>&-
        return
    fi
    await "$dir/a.out" '^Online' >/dev/null || { fail "$name" "the first client is not online"; exec 7>&-; return; }
    echo "/invite" >&7
    invite=$(await "$dir/a.out" 'howl://[^ ]+') || { fail "$name" "no invite"; exec 7>&-; return; }
    "$second/howl-client" --silent --invite "$invite" --name second --config "$dir/b" \
        <"$dir/b.in" >"$dir/b.out" 2>"$dir/b.err" &
    pids+=($!)
    exec 8>"$dir/b.in"
    await "$dir/b.out" '^Online' >/dev/null || fail "$name" "the second client is not online"
    echo "from-first" >&7
    echo "from-second" >&8
    await "$dir/b.out" 'from-first' >/dev/null || fail "$name" "the second client missed the first's line"
    await "$dir/a.out" 'from-second' >/dev/null || fail "$name" "the first client missed the second's line"
    exec 7>&- 8>&-
}

build old "$old_ref"
build new "$new_ref"
if ((old_rev >= new_min)); then
    scenario old-server "$old_bin" "$new_bin" "$old_bin" chat
    scenario new-server "$new_bin" "$old_bin" "$new_bin" chat
else
    echo "compat-e2e: $old_ref speaks revision $old_rev, below the floor $new_min of $new_ref" >&2
    scenario old-server "$old_bin" "$new_bin" "$new_bin" refused
    scenario new-server "$new_bin" "$old_bin" "$old_bin" refused
fi
for p in ${pids[@]+"${pids[@]}"}; do
    kill "$p" 2>/dev/null || true
    wait "$p" 2>/dev/null || true
done
pids=()
echo "compat-e2e: logs in $out" >&2
if ((status == 0)); then
    echo "compat-e2e: PASS ($old_ref <-> $new_ref)"
else
    echo "compat-e2e: FAIL ($old_ref <-> $new_ref)"
fi
exit "$status"
