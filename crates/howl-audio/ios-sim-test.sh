#!/bin/sh
# Runs the howl-audio tests, the hardware ones included, in a booted iOS
# simulator, which uses the Mac's microphone and speaker. Only an installed
# app gets microphone access there, so each test binary runs inside one.
# Extra arguments go to the test binaries, such as a test name.
# Usage: crates/howl-audio/ios-sim-test.sh [SIMULATOR_UDID] [-- TEST_ARGS...]
set -eu
sim=booted
if [ $# -gt 0 ] && [ "$1" != -- ]; then
  sim=$1
  shift
fi
[ "${1:-}" = -- ] && shift
crate=$(cd "$(dirname "$0")" && pwd)
id=dev.howl.audio-test
work=$(mktemp -d)
trap 'xcrun simctl uninstall "$sim" "$id" 2>/dev/null; rm -rf "$work"' EXIT
# Built to a file first: in a pipe, a failed build would leave no binaries
# and no error. The errors go to stderr.
(cd "$crate" && cargo test -q -p howl-audio --target aarch64-apple-ios-sim \
  --no-run --message-format=json-render-diagnostics) >"$work/build.json"
jq -r 'select(.profile.test == true and .executable != null) | .executable' \
  "$work/build.json" >"$work/bins"
[ -s "$work/bins" ] || { echo "no test binaries" >&2; exit 1; }
app=$work/HowlAudioTest.app
failed=0
passed=0
while IFS= read -r bin; do
  rm -rf "$app"
  mkdir -p "$app"
  cp "$bin" "$app/HowlAudioTest"
  # The keys a Howl app declares for the Duplex, as the Duplex docs say.
  cat >"$app/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>$id</string>
<key>CFBundleExecutable</key><string>HowlAudioTest</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleVersion</key><string>1</string>
<key>MinimumOSVersion</key><string>17.0</string>
<key>CFBundleSupportedPlatforms</key><array><string>iPhoneSimulator</string></array>
<key>NSMicrophoneUsageDescription</key><string>Audio tests</string>
<key>UIBackgroundModes</key><array><string>audio</string></array>
</dict></plist>
EOF
  codesign -s - -f "$app" 2>/dev/null
  xcrun simctl install "$sim" "$app"
  xcrun simctl privacy "$sim" grant microphone "$id"
  echo "== $(basename "$bin")"
  # The launch exits 0 whatever the tests do, so the summary line decides.
  # stdin is the list of binaries, which the console would read. The
  # console is a terminal, so the test summary would be colored.
  xcrun simctl launch --console-pty --terminate-running-process "$sim" "$id" \
    --include-ignored --test-threads=1 --color=never "$@" </dev/null 2>&1 | tee "$work/out"
  rg -q '^test result: ok\.' "$work/out" || failed=1
  count=$(sed -n 's/^test result: ok\. \([0-9]*\) passed.*/\1/p' "$work/out")
  passed=$((passed + ${count:-0}))
done <"$work/bins"
# A filter that matches no test passes every binary.
[ "$passed" -gt 0 ] || [ "$failed" -ne 0 ] || { echo "no test ran" >&2; exit 1; }
exit $failed
