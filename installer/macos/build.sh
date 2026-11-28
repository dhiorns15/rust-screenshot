#!/bin/sh
# Builds RSnip for macOS from a built rsnip (`cargo build --release` first):
#
#   installer/macos/build.sh target/release/rsnip [out]   RSnip.app, the disk image and the zip
#   installer/macos/build.sh --zip [out]                   only the zip again, from the RSnip.app there
#
# into out (target/macos if not given): RSnip.app, rsnip-vX.Y.Z-macos-arm64.dmg for people to
# install from, and rsnip-vX.Y.Z-macos-arm64.zip of the app for RSnip's updater. The version is
# RSNIP_VERSION (v0.5.3-rc2, as the release workflow sets it from the tag) or Cargo.toml's.
#
# It signs with CODESIGN_IDENTITY, or ad hoc ("-") if that isn't set. Ad hoc is enough to run on
# Apple Silicon, but macOS knows an ad-hoc signed app only by its code's hash: it gives each new
# build its own Screen Recording, Camera and Accessibility permissions and Keychain access, so
# after an update people allow them again, and it warns that a downloaded copy is from an
# unidentified developer. A certificate (Developer ID, or one of your own, as long as it stays the
# same) makes macOS know RSnip by the certificate and its bundle id instead, across builds; it's
# signed with the hardened runtime then, as notarization requires (see docs/building.md).
set -eu

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
id=io.github.dhiorns15.RSnip
identity=${CODESIGN_IDENTITY:--}

zip_only=
if [ "${1:-}" = --zip ]; then
    zip_only=1
elif [ -f "${1:-}" ]; then
    bin=$1
else
    sed -n '2,6p' "$0" | sed 's/^# \{0,1\}//' >&2
    exit 2
fi
out=${2:-$root/target/macos}
mkdir -p "$out"
out=$(cd "$out" && pwd)
app=$out/RSnip.app

# 0.5.3, or 0.5.3-rc2 for a release candidate. macOS takes only X.Y.Z as the app's version
# (CFBundleShortVersionString), so the candidate's number goes in CFBundleVersion, which About
# RSnip shows beside it: "Version 0.5.3 (0.5.3-rc2)".
version=$(tr -d '\r' <"$root/Cargo.toml" | sed -n 's/^version = "\(.*\)"/\1/p' | head -1)
version=${RSNIP_VERSION:-$version}
version=${version#v}
if ! printf '%s\n' "$version" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+(-rc[0-9]+)?$'; then
    echo "Version $version isn't X.Y.Z or X.Y.Z-rcN" >&2
    exit 1
fi
short=${version%%-*}
name=rsnip-v$version-macos-arm64

# Signs a bundle or disk image: ad hoc, or with the certificate and the hardened runtime, a secure
# timestamp (notarization requires both) and the entitlements the runtime needs.
sign() {
    if [ "$identity" = - ]; then
        codesign --force --sign - "$@"
    elif ! codesign --force --sign "$identity" --options runtime --timestamp "$@"; then
        # Apple's timestamp server can be out of reach, or (it may be) refuse a certificate it
        # didn't issue. The signature holds without one; notarization, which needs it, says so.
        echo "::warning::Signed without a secure timestamp" >&2
        codesign --force --sign "$identity" --options runtime --timestamp=none "$@"
    fi
}

if [ -z "$zip_only" ]; then
    case $(lipo -archs "$bin") in
        arm64) ;;
        *) echo "$bin is for $(lipo -archs "$bin"), not Apple Silicon (arm64)" >&2; exit 1 ;;
    esac

    rm -rf "$app"
    mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
    cp "$bin" "$app/Contents/MacOS/rsnip"
    chmod 755 "$app/Contents/MacOS/rsnip"
    copyright=$(sed -n 's/^Copyright (c) /Copyright © /p' "$root/LICENSE" | head -1)
    sed -e "s/@SHORT_VERSION@/$short/" -e "s/@VERSION@/$version/" -e "s/@COPYRIGHT@/$copyright/" \
        "$here/Info.plist" >"$app/Contents/Info.plist"
    plutil -lint -s "$app/Contents/Info.plist"
    cp "$root/LICENSE" "$app/Contents/Resources/LICENSE"

    # The icon, drawn by RSnip at each size macOS asks for (16 to 512 points, at 1x and 2x).
    icons=$(mktemp -d "${TMPDIR:-/tmp}/rsnip-icon.XXXXXX")
    for pixels in 16 32 64 128 256 512 1024; do
        "$app/Contents/MacOS/rsnip" --write-icon "$icons/$pixels.png" "$pixels"
    done
    mkdir "$icons/RSnip.iconset"
    for points in 16 32 128 256 512; do
        cp "$icons/$points.png" "$icons/RSnip.iconset/icon_${points}x$points.png"
        cp "$icons/$((points * 2)).png" "$icons/RSnip.iconset/icon_${points}x$points@2x.png"
    done
    iconutil -c icns -o "$app/Contents/Resources/RSnip.icns" "$icons/RSnip.iconset"
    rm -rf "$icons"

    # Finder information or other extended attributes on the files would fail a strict check.
    xattr -cr "$app"
    # There's no nested code to sign first: the app is the one executable, and loads no libraries
    # of its own.
    if [ "$identity" = - ]; then
        sign --identifier "$id" "$app"
    else
        sign --identifier "$id" --entitlements "$here/entitlements.plist" "$app"
    fi
    codesign --verify --deep --strict "$app"
    codesign -dv "$app" 2>&1 | grep -E '^(Identifier|Format|Signature|Authority|TeamIdentifier|Runtime)'
    # What macOS checks a later copy against to know it's this app: the code's hash when ad hoc,
    # the certificate and the bundle id otherwise.
    codesign -d -r- "$app" 2>&1 | grep designated

    # The disk image: the app beside a link to Applications, to drag it onto. LZMA-compressed
    # (ULMO, macOS 10.15 or later), a quarter smaller than zlib or LZFSE. hdiutil sometimes finds
    # the new image busy on GitHub's runners, so it gets a few tries.
    staging=$(mktemp -d "${TMPDIR:-/tmp}/rsnip-dmg.XXXXXX")
    ditto "$app" "$staging/RSnip.app"
    ln -s /Applications "$staging/Applications"
    rm -f "$out/$name.dmg"
    tries=0
    until hdiutil create -quiet -volname RSnip -srcfolder "$staging" -fs HFS+ -format ULMO -ov "$out/$name.dmg"; do
        tries=$((tries + 1))
        [ "$tries" -lt 3 ] || exit 1
        sleep 5
    done
    rm -rf "$staging"
    if [ "$identity" != - ]; then
        sign "$out/$name.dmg"
    fi
fi

# The zip keeps the signature and extended attributes (ditto, rather than zip). The updater
# unpacks it with ditto too.
if [ ! -d "$app" ]; then
    echo "No $app to zip; build it first" >&2
    exit 1
fi
rm -f "$out/$name.zip"
ditto -c -k --keepParent "$app" "$out/$name.zip"
ls -l "$out"
