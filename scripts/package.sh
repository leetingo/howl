#!/bin/bash
# Builds the release packages of the workspace version into target/dist.
#
# Usage: scripts/package.sh [--team] [mac] [windows] [android] [ios] [server]
#        scripts/package.sh scan <package>...
# With no target it builds all five. Each run empties target/dist first,
# so it holds this run's packages and SHA256SUMS.txt for them alone.
# `scan` checks finished packages for paths of this machine, as each run
# does. In an installer it reads only what is stored uncompressed: a run
# scans an uncompressed twin of it.
#
#   mac      Howl-<v>.dmg: Howl.app for Apple silicon, macOS 14 or later,
#            ad hoc signed. --team signs it with the Apple Development
#            identity of team $HOWL_TEAM instead, for the operator's own
#            Macs: that dmg goes to target/own, never to target/dist.
#   windows  Howl-<v>-windows-x64.zip: Howl.exe for x86_64-pc-windows-gnu,
#            linked by MinGW-w64 (x86_64-w64-mingw32-gcc). Next to it
#            Howl-<v>-windows-x64-setup.exe, the same files in an
#            installer for the current user that makensis builds from
#            scripts/windows-setup.nsi.
#   android  Howl-<v>.apk: arm64-v8a, signed with the release key
#            ~/.howl-release/howl-release.p12. Its password comes from the
#            login keychain and shows on no command line and in no trace.
#   ios      Howl-<v>.ipa: unsigned, for SideStore, which signs it.
#   server   howl-server-<v>-linux-x86_64.tar.gz and
#            howl-server-<v>-linux-aarch64.tar.gz: glibc 2.28 or later,
#            cross-built with cargo-zigbuild and zig.
#
# The apps keep the identifiers of the releases before them (Mac and
# Android app.howl, iPhone app.howl.ios), so each installs over the one
# before, and claim the scheme of invite links. Every package holds
# LICENSE.
#
# Release checklist:
# 1. Version PR: raise `version` in [workspace.package] of Cargo.toml and
#    commit the Cargo.lock that the next build writes.
# 2. On the merge commit, in a clean checkout: scripts/package.sh
# 3. Before a server update: howl-server backup --db <db> <new file>
# 4. Tag v<version>, create the GitHub release with Chinese notes, and
#    upload target/dist (including SHA256SUMS.txt and signed latest.json
#    using ~/.howl-release/howl-update.key). Compare the uploaded digests
#    with SHA256SUMS.txt.
set -euo pipefail

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)
dist=$root/target/dist
own=$root/target/own
work=$root/target/package
# Release builds only: a C build script that ignores a change of CFLAGS
# (libopus') would keep objects other builds made without the maps below.
# nsh builds the phone app's crate here too, not in apps/mobile/target.
build_dir=$root/target/release-build
# nsh builds the phone app in a workspace it writes here, with a lock of
# its own.
phone_lock=$root/apps/mobile/.nsh/rust/Cargo.lock
mac_id=app.howl
# The oldest macOS Howl.app runs on, for its binary and its Info.plist:
# howl-video asks ScreenCaptureKit for SCShareableContent infoForFilter,
# which macOS 14 brought.
mac_min=14.0
android_id=app.howl
ios_id=app.howl.ios
repo=leetingo/howl
team=false
# The packages of this run in target/dist, by name.
built=()

# Fails unless $1 is the top of a git checkout with nothing changed: a
# release comes from one commit.
check_checkout() {
    local top
    if ! top=$(git -C "$1" rev-parse --show-toplevel 2>/dev/null) || [ "$top" != "$1" ]; then
        echo "$1 is no git checkout: a release comes from a commit" >&2
        return 1
    fi
    if [ -n "$(git -C "$1" status --porcelain)" ]; then
        echo "the checkout has changes: a release comes from a commit" >&2
        return 1
    fi
}

# Fails unless $1 is x.y.z.
check_version() {
    if ! [[ $1 =~ ^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$ ]]; then
        echo "version \"$1\": a release is x.y.z" >&2
        return 1
    fi
}

# Sets version to the one every crate takes from the workspace.
read_version() {
    version=$(cargo metadata --locked --no-deps --format-version 1 --manifest-path "$root/Cargo.toml" |
        jq -r '[.packages[].version] | unique | if length == 1 then .[0] else "crates differ: \(join(", "))" end')
    check_version "$version"
}

# Sets build to the build number of every package (CFBundleVersion,
# versionCode), derived from SemVer $1 (defaults to $version):
# major * 1_000_000 + minor * 1_000 + patch (e.g. 0.1.0 -> 1000,
# 0.1.1 -> 1001, 1.2.3 -> 1002003). Fits Android's 2100000000 cap
# and stays strictly monotonic across releases regardless of git history.
read_build() {
    local v=${1:-$version} major minor patch
    check_version "$v"
    IFS=. read -r major minor patch <<<"$v"
    if (( minor >= 1000 || patch >= 1000 )); then
        echo "version \"$v\": minor and patch must be below 1000 for the build number" >&2
        return 1
    fi
    build=$((major * 1000000 + minor * 1000 + patch))
}

# Sets scheme to the scheme of invite links, as the phone app claims it.
read_scheme() {
    scheme=$(jq -r '.schemes | if length == 1 then .[0] else error("one scheme") end' "$root/apps/mobile/nsh.json")
}

# Prints the files under $1 that rg finds the pattern of options $2... in,
# read as bytes and as UTF-16, which Windows keeps strings in. Fails only
# when rg does.
search() {
    local dir=$1 encoding
    shift
    for encoding in none utf-16le; do
        rg -uuu -a -l -E "$encoding" "$@" -- "$dir" || [ $? -eq 1 ] || return 2
    done
}

# Fails when a file in package $1 holds this machine's home directory or
# the user's name. Unpacks it under $work first.
scan_package() {
    local package=$1 dir=$work/scan hits status=0
    rm -rf "$dir"
    mkdir -p "$dir/files"
    case $package in
        *.dmg) hdiutil attach -quiet -nobrowse -readonly -noautoopen -mountpoint "$dir/files" "$package" ;;
        *.zip | *.apk | *.ipa) unzip -q "$package" -d "$dir/files" ;;
        *.tar.gz) tar -xzf "$package" -C "$dir/files" ;;
        *.exe)
            # UTF-16 strings can start at odd offsets, as the uninstaller's
            # in an NSIS installer do: in a copy one byte shorter they start
            # at even ones, where a UTF-16 reader looks.
            cp "$package" "$dir/files/"
            tail -c +2 "$package" >"$dir/files/$(basename "$package")+1"
            ;;
        *)
            echo "$package: no package this script makes" >&2
            return 1
            ;;
    esac
    # The name as a word: inside one ("writing objects") it is no trace of
    # this machine.
    hits=$(search "$dir/files" -F -e "$HOME" && search "$dir/files" -F -w -e "$(id -un)") || status=$?
    if [[ $package == *.dmg ]]; then
        hdiutil detach -quiet "$dir/files"
    fi
    rm -rf "$dir"
    if [ "$status" -ne 0 ]; then
        echo "$package: the scan failed" >&2
        return 1
    fi
    if [ -n "$hits" ]; then
        echo "$(basename "$package") holds a path of this machine or the user's name in:" >&2
        sed -e "s|^$dir/files/|  |" <<<"$hits" | sort -u >&2
        return 1
    fi
}

# Scans the package $1 of this run and counts it among the release's.
record() {
    scan_package "$1"
    built+=("$(basename "$1")")
}

# Prints "name version" for each package of the Cargo.lock $1.
lock_versions() {
    [ -r "$1" ] || {
        echo "cannot read lock file: $1" >&2
        return 1
    }
    awk '/^name = / {name = $3} /^version = / && name != "" {print name, $3}' "$1" | tr -d '"'
}

# Fails when the phone's lock $2 takes another version of a crate than the
# root lock $1, where cargo could take the root's: one of the same major
# version, or of the same minor for 0.x. Crates only the phone builds, and
# other major versions, are the phone's own.
check_phone_lock() {
    local root_versions phone_versions drift
    root_versions=$(lock_versions "$1") || return 1
    phone_versions=$(lock_versions "$2") || return 1
    drift=$(awk 'function compat(v, p) {
            sub(/[-+].*/, "", v)
            split(v, p, ".")
            return p[1] != "0" ? p[1] : p[2] != "0" ? "0." p[2] : v
        }
        FNR == 1 {file++}
        NF < 2 {next}
        {key = $1 " " compat($2)}
        file == 1 {
            has_key[key] = 1
            if (!((key, $2) in locked)) {
                locked[key, $2] = 1
                list[key] = (key in list) ? list[key] ", " $2 : $2
            }
            next
        }
        (key in has_key) && !((key, $2) in locked) {print $1, $2, "for", list[key]}' \
        <(printf '%s\n' "$root_versions") <(printf '%s\n' "$phone_versions")) || return 1
    if [ -n "$drift" ]; then
        echo "the phone app's lock takes other versions than Cargo.lock:" >&2
        echo "$drift" >&2
        return 1
    fi
}

# Runs `nsh package` for the phone app with $@. nsh's workspace starts
# from the root's lock, so cargo keeps every version the root locks.
nsh_package() {
    mkdir -p "$(dirname "$phone_lock")"
    cp "$root/Cargo.lock" "$phone_lock"
    (cd "$root/apps/mobile" && nsh package --app-version "$version" --build "$build" "$@")
    check_phone_lock "$root/Cargo.lock" "$phone_lock"
}

# Fails unless the Mach-O binary $1 needs macOS $mac_min, as Howl.app's
# Info.plist says.
check_minos() {
    local minos
    minos=$(vtool -show-build "$1" | awk '$1 == "minos" {print $2}' | sort -u)
    if [ "$minos" != "$mac_min" ]; then
        echo "$(basename "$1") is built for macOS ${minos:-unknown}, not $mac_min as its Info.plist says" >&2
        return 1
    fi
}

# Sets the paths of the Android tools that package_android uses.
android_paths() {
    : "${ANDROID_HOME:=$HOME/android-tools/sdk}"
    : "${JAVA_HOME:=$HOME/android-tools/jdk/Contents/Home}"
    # CMake, which builds libopus, finds the NDK only through this.
    : "${ANDROID_NDK_HOME:=$(find "$ANDROID_HOME/ndk" -mindepth 1 -maxdepth 1 2>/dev/null | sort -V | tail -1)}"
    android_tools=$(find "$ANDROID_HOME/build-tools" -mindepth 1 -maxdepth 1 2>/dev/null | sort -V | tail -1)
    keystore=$HOME/.howl-release/howl-release.p12
}

# Fails, naming every one, when a tool or file that the targets $@ need is
# missing, so a run stops before its first build, not at the target that
# needs it.
check_tools() {
    local need=(git cargo jq rg shasum unzip awk) files=() rust_targets=() target missing=() tool
    for target; do
        case $target in
            mac)
                need+=(hdiutil codesign plutil vtool)
                # Xcode's, not on the PATH: it builds Howl.app's icon.
                xcrun --find actool >/dev/null 2>&1 || missing+=(actool)
                if $team; then
                    need+=(security openssl)
                fi
                ;;
            windows)
                need+=(x86_64-w64-mingw32-gcc x86_64-w64-mingw32-objdump x86_64-w64-mingw32-windres makensis zip)
                rust_targets+=(x86_64-pc-windows-gnu)
                ;;
            android)
                need+=(nsh zip security)
                android_paths
                files+=("$JAVA_HOME/bin/java" "${ANDROID_NDK_HOME:-$ANDROID_HOME/ndk/<version>}"
                    "${android_tools:=$ANDROID_HOME/build-tools/<version>}/apksigner"
                    "$android_tools/zipalign" "$android_tools/aapt2" "$keystore")
                rust_targets+=(aarch64-linux-android)
                ;;
            ios)
                need+=(nsh zip plutil otool)
                rust_targets+=(aarch64-apple-ios)
                ;;
            server)
                need+=(cargo-zigbuild zig strings tar)
                rust_targets+=(x86_64-unknown-linux-gnu aarch64-unknown-linux-gnu)
                ;;
        esac
    done
    for tool in "${need[@]}"; do
        command -v "$tool" >/dev/null || missing+=("$tool")
    done
    for tool in ${files[@]+"${files[@]}"}; do
        [ -e "$tool" ] || missing+=("$tool")
    done
    if [ ${#rust_targets[@]} -gt 0 ]; then
        local installed=
        installed=$(rustup target list --installed) || missing+=(rustup)
        for tool in "${rust_targets[@]}"; do
            rg -qxF -e "$tool" <<<"$installed" || missing+=("the Rust target $tool")
        done
    fi
    if [ ${#missing[@]} -gt 0 ]; then
        echo "missing for $*:" >&2
        printf '  %s\n' "${missing[@]}" >&2
        return 1
    fi
}

# Signs Howl.app at $1: ad hoc, or with --team with the Apple Development
# identity of team $HOWL_TEAM. Tracing stays off, and no message names the
# team or the identity: logs get shared.
sign_mac() (
    set +x
    if ! $team; then
        codesign --force --sign - --timestamp=none "$1"
        return
    fi
    if ! [[ ${HOWL_TEAM:-} =~ ^[A-Z0-9]{10}$ ]]; then
        echo "--team needs HOWL_TEAM, a team ID of 10 capital letters and digits" >&2
        return 1
    fi
    local sha pem identity=
    for sha in $(security find-identity -v -p codesigning | awk '/"Apple Development: / && $2 ~ /^[0-9A-F]{40}$/ {print $2}'); do
        pem=$(security find-certificate -a -Z -p |
            awk -v h="SHA-1 hash: $sha" '$0 == h {on = 1; next} on && /^-----BEGIN/ {p = 1} p {print} p && /^-----END/ {exit}')
        if openssl x509 -noout -subject <<<"$pem" | rg -q "OU ?= ?$HOWL_TEAM([,/]|$)"; then
            identity=$sha
            break
        fi
    done
    if [ -z "$identity" ]; then
        echo "the keychain has no Apple Development identity of the team HOWL_TEAM names" >&2
        return 1
    fi
    if ! codesign --force --sign "$identity" --timestamp=none "$1" 2>/dev/null; then
        echo "codesign failed with the team's identity" >&2
        return 1
    fi
)

# Signs the APK $1 into $2 with the release key. apksigner reads the
# password from its environment, so no command line, which ps shows,
# holds it; tracing stays off, as `bash -x` would print it.
sign_apk() (
    set +x
    local password
    password=$(security find-generic-password -a howl-release -s howl-release-keystore -w)
    HOWL_KEYSTORE_PASSWORD=$password "$apksigner" sign --ks "$keystore" --ks-key-alias howl \
        --ks-pass env:HOWL_KEYSTORE_PASSWORD --key-pass env:HOWL_KEYSTORE_PASSWORD \
        --v4-signing-enabled false --out "$2" "$1"
)

# Builds the product icon into Howl.app at $1: Assets.car for macOS 26,
# whose Dock, Finder and notifications draw its glass, and Howl.icns for
# older macOS. A bundle without them shows the generic app icon there.
# apps/desktop/mac/Howl.icon is the Icon Composer document, its layers the
# phone's, which actool takes only as files in it, not as links.
mac_icon() {
    local doc=$work/mac-icon/Howl.icon
    rm -rf "$work/mac-icon"
    mkdir -p "$doc/Assets" "$1/Contents/Resources"
    cp "$root/apps/desktop/mac/Howl.icon/icon.json" "$doc/"
    cp "$root/apps/mobile/icon/background.png" "$root/apps/mobile/icon/foreground.png" "$doc/Assets/"
    xcrun actool "$doc" --compile "$1/Contents/Resources" --app-icon Howl --platform macosx \
        --target-device mac --minimum-deployment-target "$mac_min" \
        --output-partial-info-plist "$work/mac-icon/Info.plist" >/dev/null
}

package_mac() {
    MACOSX_DEPLOYMENT_TARGET=$mac_min cargo build --locked --release -p howl-desktop
    local stage=$work/mac app=$work/mac/Howl.app out=$dist
    if $team; then
        out=$own
    fi
    rm -rf "$stage"
    mkdir -p "$app/Contents/MacOS" "$out"
    cp "$build_dir/release/howl-desktop" "$app/Contents/MacOS/Howl"
    check_minos "$app/Contents/MacOS/Howl"
    mac_icon "$app"
    cat >"$app/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleExecutable</key><string>Howl</string>
    <key>CFBundleIdentifier</key><string>$mac_id</string>
    <key>CFBundleName</key><string>Howl</string>
    <key>CFBundleIconFile</key><string>Howl</string>
    <key>CFBundleIconName</key><string>Howl</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>$version</string>
    <key>CFBundleVersion</key><string>$build</string>
    <key>CFBundleURLTypes</key>
    <array>
        <dict>
            <key>CFBundleURLName</key><string>$mac_id.invite</string>
            <key>CFBundleURLSchemes</key><array><string>$scheme</string></array>
        </dict>
    </array>
    <key>LSMinimumSystemVersion</key><string>$mac_min</string>
    <key>NSHighResolutionCapable</key><true/>
    <key>CFBundleDevelopmentRegion</key><string>en</string>
    <key>CFBundleLocalizations</key><array><string>en</string><string>zh-Hans</string></array>
    <key>NSMicrophoneUsageDescription</key><string>Howl uses the microphone when you talk in a voice channel.</string>
</dict>
</plist>
EOF
    # The system asks for the microphone in its own language, not the app's.
    mkdir -p "$app/Contents/Resources/zh-Hans.lproj"
    cat >"$app/Contents/Resources/zh-Hans.lproj/InfoPlist.strings" <<EOF
"NSMicrophoneUsageDescription" = "在语音频道中说话时需要使用麦克风。";
EOF
    plutil -lint -s "$app/Contents/Info.plist" "$app/Contents/Resources/zh-Hans.lproj/InfoPlist.strings"
    sign_mac "$app"
    codesign --verify --strict "$app"
    cp LICENSE "$stage/"
    ln -s /Applications "$stage/Applications"
    hdiutil create -quiet -ov -volname Howl -srcfolder "$stage" -format UDZO "$out/Howl-$version.dmg"
    if $team; then
        scan_package "$out/Howl-$version.dmg"
        echo "$out/Howl-$version.dmg: signed for the team's Macs, not for a release"
    else
        record "$out/Howl-$version.dmg"
    fi
}

package_windows() {
    local target=x86_64-pc-windows-gnu
    cargo build --locked --release -p howl-desktop --target "$target"
    local name=Howl-$version-windows-x64
    local stage=$work/windows/$name
    rm -rf "$work/windows"
    mkdir -p "$stage"
    cp "$build_dir/$target/release/howl-desktop.exe" "$stage/Howl.exe"
    cp LICENSE "$stage/"
    # The GNU toolchain can link its own runtime as DLLs, which users' PCs
    # do not have.
    local runtime
    runtime=$(x86_64-w64-mingw32-objdump -p "$stage/Howl.exe" | rg -io 'DLL Name: (libgcc\S*|libwinpthread\S*|libstdc\S*)' || true)
    if [ -n "$runtime" ]; then
        echo "Howl.exe needs MinGW runtime DLLs: $runtime" >&2
        return 1
    fi
    (cd "$work/windows" && zip -qr -X "$dist/$name.zip" "$name")
    record "$dist/$name.zip"
    # The scan reads only what is stored as it is: it reads a twin of the
    # installer with nothing compressed.
    make_setup "$stage" "$work/windows/$name-setup.exe" -DPLAIN
    scan_package "$work/windows/$name-setup.exe"
    make_setup "$stage" "$dist/$name-setup.exe"
    record "$dist/$name-setup.exe"
}

# Builds the Windows installer $2 of Howl.exe and LICENSE in the folder $1,
# with the makensis options $3...
make_setup() {
    local stage=$1 out=$2
    shift 2
    makensis -WX -V2 -INPUTCHARSET UTF8 -DVERSION="$version" -DSCHEME="$scheme" \
        -DSTAGE="$stage" -DOUT="$out" "$@" "$root/scripts/windows-setup.nsi"
}

package_android() {
    android_paths
    export ANDROID_HOME ANDROID_NDK_HOME JAVA_HOME
    export PATH=$JAVA_HOME/bin:$PATH
    local tools=$android_tools
    local apksigner=$tools/apksigner
    # The release key's certificate: an APK signed by another key does not
    # install over the one before.
    local cert=35ce650fdb32bb1b141745fa4971b926de802f8caf782ed61e96474a2fc76a29
    local out=$work/android apk=$dist/Howl-$version.apk
    rm -rf "$out"
    # nsh signs with the debug key; sign_apk signs again with the release
    # key.
    nsh_package --target android --abi arm64-v8a --id "$android_id" -o "$out"
    # No nsh.json key ships a file in assets/. zipalign aligns the native
    # library to 16 KB pages again after the APK changed.
    mkdir -p "$out/add/assets"
    cp LICENSE "$out/add/assets/"
    cp "$out/Howl.apk" "$out/licensed.apk"
    (cd "$out/add" && zip -q -X "$out/licensed.apk" assets/LICENSE)
    "$tools/zipalign" -P 16 -f 4 "$out/licensed.apk" "$out/aligned.apk"
    sign_apk "$out/aligned.apk" "$apk"
    "$tools/zipalign" -c -P 16 4 "$apk"
    if ! "$apksigner" verify --print-certs "$apk" | rg -q "SHA-256 digest: $cert$"; then
        rm -f "$apk"
        echo "$apk is not signed with the release key" >&2
        return 1
    fi
    local manifest
    manifest=$("$tools/aapt2" dump xmltree --file AndroidManifest.xml "$apk")
    if ! rg -qF "A: package=\"$android_id\"" <<<"$manifest" ||
        ! rg -q "android:versionCode\(0x[0-9a-f]+\)=$build$" <<<"$manifest" ||
        ! rg -q "android:scheme\(0x[0-9a-f]+\)=\"$scheme\"" <<<"$manifest"; then
        echo "$apk is not $android_id build $build, or it does not claim $scheme: links" >&2
        return 1
    fi
    record "$apk"
}

# RUSTFLAGS in the environment overrides .cargo/config.toml's target
# rustflags, so iOS device builds keep the weak-link argument explicitly.
ios_rustflags() {
    printf '%s' "${RUSTFLAGS:+$RUSTFLAGS }-C link-arg=-Wl,-weak_framework,ScreenCaptureKit"
}

# Fails unless the Mach-O binary $1 loads framework $2 weakly.
check_weak_framework() {
    local bin=$1 fw=$2 cmd
    cmd=$(otool -l "$bin" | awk -v fw="$fw" '
        $1 == "cmd" {cur = $2}
        $1 == "name" && index($2, "/" fw ".framework/" fw) {print cur}
    ' | sort -u)
    if [ "$cmd" != "LC_LOAD_WEAK_DYLIB" ]; then
        echo "$(basename "$bin") links $fw as ${cmd:-missing}, expected LC_LOAD_WEAK_DYLIB" >&2
        return 1
    fi
}

package_ios() {
    local out=$work/ios
    rm -rf "$out"
    RUSTFLAGS="$(ios_rustflags)" nsh_package --target ios --id "$ios_id" -o "$out"
    local app=$out/Payload/Howl.app
    mkdir "$out/Payload"
    mv "$out/Howl.app" "$out/Payload/"
    cp LICENSE "$app/"
    if [ "$(plutil -extract CFBundleIdentifier raw "$app/Info.plist")" != "$ios_id" ] ||
        [ "$(plutil -extract CFBundleVersion raw "$app/Info.plist")" != "$build" ] ||
        [ "$(plutil -extract CFBundleURLTypes.0.CFBundleURLSchemes.0 raw "$app/Info.plist")" != "$scheme" ]; then
        echo "Howl.app is not $ios_id build $build, or it does not claim $scheme: links" >&2
        return 1
    fi
    check_weak_framework "$app/Howl" ScreenCaptureKit
    (cd "$out" && zip -qry -X "$dist/Howl-$version.ipa" Payload)
    record "$dist/Howl-$version.ipa"
}

package_server() {
    local arch target bin glibc name
    rm -rf "$work/server"
    for arch in x86_64 aarch64; do
        target=$arch-unknown-linux-gnu
        cargo zigbuild --locked --release -p howl-server --target "$target.2.28"
        bin=$build_dir/$target/release/howl-server
        glibc=$(strings "$bin" | sed -n 's/.*GLIBC_\([0-9.]*\).*/\1/p' | sort -uV | tail -1)
        if [ "$(printf '%s\n2.28\n' "$glibc" | sort -V | tail -1)" != 2.28 ]; then
            echo "howl-server for $arch needs glibc $glibc, newer than 2.28" >&2
            return 1
        fi
        name=howl-server-$version-linux-$arch
        mkdir -p "$work/server/$name"
        cp "$bin" LICENSE "$work/server/$name/"
        # Owned by root, with no local user or group name in a public archive.
        tar --uid 0 --gid 0 --numeric-owner -czf "$dist/$name.tar.gz" -C "$work/server" "$name"
        record "$dist/$name.tar.gz"
    done
}

main() {
    if [ "${1:-}" = scan ]; then
        shift
        local package
        for package; do
            scan_package "$package"
        done
        return
    fi
    local targets=() target
    for target; do
        case $target in
            --team) team=true ;;
            mac | windows | android | ios | server) targets+=("$target") ;;
            *)
                echo "unknown target $target: mac, windows, android, ios or server, and --team" >&2
                return 2
                ;;
        esac
    done
    if [ ${#targets[@]} -eq 0 ]; then
        targets=(mac windows android ios server)
    fi
    check_tools "${targets[@]}"
    check_checkout "$root"
    cd "$root"
    read_version
    read_build "$version"
    read_scheme
    if [[ $HOME$root =~ [[:space:]] ]]; then
        echo "the home or the checkout's path has white space, which RUSTFLAGS cannot hold" >&2
        return 1
    fi
    # Binaries name their source files (Rust's panic messages, libopus'
    # asserts): these names stand in for this machine's paths.
    export RUSTFLAGS="--remap-path-prefix=$HOME=/home --remap-path-prefix=$root=/howl"
    export CFLAGS="-ffile-prefix-map=$HOME=/home -ffile-prefix-map=$root=/howl"
    export CXXFLAGS=$CFLAGS
    export CARGO_PROFILE_RELEASE_STRIP=true
    export CARGO_TARGET_DIR=$build_dir
    # No AppleDouble (._*) files in the archives.
    export COPYFILE_DISABLE=1
    rm -rf "$dist"
    mkdir -p "$dist"
    for target in "${targets[@]}"; do
        "package_$target"
    done
    write_sums
    write_manifest
}

# Writes SHA256SUMS.txt for this run's packages, and lists them.
write_sums() {
    if [ ${#built[@]} -eq 0 ]; then
        return
    fi
    (cd "$dist" && shasum -a 256 "${built[@]}" >SHA256SUMS.txt)
    echo "Howl $version ($build) from $(git -C "$root" rev-parse --short HEAD):"
    (cd "$dist" && ls -l "${built[@]}" SHA256SUMS.txt)
}

# Signs latest.json into target/dist when the Ed25519 release key exists.
write_manifest() (
    set +x
    if [ ${#built[@]} -eq 0 ]; then
        return
    fi
    local update_key=${HOWL_UPDATE_KEY:-$HOME/.howl-release/howl-update.key}
    if [ ! -r "$update_key" ]; then
        echo "note: $update_key not found; skipping latest.json" >&2
        return
    fi
    (
        unset RUSTFLAGS CFLAGS CXXFLAGS CARGO_TARGET_DIR
        cargo run --locked --offline --manifest-path "$root/Cargo.toml" \
            -p howl-proto --example sign_update -- \
            sign --key "$update_key" --version "$version" --repo "$repo" \
            --dist "$dist" --out "$dist/latest.json"
    )
    ls -l "$dist/latest.json"
)

# Its test sources it, to call the functions one by one.
if [ "${BASH_SOURCE[0]}" = "$0" ]; then
    main "$@"
fi
