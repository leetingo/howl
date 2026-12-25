#!/bin/bash
# Tests the checks of package.sh on stub tools and small files, without
# building a package. Prints what failed and exits 1, or exits 0. A test
# whose tool this machine lacks says NOT RUN: some come with macOS alone.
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

# Fails, and says that the calling test does not run, when one of the tools
# $@ is missing.
needs() {
    local tool
    for tool; do
        if ! command -v "$tool" >/dev/null; then
            echo "NOT RUN: package-test.sh ${FUNCNAME[1]}: no $tool"
            return 1
        fi
    done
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

test_release() {
    # rev.rs, writing revision $1. Between releases it writes one that
    # RELEASES lacks.
    rev_rs() {
        sed "s/^\\(pub const WIRE_REV: u16 = \\)[0-9]*/\\1$1/" "$here/../crates/howl-proto/src/rev.rs" >"$tmp/rev.rs"
    }
    local all=(mac windows android ios server bot)
    rev_rs 9
    version=0.1.14 run check_release "$tmp/rev.rs" "${all[@]}" || fail "0.1.14 with its revision failed: $(cat "$tmp/err")"
    version=99.9.9 run check_release "$tmp/rev.rs" "${all[@]}" && fail "a release that RELEASES lacks passed"
    rev_rs 10
    version=0.1.14 run check_release "$tmp/rev.rs" ios || fail "a phone app between releases failed: $(cat "$tmp/err")"
    version=0.1.14 run check_release "$tmp/rev.rs" "${all[@]}" && fail "0.1.14 with a later revision passed"
    rg -qF "revision 10" "$tmp/err" && rg -qF "says 9" "$tmp/err" || fail "the revisions' report: $(cat "$tmp/err")"
}

# A package of kind $2 at $1 holding the file content $3 and the notices $4.
package_with() {
    local files=$tmp/pack
    rm -rf "$files"
    mkdir -p "$files/app"
    printf '%s' "$3" >"$files/app/bin"
    echo MIT >"$files/app/LICENSE"
    printf '%s' "${4-notices}" >"$files/app/$notices"
    case $2 in
        zip) (cd "$files" && zip -qr "$1" app) ;;
        tar.gz) tar -czf "$1" -C "$files" app ;;
        dmg) hdiutil create -quiet -ov -volname T -srcfolder "$files" -format UDZO "$1" ;;
    esac
}

test_scan() {
    local kind
    for kind in zip tar.gz dmg; do
        [ "$kind" != dmg ] || needs hdiutil || continue
        package_with "$tmp/home.$kind" "$kind" "x$HOME/.cargo/registry/src/lib.rs"
        run scan_package "$tmp/home.$kind" && fail "a $kind with the home path passed"
        rg -q 'app/bin' "$tmp/err" || fail "the $kind's report names no file"
        package_with "$tmp/clean.$kind" "$kind" "/home/.cargo/registry/src/lib.rs writing$(id -un)objects"
        run scan_package "$tmp/clean.$kind" || fail "a clean $kind failed: $(cat "$tmp/err")"
        package_with "$tmp/bare.$kind" "$kind" x ""
        run scan_package "$tmp/bare.$kind" && fail "a $kind without notices passed"
        rg -qF "bare.$kind holds no $notices" "$tmp/err" || fail "the $kind's report: $(cat "$tmp/err")"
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
    needs makensis || return
    # makensis warns of a file named setup.exe alone.
    local stage=$tmp/setup setup=$tmp/Howl-9.9.9-windows-x64-setup.exe
    mkdir -p "$stage"
    printf 'MZ' >"$stage/Howl.exe"
    cp "$here/../LICENSE" "$stage/"
    version=9.9.9 scheme=howl run make_setup "$stage" "$setup" -DPLAIN >/dev/null 2>&1 &&
        fail "an installer without notices was made"
    echo "notices of the installer" >"$stage/$notices"
    version=9.9.9 scheme=howl run make_setup "$stage" "$setup" -DPLAIN >/dev/null ||
        fail "makensis failed: $(cat "$tmp/err")"
    rg -qaF "notices of the installer" "$setup" || fail "the installer holds no notices"
    # The folders of the build are in $tmp: no path of them is in the installer.
    HOME=$tmp run scan_package "$setup" || fail "the installer holds a path of its build: $(cat "$tmp/err")"
}

# The licences each target's package gets, from the workspace as it is.
test_licences() {
    local crate target want text dir=$tmp/licences
    mkdir -p "$dir"
    export CARGO_NET_OFFLINE=true
    while read -r crate target want; do
        if ! run put_licences "$dir" "$crate" "$target"; then
            if rg -qF "no COPYING of MinGW-w64" "$tmp/err"; then
                echo "NOT RUN: package-test.sh test_licences of $crate for $target: no COPYING of MinGW-w64"
                continue
            fi
            fail "no licences of $crate for $target: $(cat "$tmp/err")"
            continue
        fi
        cmp -s "$here/../LICENSE" "$dir/LICENSE" || fail "$crate for $target has another LICENSE"
        for text in "Rust standard library" ${want//,/ }; do
            rg -qF -e "$text" "$dir/$notices" || fail "the notices of $crate for $target lack $text"
        done
        run search "$dir" -F -e "$HOME" | rg -q . && fail "the notices of $crate for $target hold the home path"
    done <<'END'
howl-desktop aarch64-apple-darwin opus/COPYING,rnnoise/COPYING,silero/LICENSE,icons/LICENSE,WebRTC,oniguruma/COPYING,katex.LICENSE,TypeScript/LICENSE,LICENSE-BoringSSL,libwebp-sys
howl-desktop x86_64-pc-windows-gnu opus/COPYING,rnnoise/COPYING,silero/LICENSE,icons/LICENSE,WebRTC,mingw-w64,libwebp-sys
howl-mobile aarch64-linux-android opus/COPYING,rnnoise/COPYING,silero/LICENSE,icons/LICENSE,WebRTC,nsh-platform-android,libwebp-sys
howl-mobile aarch64-apple-ios opus/COPYING,rnnoise/COPYING,silero/LICENSE,icons/LICENSE,WebRTC,nsh-platform-ios,libwebp-sys
howl-server x86_64-unknown-linux-gnu LICENSE-BoringSSL
howl-server aarch64-unknown-linux-gnu LICENSE-BoringSSL
howl-bot aarch64-apple-darwin LICENSE-BoringSSL
howl-bot x86_64-pc-windows-gnu LICENSE-BoringSSL,mingw-w64
END
    run put_licences "$dir" howl-none aarch64-apple-darwin && fail "a crate that is not there has notices"
    unset CARGO_NET_OFFLINE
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

test_nsh() {
    printf 'version = 4\n\n[[package]]\nname = "nsh-core"\nversion = "0.9.0"\n\n[[package]]\nname = "nsh-macros"\nversion = "0.9.0"\n' >"$tmp/nsh.lock"
    stub nsh 'echo "nsh 0.9.0 (24aaed6)"'
    run check_nsh "$tmp/nsh.lock" || fail "nsh 0.9.0 for crates 0.9.0 failed: $(cat "$tmp/err")"
    stub nsh 'echo "nsh 0.8.1 (1234567)"'
    run check_nsh "$tmp/nsh.lock" && fail "nsh 0.8.1 for crates 0.9.0 passed"
    rg -qF "nsh 0.8.1" "$tmp/err" && rg -qF "0.9.0" "$tmp/err" || fail "the nsh report: $(cat "$tmp/err")"
    printf '\n[[package]]\nname = "nsh-base"\nversion = "0.8.1"\n' >>"$tmp/nsh.lock"
    run check_nsh "$tmp/nsh.lock" && fail "crates of two nsh versions passed"
    rm -f "$tmp/bin/nsh"
}

test_nsh_json() {
    printf '{"name": "Howl", "version": "9.9.9", "build": 9009009}' >"$tmp/nsh.json"
    version=9.9.9 build=9009009 run check_nsh_json "$tmp/nsh.json" ||
        fail "a matching nsh.json failed: $(cat "$tmp/err")"
    version=9.9.10 build=9009010 run check_nsh_json "$tmp/nsh.json" && fail "nsh.json 9.9.9 passed for 9.9.10"
    rg -qF "9.9.10" "$tmp/err" || fail "the nsh.json report: $(cat "$tmp/err")"
    version=9.9.9 build=9009010 run check_nsh_json "$tmp/nsh.json" && fail "nsh.json build 9009009 passed for 9009010"
    printf '{"name": "Howl"}' >"$tmp/nsh.json"
    version=9.9.9 build=9009009 run check_nsh_json "$tmp/nsh.json" && fail "an nsh.json without version passed"
    (read_version && read_build "$version" && check_nsh_json "$here/../apps/mobile/nsh.json") ||
        fail "apps/mobile/nsh.json differs from the workspace's version"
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
    stub rustup 'printf "%s\n" x86_64-pc-windows-gnu x86_64-unknown-linux-gnu aarch64-unknown-linux-gnu aarch64-apple-darwin'
    HOWL_UPDATE_KEY=$tmp/no-key run check_tools windows server bot ||
        fail "the tools of windows, server and bot failed: $(cat "$tmp/err")"
    HOWL_UPDATE_KEY=$tmp/no-key run check_tools mac windows android ios server && fail "a release passed without the update key"
    rg -qxF "  $tmp/no-key" "$tmp/err" || fail "the report does not name the update key: $(cat "$tmp/err")"
    rm "$tmp/bin/zig" "$tmp/bin/makensis"
    stub rustup 'echo x86_64-pc-windows-gnu'
    # Only the stubs and the tools every target needs: this machine's own
    # zig and makensis are out of sight.
    mkdir -p "$tmp/base"
    for tool in git cargo jq rg shasum unzip awk python3; do
        ln -s "$(command -v "$tool")" "$tmp/base/$tool"
    done
    PATH=$tmp/bin:$tmp/base run check_tools windows server bot && fail "missing tools passed"
    for tool in zig makensis "the Rust target aarch64-unknown-linux-gnu" "the Rust target aarch64-apple-darwin"; do
        rg -qxF "  $tool" "$tmp/err" || fail "the report does not name $tool: $(cat "$tmp/err")"
    done
    rg -qF "zig-" "$tmp/err" && fail "the report names a tool that is there"
    # A machine with no Android tools: the report names each path. An empty
    # ANDROID_NDK_HOME hides the caller's NDK, as package.sh treats empty
    # as unset.
    HOME=$tmp ANDROID_HOME=$tmp/sdk ANDROID_NDK_HOME= JAVA_HOME=$tmp/jdk run check_tools android &&
        fail "android passed without its tools"
    for tool in "$tmp/jdk/bin/java" "$tmp/sdk/ndk/<version>" "$tmp/sdk/build-tools/<version>/apksigner" \
        "$tmp/.howl-release/howl-release.p12"; do
        rg -qxF "  $tool" "$tmp/err" || fail "the report does not name $tool: $(cat "$tmp/err")"
    done
    rm -f "$tmp"/bin/*
}

test_minos() {
    needs lipo vtool || return
    lipo /usr/bin/true -thin arm64e -output "$tmp/true"
    vtool -set-build-version macos "$mac_min" "$mac_min" -replace -output "$tmp/min" "$tmp/true" 2>/dev/null
    vtool -set-build-version macos 11.0 "$mac_min" -replace -output "$tmp/old" "$tmp/true" 2>/dev/null
    run check_minos "$tmp/min" || fail "a binary for macOS $mac_min failed: $(cat "$tmp/err")"
    run check_minos "$tmp/old" && fail "a binary for macOS 11.0 passed"
    rg -qF "built for macOS 11.0, not $mac_min" "$tmp/err" || fail "the report: $(cat "$tmp/err")"
}

test_mac_icon() {
    needs xcrun plutil || return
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

test_tar() {
    needs xattr || return
    local stage=$tmp/tar
    mkdir -p "$stage/app"
    echo x >"$stage/app/bin"
    xattr -w app.howl.test x "$stage/app/bin"
    COPYFILE_DISABLE=1 run pack_tar "$stage" app || fail "pack_tar failed: $(cat "$tmp/err")"
    [ "$(tar -tzf "$dist/app.tar.gz" | tr '\n' ' ')" = "app/ app/bin " ] ||
        fail "the archive holds other files: $(tar -tzf "$dist/app.tar.gz")"
    gzip -dc "$dist/app.tar.gz" | rg -qa 'xattr' && fail "the archive holds extended attributes"
    tar -tvzf "$dist/app.tar.gz" | rg -qF "$(id -un)" && fail "the archive names this user"
    rm "$dist/app.tar.gz"
}

test_manifest() {
    local d=$tmp/manifest-dist k=$tmp/update.key out=$tmp/manifest-dist/latest.json cargo sha
    mkdir -p "$d"
    printf 'fake-exe' >"$d/Howl-9.9.9-windows-x64-setup.exe"
    printf 'fake-dmg' >"$d/Howl-9.9.9.dmg"
    printf 'fake' | tee "$d"/Howl-9.9.9.{apk,ipa} >/dev/null
    cargo=$(command -v cargo)
    "$cargo" run --quiet --locked --offline --manifest-path "$here/../Cargo.toml" \
        -p howl-proto --example sign_update -- keygen "$k" >/dev/null || {
        fail "sign_update keygen failed"
        return
    }
    # Signs this run's packages with the key $1.
    sign_run() (
        dist=$d version=9.9.9
        HOWL_UPDATE_KEY=$1 run write_manifest "${@:2}" >/dev/null
    )
    local all=(mac windows android ios server bot)
    sign_run "$tmp/no-key" "${all[@]}" && fail "a run without the update key passed"
    rg -qF "$tmp/no-key" "$tmp/err" || fail "the report does not name the update key: $(cat "$tmp/err")"
    [ -e "$out" ] && fail "a run without the update key wrote latest.json"
    # sign_update takes a key that the apps do not trust only when told to.
    stub cargo "exec '$cargo' \"\$@\" --allow-other-key"
    sign_run "$k" "${all[@]}" && fail "a run that lost the server's packages passed"
    rg -qF "howl-server-9.9.9-linux-aarch64.tar.gz" "$tmp/err" || fail "the report does not name them: $(cat "$tmp/err")"
    [ -e "$out" ] && fail "a run that lost a package wrote latest.json"
    printf 'fake' | tee "$d"/howl-server-9.9.9-linux-{x86_64,aarch64}.tar.gz >/dev/null
    sign_run "$tmp/no-key" server bot || fail "a run of some targets failed at latest.json: $(cat "$tmp/err")"
    (team=true && sign_run "$tmp/no-key" "${all[@]}") || fail "a --team run failed at latest.json: $(cat "$tmp/err")"
    [ -e "$out" ] && fail "a run without every target wrote latest.json"
    sign_run "$k" "${all[@]}" || fail "write_manifest failed: $(cat "$tmp/err")"
    rm -f "$tmp/bin/cargo"
    [ -s "$out" ] || fail "latest.json missing"
    sha=$(shasum -a 256 "$d/Howl-9.9.9.dmg" | awk '{print $1}')
    [ "$(jq -r '.assets["macos-arm64"].sha256' "$out")" = "$sha" ] || fail "latest.json sha256 mismatch"
    [ "$(jq -r '.version' "$out")" = "9.9.9" ] || fail "latest.json version mismatch"
}

for t in checkout version build release scan setup licences phone_lock nsh nsh_json weak_framework sign_apk sign_mac tools minos mac_icon sums tar manifest; do
    "test_$t"
done
if [ "$failed" -ne 0 ]; then
    exit 1
fi
echo "package.sh: every check holds"
