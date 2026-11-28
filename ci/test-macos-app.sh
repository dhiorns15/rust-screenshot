#!/bin/sh
# Checks what installer/macos/build.sh made (in target/macos, or the folder given): RSnip.app's
# Info.plist, icon and signature, that it runs from inside the bundle, and that the disk image and
# the zip hold the app with its signature intact. Nothing here asks for a macOS permission, so it
# runs on GitHub's runners and locally alike.
set -eu
cd "$(dirname "$0")/.."
out=${1:-target/macos}
app=$out/RSnip.app

fail() {
    echo "::error::$1" >&2
    exit 1
}

# The version the app should carry, as build.sh works it out.
version=$(tr -d '\r' <Cargo.toml | sed -n 's/^version = "\(.*\)"/\1/p' | head -1)
version=${RSNIP_VERSION:-$version}
version=${version#v}
name=rsnip-v$version-macos-arm64

echo "== Info.plist"
plist=$app/Contents/Info.plist
plutil -lint "$plist"
key() { plutil -extract "$1" raw -o - "$plist"; }
[ "$(key CFBundleIdentifier)" = io.github.dhiorns15.RSnip ] || fail "Bundle id is $(key CFBundleIdentifier)"
[ "$(key CFBundleExecutable)" = rsnip ] || fail "Executable is $(key CFBundleExecutable)"
[ "$(key CFBundleVersion)" = "$version" ] || fail "CFBundleVersion is $(key CFBundleVersion), not $version"
[ "$(key CFBundleShortVersionString)" = "${version%%-*}" ] || fail "CFBundleShortVersionString is $(key CFBundleShortVersionString)"
for usage in NSCameraUsageDescription NSMicrophoneUsageDescription NSScreenCaptureUsageDescription; do
    [ -n "$(key "$usage")" ] || fail "No $usage"
done

echo "== Icon"
icons=$(mktemp -d "${TMPDIR:-/tmp}/rsnip-check.XXXXXX")
trap 'hdiutil detach -quiet "$icons/mounted" 2>/dev/null || true; rm -rf "$icons"' EXIT
iconutil -c iconset -o "$icons/RSnip.iconset" "$app/Contents/Resources/RSnip.icns"
count=$(ls "$icons/RSnip.iconset" | wc -l | tr -d ' ')
[ "$count" = 10 ] || fail "RSnip.icns has $count images, not 10 (16 to 512 points at 1x and 2x)"

echo "== Signature"
codesign --verify --deep --strict --verbose=2 "$app"
codesign -dv "$app" 2>&1 | grep -q '^Identifier=io.github.dhiorns15.RSnip$' || fail "Signed with another identifier"

echo "== Runs from the bundle"
"$app/Contents/MacOS/rsnip" --system-info >"$icons/info.txt" || fail "rsnip --system-info failed in the bundle"
grep -q "RSnip.app/Contents/MacOS/rsnip" "$icons/info.txt" || fail "System info doesn't name the program in the bundle"

echo "== Disk image"
hdiutil verify -quiet "$out/$name.dmg"
mkdir "$icons/mounted"
hdiutil attach -quiet -nobrowse -readonly -mountpoint "$icons/mounted" "$out/$name.dmg"
ls -l "$icons/mounted"
[ "$(readlink "$icons/mounted/Applications")" = /Applications ] || fail "No link to Applications in the disk image"
codesign --verify --deep --strict "$icons/mounted/RSnip.app"
hdiutil detach -quiet "$icons/mounted"

echo "== Zip"
ditto -x -k "$out/$name.zip" "$icons/unzipped"
[ "$(ls "$icons/unzipped")" = RSnip.app ] || fail "The zip doesn't hold RSnip.app alone"
codesign --verify --deep --strict "$icons/unzipped/RSnip.app"
cmp "$app/Contents/MacOS/rsnip" "$icons/unzipped/RSnip.app/Contents/MacOS/rsnip"

echo "RSnip.app, $name.dmg and $name.zip are as they should be."
