#!/bin/bash
# Tests the checks of package.sh on stub tools and small files, without
# building a package. Prints what failed and exits 1, or exits 0.
set -uo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)
# shellcheck source=package.sh
source "$here/package.sh"
set +e

# Physical, as git names a checkout's top.
tmp=$(cd "$(mktemp -d)" && pwd -P)
trap 'rm -rf "$tmp"' EXIT
dist=$tmp/dist
work=$tmp/work
mkdir -p "$dist" "$work" "$tmp/bin"
PATH=$tmp/bin:$PATH
failed=0

fail() {
    echo "FAIL: $*" >&2
    failed=1
}

# Runs "$@" in a subshell with errexit on, as the script runs; its stderr
# goes to $tmp/err.
run() {
    (set -e && "$@") 2>"$tmp/err"
}

# A stub command $1 that runs the shell code $2.
stub() {
    printf '#!/bin/bash\n%s\n' "$2" >"$tmp/bin/$1"
    chmod +x "$tmp/bin/$1"
}

test_checkout() {
    local repo=$tmp/repo
    mkdir -p "$repo"
    run check_checkout "$repo" && fail "a directory outside git passed the clean check"
    git -C "$repo" init -q
    git -C "$repo" -c user.name=t -c user.email=t@example.com commit -q --allow-empty -m init
    run check_checkout "$repo" || fail "a clean checkout failed: $(cat "$tmp/err")"
    touch "$repo/new"
    run check_checkout "$repo" && fail "a checkout with a new file passed"
    mkdir "$repo/sub"
    git -C "$repo" add new
    git -C "$repo" -c user.name=t -c user.email=t@example.com commit -q -m new
    run check_checkout "$repo/sub" && fail "a folder inside a checkout passed as one"
}

test_version() {
    local v
    for v in 0.2.0 1.99.99 10.0.1 1.100.0; do
        run check_version "$v" || fail "version $v failed"
    done
    for v in "" 0.2.0-rc1 01.2.3 1.02.3 1.2 "crates differ: 0.1.0, 0.2.0"; do
        run check_version "$v" && fail "version \"$v\" passed"
    done
    (read_version && check_version "$version") || fail "the workspace's version"
}

test_build() {
    (read_build "0.1.0" && [ "$build" -eq 1000 ]) || fail "0.1.0 is not build 1000"
    (read_build "0.1.1" && [ "$build" -eq 1001 ]) || fail "0.1.1 is not build 1001"
    (read_build "1.2.3" && [ "$build" -eq 1002003 ]) || fail "1.2.3 is not build 1002003"
    run read_build "1.1000.0" && fail "minor >= 1000 gave a build number"
    run read_build "1.0.1000" && fail "patch >= 1000 gave a build number"
    (read_version && read_build "$version" && [ "$build" -gt 0 ] && [ "$build" -lt 2100000000 ]) ||
        fail "this checkout's build number is out of range"
}

# A package of kind $2 at $1 holding the file content $3.
package_with() {
    local files=$tmp/pack
    rm -rf "$files"
    mkdir -p "$files/app"
    printf '%s' "$3" >"$files/app/bin"
    case $2 in
        zip) (cd "$files" && zip -qr "$1" app) ;;
        tar.gz) tar -czf "$1" -C "$files" app ;;
        dmg) hdiutil create -quiet -ov -volname T -srcfolder "$files" -format UDZO "$1" ;;
    esac
}

test_scan() {
    local kind
    for kind in zip tar.gz dmg; do
        package_with "$tmp/home.$kind" "$kind" "x$HOME/.cargo/registry/src/lib.rs"
        run scan_package "$tmp/home.$kind" && fail "a $kind with the home path passed"
        rg -q 'app/bin' "$tmp/err" || fail "the $kind's report names no file"
        package_with "$tmp/clean.$kind" "$kind" "/home/.cargo/registry/src/lib.rs writing$(id -un)objects"
        run scan_package "$tmp/clean.$kind" || fail "a clean $kind failed: $(cat "$tmp/err")"
    done
    package_with "$tmp/name.zip" zip "built by $(id -un) on"
    run scan_package "$tmp/name.zip" && fail "a zip with the user's name passed"
    # A home without the user's name in it, as a build account's.
    package_with "$tmp/builder.zip" zip "/opt/builder/.cargo/registry/src/lib.rs"
    HOME=/opt/builder run scan_package "$tmp/builder.zip" && fail "a zip with a home apart from the name passed"
    # Windows keeps strings in UTF-16, at even or odd offsets.
    utf16() { iconv -f UTF-8 -t UTF-16LE; }
    printf '%s/lib.rs' "$HOME" | utf16 >"$tmp/even.exe"
    run scan_package "$tmp/even.exe" && fail "an exe with the home path in UTF-16 passed"
    { printf x && printf '%s/lib.rs' "$HOME" | utf16; } >"$tmp/odd.exe"
    run scan_package "$tmp/odd.exe" && fail "an exe with the home path in UTF-16 at an odd offset passed"
    rg -qF 'odd.exe+1' "$tmp/err" || fail "the exe's report names no file: $(cat "$tmp/err")"
    { printf x && printf 'built by %s on' "$(id -un)" | utf16; } >"$tmp/name.exe"
    run scan_package "$tmp/name.exe" && fail "an exe with the user's name in UTF-16 passed"
    printf '/home/lib.rs writing%sobjects' "$(id -un)" | utf16 >"$tmp/clean.exe"
    run scan_package "$tmp/clean.exe" || fail "a clean exe failed: $(cat "$tmp/err")"
    [ -z "$(ls -A "$work")" ] || fail "the scan left files in $work"
}

test_setup() {
    # makensis warns of a file named setup.exe alone.
    local stage=$tmp/setup setup=$tmp/Howl-9.9.9-windows-x64-setup.exe
    mkdir -p "$stage"
    printf 'MZ' >"$stage/Howl.exe"
    cp "$here/../LICENSE" "$stage/"
    version=9.9.9 scheme=howl run make_setup "$stage" "$setup" -DPLAIN >/dev/null ||
        fail "makensis failed: $(cat "$tmp/err")"
    # The folders of the build are in $tmp: no path of them is in the installer.
    HOME=$tmp run scan_package "$setup" || fail "the installer holds a path of its build: $(cat "$tmp/err")"
}

test_phone_lock() {
    lock() {
        local p
        echo 'version = 4'
        for p; do
            printf '\n[[package]]\nname = "%s"\nversion = "%s"\n' "${p% *}" "${p#* }"
        done
    }
    lock "memchr 2.8.3" "jni 0.22.4" "howl-ui 0.1.0" >"$tmp/root.lock"
    lock "memchr 2.8.3" "jni 0.22.4" "jni 0.21.1" "tungstenite 0.30.0" >"$tmp/phone.lock"
    run check_phone_lock "$tmp/root.lock" "$tmp/phone.lock" ||
        fail "other major versions and the phone's own crates failed: $(cat "$tmp/err")"
    lock "memchr 2.8.4" "jni 0.22.4" >"$tmp/phone.lock"
    run check_phone_lock "$tmp/root.lock" "$tmp/phone.lock" && fail "memchr 2.8.4 for 2.8.3 passed"
    rg -q 'memchr 2.8.4 for 2.8.3' "$tmp/err" || fail "the drift's report: $(cat "$tmp/err")"
    lock "memchr 2.8.3" "jni 0.22.5" >"$tmp/phone.lock"
    run check_phone_lock "$tmp/root.lock" "$tmp/phone.lock" && fail "jni 0.22.5 for 0.22.4 passed"
    lock "foo 1.2.0" "foo 1.3.0" >"$tmp/root.lock"
    run check_phone_lock "$tmp/root.lock" "$tmp/root.lock" ||
        fail "two versions of one major in the same lock failed: $(cat "$tmp/err")"
    lock "foo 1.2.0" "foo 1.4.0" >"$tmp/phone.lock"
    run check_phone_lock "$tmp/root.lock" "$tmp/phone.lock" && fail "foo 1.4.0 for 1.2.0, 1.3.0 passed"
    run check_phone_lock "$tmp/missing.lock" "$tmp/phone.lock" && fail "missing root lockfile passed"
    run check_phone_lock "$tmp/root.lock" "$tmp/missing-phone.lock" && fail "missing phone lockfile passed"
}

test_weak_framework() {
    local flags
    flags=$(RUSTFLAGS="--remap-path-prefix=/a=/b" bash -c "source '$here/package.sh'; ios_rustflags")
    [[ "$flags" == *"--remap-path-prefix=/a=/b"* ]] || fail "ios_rustflags dropped existing RUSTFLAGS: $flags"
    [[ "$flags" == *"-C link-arg=-Wl,-weak_framework,ScreenCaptureKit"* ]] || fail "ios_rustflags dropped weak link: $flags"

    stub otool 'printf "Load command 12\n          cmd LC_LOAD_WEAK_DYLIB\n         name /System/Library/Frameworks/ScreenCaptureKit.framework/ScreenCaptureKit (offset 24)\n"'
    run check_weak_framework "$tmp/Howl" ScreenCaptureKit ||
        fail "weak ScreenCaptureKit failed: $(cat "$tmp/err")"

    stub otool 'printf "Load command 12\n          cmd LC_LOAD_DYLIB\n         name /System/Library/Frameworks/ScreenCaptureKit.framework/ScreenCaptureKit (offset 24)\n"'
    run check_weak_framework "$tmp/Howl" ScreenCaptureKit &&
        fail "strong LC_LOAD_DYLIB ScreenCaptureKit passed"
    rg -qF "links ScreenCaptureKit as LC_LOAD_DYLIB" "$tmp/err" ||
        fail "strong framework report: $(cat "$tmp/err")"

    stub otool 'printf "Load command 1\n          cmd LC_LOAD_DYLIB\n         name /System/Library/Frameworks/UIKit.framework/UIKit (offset 24)\n"'
    run check_weak_framework "$tmp/Howl" ScreenCaptureKit &&
        fail "missing ScreenCaptureKit passed"
    rm -f "$tmp/bin/otool"
}

test_sign_apk() {
    local secret=s3cret-test-pw
    stub security "echo $secret"
    stub apksigner "printf '%s' \"\$HOWL_KEYSTORE_PASSWORD\" >'$tmp/got'; printf '%s ' \"\$@\" >'$tmp/args'"
    apksigner=$tmp/bin/apksigner keystore=$tmp/release.p12 \
        bash -x -c "source '$here/package.sh'; sign_apk in.apk out.apk" 2>"$tmp/trace"
    [ "$(cat "$tmp/got" 2>/dev/null)" = "$secret" ] || fail "apksigner did not get the password"
    rg -qF "$secret" "$tmp/trace" && fail "bash -x showed the password"
    rg -qF "$secret" "$tmp/args" && fail "the password is on apksigner's command line"
    rm -f "$tmp/bin/security" "$tmp/bin/apksigner"
}

test_sign_mac() {
    local team_id=ABCDE12345 sha=0123456789ABCDEF0123456789ABCDEF01234567
    # As codesign does, a failure names the identity.
    stub codesign "printf '%s ' \"\$@\" >'$tmp/codesign'
        if [ \"\$2 \$3\" = '--sign $sha' ]; then echo \"\$3: no identity found\" >&2; exit 1; fi"
    HOWL_TEAM=$team_id run sign_mac "$tmp/Howl.app" || fail "ad hoc signing failed"
    rg -qF -- "--sign - " "$tmp/codesign" || fail "HOWL_TEAM without --team signed with an identity"

    stub security 'exit 0'
    HOWL_TEAM=$team_id bash -x -c "source '$here/package.sh'; team=true; sign_mac '$tmp/Howl.app'" 2>"$tmp/trace" &&
        fail "--team signed without an identity"
    rg -qF "$team_id" "$tmp/trace" && fail "a missing identity showed the team"
    rg -q "no Apple Development identity" "$tmp/trace" || fail "a missing identity says nothing"

    stub security "case \$1 in
        find-identity) echo '  1) $sha \"Apple Development: T (X)\"' ;;
        find-certificate) printf 'SHA-1 hash: $sha\n-----BEGIN CERTIFICATE-----\n-----END CERTIFICATE-----\n' ;;
    esac"
    stub openssl "echo 'subject=CN=Apple Development: T (X), OU=$team_id, O=T, C=US'"
    HOWL_TEAM=$team_id bash -x -c "source '$here/package.sh'; team=true; sign_mac '$tmp/Howl.app'" 2>"$tmp/trace" &&
        fail "a codesign failure passed"
    rg -qF -- "--sign $sha" "$tmp/codesign" || fail "--team did not sign with the team's identity"
    rg -qF -e "$team_id" -e "$sha" "$tmp/trace" && fail "a codesign failure showed the team or the identity"
    rm -f "$tmp/bin/security" "$tmp/bin/openssl" "$tmp/bin/codesign"
}

test_tools() {
    local tool
    for tool in x86_64-w64-mingw32-gcc x86_64-w64-mingw32-objdump x86_64-w64-mingw32-windres makensis cargo-zigbuild zig; do
        stub "$tool" 'exit 0'
    done
    stub rustup 'printf "%s\n" x86_64-pc-windows-gnu x86_64-unknown-linux-gnu aarch64-unknown-linux-gnu'
    run check_tools windows server || fail "the tools of windows and server failed: $(cat "$tmp/err")"
    rm "$tmp/bin/zig" "$tmp/bin/makensis"
    stub rustup 'echo x86_64-pc-windows-gnu'
    # Only the stubs and the tools every target needs: this machine's own
    # zig and makensis are out of sight.
    mkdir -p "$tmp/base"
    for tool in git cargo jq rg shasum unzip awk; do
        ln -s "$(command -v "$tool")" "$tmp/base/$tool"
    done
    PATH=$tmp/bin:$tmp/base run check_tools windows server && fail "missing tools passed"
    for tool in zig makensis "the Rust target aarch64-unknown-linux-gnu"; do
        rg -qxF "  $tool" "$tmp/err" || fail "the report does not name $tool: $(cat "$tmp/err")"
    done
    rg -qF "zig-" "$tmp/err" && fail "the report names a tool that is there"
    # A machine with no Android tools: the report names each path.
    HOME=$tmp ANDROID_HOME=$tmp/sdk JAVA_HOME=$tmp/jdk run check_tools android &&
        fail "android passed without its tools"
    for tool in "$tmp/jdk/bin/java" "$tmp/sdk/ndk/<version>" "$tmp/sdk/build-tools/<version>/apksigner" \
        "$tmp/.howl-release/howl-release.p12"; do
        rg -qxF "  $tool" "$tmp/err" || fail "the report does not name $tool: $(cat "$tmp/err")"
    done
    rm -f "$tmp"/bin/*
}

test_minos() {
    lipo /usr/bin/true -thin arm64e -output "$tmp/true"
    vtool -set-build-version macos "$mac_min" "$mac_min" -replace -output "$tmp/min" "$tmp/true" 2>/dev/null
    vtool -set-build-version macos 11.0 "$mac_min" -replace -output "$tmp/old" "$tmp/true" 2>/dev/null
    run check_minos "$tmp/min" || fail "a binary for macOS $mac_min failed: $(cat "$tmp/err")"
    run check_minos "$tmp/old" && fail "a binary for macOS 11.0 passed"
    rg -qF "built for macOS 11.0, not $mac_min" "$tmp/err" || fail "the report: $(cat "$tmp/err")"
}

test_mac_icon() {
    run mac_icon "$tmp/Howl.app" || fail "the Mac icon failed: $(cat "$tmp/err")"
    for file in Assets.car Howl.icns; do
        [ -s "$tmp/Howl.app/Contents/Resources/$file" ] || fail "Howl.app has no $file"
    done
    # The names the Info.plist of package_mac gives.
    [ "$(plutil -extract CFBundleIconName raw "$work/mac-icon/Info.plist")" = Howl ] ||
        fail "actool names the icon otherwise: $(cat "$work/mac-icon/Info.plist")"
}

test_sums() {
    package_with "$dist/Howl-9.9.9.ipa" zip "new"
    package_with "$dist/Howl-9.9.9-windows-x64.zip" zip "new"
    echo old >"$dist/Howl-9.9.9.apk"
    echo old >"$dist/Howl-9.9.9.dmg.bak"
    built=()
    record "$dist/Howl-9.9.9.ipa"
    record "$dist/Howl-9.9.9-windows-x64.zip"
    version=9.9.9 build=90909 write_sums >/dev/null
    [ "$(awk '{print $2}' "$dist/SHA256SUMS.txt" | sort | tr '\n' ' ')" = "Howl-9.9.9-windows-x64.zip Howl-9.9.9.ipa " ] ||
        fail "SHA256SUMS.txt lists other files: $(cat "$dist/SHA256SUMS.txt")"
    (cd "$dist" && shasum -a 256 -c -s SHA256SUMS.txt) || fail "SHA256SUMS.txt does not match"
}

test_manifest() {
    local d=$tmp/manifest-dist k=$tmp/update.key out=$tmp/manifest-dist/latest.json
    mkdir -p "$d"
    printf 'fake-exe' >"$d/Howl-9.9.9-windows-x64-setup.exe"
    printf 'fake-dmg' >"$d/Howl-9.9.9.dmg"
    cargo run --quiet --locked --offline --manifest-path "$here/../Cargo.toml" \
        -p howl-proto --example sign_update -- keygen "$k" >/dev/null || {
        fail "sign_update keygen failed"
        return
    }
    HOWL_UPDATE_KEY=$k repo=leetingo/howl version=9.9.9 built=(Howl-9.9.9-windows-x64-setup.exe Howl-9.9.9.dmg) \
        dist=$d bash -c "source '$here/package.sh'; repo=leetingo/howl; version=9.9.9; built=(a); dist='$d'; \
        cargo run --quiet --locked --offline --manifest-path '$here/../Cargo.toml' \
        -p howl-proto --example sign_update -- sign --key '$k' --version 9.9.9 --repo leetingo/howl \
        --dist '$d' --out '$out' --allow-other-key" || {
        fail "sign_update sign failed"
        return
    }
    [ -s "$out" ] || fail "latest.json missing"
    local sha
    sha=$(shasum -a 256 "$d/Howl-9.9.9.dmg" | awk '{print $1}')
    [ "$(jq -r '.assets["macos-arm64"].sha256' "$out")" = "$sha" ] || fail "latest.json sha256 mismatch"
    [ "$(jq -r '.version' "$out")" = "9.9.9" ] || fail "latest.json version mismatch"
}

for t in checkout version build scan setup phone_lock weak_framework sign_apk sign_mac tools minos mac_icon sums manifest; do
    "test_$t"
done
if [ "$failed" -ne 0 ]; then
    exit 1
fi
echo "package.sh: every check holds"
