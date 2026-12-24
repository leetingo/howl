#!/bin/sh
# Builds crates/<crate>/android/<crate>.jar, which the phone app packs, from
# the Java in src/ beside it. Run it after a change to that Java: the jars
# are committed, and nothing else rebuilds them.
#
# Usage: scripts/build-jars.sh [--check]
# --check writes no jar: it fails when a committed jar's classes differ
# from the ones its Java compiles to. The jar tool stamps times and its
# own version, so only the classes are compared. Without a JDK or an Android
# SDK it says NOT RUN.
set -eu
: "${ANDROID_HOME:=$HOME/android-tools/sdk}"
: "${JAVA_HOME:=$HOME/android-tools/jdk/Contents/Home}"
check=false
case "${1:-}" in
    "") ;;
    --check) check=true ;;
    *)
        echo "unknown option $1: --check or none" >&2
        exit 2
        ;;
esac
if $check && ! { [ -x "$JAVA_HOME/bin/javac" ] && [ -d "$ANDROID_HOME/platforms" ]; }; then
    echo "NOT RUN: build-jars.sh --check: no JDK in $JAVA_HOME or no Android SDK in $ANDROID_HOME"
    exit 0
fi
cd "$(dirname "$0")/.."
platform=$(ls -d "$ANDROID_HOME"/platforms/android-* | sort -V | tail -1)
out=$(mktemp -d)
trap 'rm -rf "$out"' EXIT
drift=
for dir in crates/*/android; do
    crate=$(basename "$(dirname "$dir")")
    "$JAVA_HOME/bin/javac" --release 8 -encoding UTF-8 -nowarn \
        -cp "$platform/android.jar" -d "$out/$crate" $(find "$dir/src" -name '*.java')
    if ! $check; then
        "$JAVA_HOME/bin/jar" cf "$dir/$crate.jar" -C "$out/$crate" .
        continue
    fi
    mkdir "$out/$crate.jar"
    if [ -f "$dir/$crate.jar" ]; then
        (cd "$out/$crate.jar" && unzip -q "$OLDPWD/$dir/$crate.jar" -x 'META-INF/*')
    fi
    if ! diff -r "$out/$crate" "$out/$crate.jar" >/dev/null; then
        drift="$drift $dir/$crate.jar"
    fi
done
if [ -n "$drift" ]; then
    echo "these jars differ from their Java:$drift. Run scripts/build-jars.sh and commit them." >&2
    exit 1
fi
