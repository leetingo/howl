#!/bin/bash
# The merge gate: format, clippy on the host, on the code that ships and on
# each cross target, then the workspace tests. Runs every step even after
# one fails, prints each step's wall time, and exits non-zero if any step
# failed. Off a Mac, name the steps that need none: fmt clippy product test.
# Usage: scripts/gate.sh [STEP...]
# (steps: fmt clippy product windows ios android test)
# JOBS sets cargo's -j (default 8). Logs go to $GATE_LOGS (default
# target/gate).
set -u
cd "$(dirname "$0")/.."
jobs=${JOBS:-8}
runner=$PWD/scripts/test-runner
logs=${GATE_LOGS:-target/gate}
mkdir -p "$logs"

now() { perl -MTime::HiRes=time -e 'printf "%.1f\n", time'; }

clippy() { cargo clippy --locked --workspace --all-targets -j "$jobs" "$@" -- -D warnings; }

# What users get. The other steps build all targets of the workspace at
# once, so cargo gives its libraries the features that only tests use, and
# their iPhone is the simulator.
product() {
    local crate
    for crate in howl-desktop howl-server howl-bot; do
        cargo clippy --locked -p "$crate" -j "$jobs" -- -D warnings || return 1
    done
    [ "$(uname -s)" != Darwin ] ||
        cargo clippy --locked -p howl-mobile --target aarch64-apple-ios -j "$jobs" -- -D warnings
}

# CMake, which builds libopus for Android, finds the NDK only through
# ANDROID_NDK_HOME. The NDK ships x86_64 host tools for macOS and Linux
# alike; its clang wrappers carry the API level (minSdk 26). The subshell
# keeps them to this step.
android() (
    : "${ANDROID_NDK_HOME:=$(find "${ANDROID_HOME:-$HOME/android-tools/sdk}/ndk" -mindepth 1 -maxdepth 1 2>/dev/null | sort -V | tail -1)}"
    bin=$ANDROID_NDK_HOME/toolchains/llvm/prebuilt/$(uname -s | tr A-Z a-z)-x86_64/bin
    export ANDROID_NDK_HOME
    export CC_aarch64_linux_android=$bin/aarch64-linux-android26-clang
    export CXX_aarch64_linux_android=$bin/aarch64-linux-android26-clang++
    export AR_aarch64_linux_android=$bin/llvm-ar
    clippy --target aarch64-linux-android
)

# Runs one after another the test executables of lane $1 that stdin lists
# (directory, target, executable), as cargo test does: in the package's
# directory, through scripts/test-runner, and with the toolchain's
# libraries on the dylib path, which a proc-macro crate's unit tests link
# libstd from.
lane() {
    local status=0 dir name exe code libs
    libs=$("${RUSTC:-rustc}" --print target-libdir) || return 1
    while IFS=$'\t' read -r dir name exe; do
        case $dir in
            */apps/mobile) [ "$1" = phone ] ;;
            */apps/desktop) [ "$1" = desktop ] ;;
            */howl-video | */howl-client) [ "$1" = video ] ;;
            *) [ "$1" = rest ] ;;
        esac || continue
        echo "     Running $name ($exe)"
        (cd "$dir" && CARGO_MANIFEST_DIR=$dir \
            LD_LIBRARY_PATH=$libs${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH} "$runner" "$exe" </dev/null)
        code=$?
        [ "$code" = 0 ] || { echo "gate: $name ($exe) exited with $code"; status=1; }
    done
    return "$status"
}

# cargo test runs its test executables one after another. So the step
# builds them as `cargo test --workspace` does and runs that build's own
# executables in lanes side by side: the phone app's (the longest), the
# desktop app's, the rest, the doc tests, and the Python tests of the
# presence-webhook plugin, which mostly wait. The video lane follows them:
# on a Mac scripts/test-runner runs its hardware tests alone, which would
# hold up the lane it is in until the others end. No executable runs twice,
# and no lane builds again: a cargo test per lane would select other
# targets, and cargo builds the crates again under other hashes when the
# selection changes.
tests() {
    local build=$logs/test-build.json list=$logs/test-executables.tsv
    cargo test --workspace --locked -j "$jobs" --no-run \
        --message-format=json-render-diagnostics >"$build" || return 1
    if ! jq -r 'select(.reason == "compiler-artifact" and .profile.test and .executable != null)
            | [(.manifest_path | rtrimstr("/Cargo.toml")), .target.name, .executable] | @tsv' \
        <"$build" >"$list" || [ ! -s "$list" ]; then
        echo "gate: no list of test executables from $build (is jq installed?)" >&2
        return 1
    fi
    local names=(phone desktop rest doc plugin) pids=() status=0 i
    for i in 0 1 2; do
        lane "${names[$i]}" <"$list" >"$logs/test-${names[$i]}.log" 2>&1 &
        pids+=($!)
    done
    cargo test --workspace --locked --no-fail-fast -j "$jobs" --doc >"$logs/test-doc.log" 2>&1 &
    pids+=($!)
    python3 -B crates/howl-bot/examples/presence-webhook/test_forward.py >"$logs/test-plugin.log" 2>&1 &
    pids+=($!)
    for i in "${!pids[@]}"; do
        wait "${pids[$i]}" || status=1
    done
    names+=(video)
    lane video <"$list" >"$logs/test-video.log" 2>&1 || status=1
    local name
    for name in "${names[@]}"; do
        echo "== $name"
        cat "$logs/test-$name.log"
    done
    return "$status"
}

run_step() {
    case $1 in
        fmt) cargo fmt --all --check ;;
        clippy) clippy ;;
        product) product ;;
        windows) clippy --target x86_64-pc-windows-gnu ;;
        ios) clippy --target aarch64-apple-ios-sim ;;
        android) android ;;
        test) tests ;;
        *) echo "unknown step $1" >&2; return 2 ;;
    esac
}

[ $# -gt 0 ] || set -- fmt clippy product windows ios android test
failed=()
start=$(now)
for step; do
    t0=$(now)
    # A subshell, so an error that ends the shell (set -u) fails only its step.
    if (run_step "$step") >"$logs/$step.log" 2>&1; then status=ok; else status=FAILED; failed+=("$step"); fi
    printf '%-8s %7.1f s  %s\n' "$step" "$(echo "$(now) - $t0" | bc)" "$status"
done
printf '%-8s %7.1f s\n' total "$(echo "$(now) - $start" | bc)"
# Tests left out are no pass: these lines name them.
[[ " $* " != *" test "* ]] || grep -h "NOT RUN" "$logs/test.log" | sort -u
if [ ${#failed[@]} -gt 0 ]; then
    echo "failed: ${failed[*]} (logs in $logs)" >&2
    exit 1
fi
