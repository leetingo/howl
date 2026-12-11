#!/bin/sh
# Runs the howl-video tests on the one device or emulator adb sees, one at
# a time: the decoders share the process's one screen surface.
# Extra arguments go to the test binaries, such as a test name.
# Usage: ANDROID_NDK_HOME=... crates/howl-video/android-test.sh [TEST_ARGS...]
set -eu
target=${ANDROID_TARGET:-aarch64-linux-android}
# The app's oldest API level, so a call newer than it fails the link; the
# NDK's clang wrappers carry the level. The NDK ships x86_64 host tools
# for macOS and Linux alike.
bin=$ANDROID_NDK_HOME/toolchains/llvm/prebuilt/$(uname -s | tr A-Z a-z)-x86_64/bin
clang=$bin/$target"26-clang"
var=$(echo "$target" | tr a-z- A-Z_)
export "CARGO_TARGET_${var}_LINKER=$clang"
export "CC_$(echo "$target" | tr - _)=$clang"
export "AR_$(echo "$target" | tr - _)=$bin/llvm-ar"
crate=$(cd "$(dirname "$0")" && pwd)
dir=/data/local/tmp/howl-video-test
built=$(mktemp)
trap 'rm -f "$built"' EXIT
# A file, not a pipe, so a failed build stops the script.
(cd "$crate" && cargo test -q -p howl-video --target "$target" --no-run \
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
