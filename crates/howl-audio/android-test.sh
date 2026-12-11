#!/bin/sh
# Runs the howl-audio tests, the hardware ones included, on the one device
# or emulator adb sees. The adb shell user may record, so plain binaries do.
# An emulator gets the Mac's microphone only after `hostmicon`.
# Extra arguments go to the test binaries, such as a test name.
# Usage: ANDROID_NDK_HOME=... crates/howl-audio/android-test.sh [TEST_ARGS...]
set -eu
target=${ANDROID_TARGET:-aarch64-linux-android}
# The Duplex needs API 28; the NDK's clang wrappers carry the level. The NDK
# ships x86_64 host tools for macOS and Linux alike.
bin=$ANDROID_NDK_HOME/toolchains/llvm/prebuilt/$(uname -s | tr A-Z a-z)-x86_64/bin
clang=$bin/$target"28-clang"
var=$(echo "$target" | tr a-z- A-Z_)
export "CARGO_TARGET_${var}_LINKER=$clang"
export "CC_$(echo "$target" | tr - _)=$clang"
export "AR_$(echo "$target" | tr - _)=$bin/llvm-ar"
crate=$(cd "$(dirname "$0")" && pwd)
dir=/data/local/tmp/howl-audio-test
adb emu avd hostmicon >/dev/null 2>&1 || true
built=$(mktemp)
trap 'rm -f "$built"' EXIT
# A file, not a pipe, so a failed build stops the script.
(cd "$crate" && cargo test -q -p howl-audio --target "$target" --no-run \
  --message-format=json) >"$built"
bins=$(jq -r 'select(.profile.test == true and .executable != null) | .executable' "$built")
[ -n "$bins" ] || { echo "no test binaries" >&2; exit 1; }
adb shell "rm -rf $dir && mkdir -p $dir"
# Under set -e a failed command ends the trap and sets the exit status, so
# the adb step, which fails once the device is gone, may not fail.
trap 'rm -f "$built"; adb shell rm -rf "$dir" || :' EXIT
failed=0
for path in $bins; do
  name=$(basename "$path")
  adb push -q "$path" "$dir/$name"
  echo "== $name"
  # adb shell exits with the test binary's status.
  adb shell "cd $dir && ./$name --include-ignored --test-threads=1 $*" || failed=1
done
exit $failed
