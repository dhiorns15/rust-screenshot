# Building

## On Windows

On Windows this needs the Rust MSVC toolchain.

```
cargo build --release
```

The binary is `target\release\rsnip.exe`. To package it as an installer (needs
[Inno Setup 6](https://jrsoftware.org/isinfo.php), e.g. `winget install JRSoftware.InnoSetup`):

```
powershell -File installer\build.ps1
```

The installer is written to `target\installer`.

## On Linux

To build it from source on Linux:

```
# Needs Rust (rustup.rs) and a C compiler, e.g. build-essential or gcc.
cargo build --release
./target/release/rsnip [file]
```

## On macOS

RSnip builds on Apple Silicon Macs (macOS 14 or later) with Rust and the Xcode Command Line Tools
(`xcode-select --install`):

```
cargo build --release
```

To make the app, the disk image and the zip the release workflow publishes:

```
installer/macos/build.sh target/release/rsnip
```

They're written to `target/macos`: `RSnip.app`, `rsnip-vX.Y.Z-macos-arm64.dmg` (the app and a link
to Applications, to drag it onto) and `rsnip-vX.Y.Z-macos-arm64.zip` (the app alone, for RSnip's
updater). `ci/test-macos-app.sh` checks them. Run RSnip from the app rather than from
`target/release`: macOS asks for Screen Recording, the camera and the microphone for the app that
runs it, which is your terminal otherwise.

The app is signed ad hoc, which is enough for it to run, but macOS then knows it only by its
code's hash: each build is a new app to it, so it asks for the permissions (and the Keychain for
saved passwords) again after an update, and a downloaded copy has to be allowed in System Settings →
Privacy & Security the first time it's opened. To sign with a certificate in your keychain instead,
name it:

```
CODESIGN_IDENTITY="Developer ID Application: Your Name (TEAMID)" installer/macos/build.sh target/release/rsnip
```

With a certificate macOS knows RSnip by the certificate and its bundle id, so permissions are kept
across builds signed with the same one. A certificate of your own (Keychain Access → Certificate
Assistant → Create a Certificate, type Code Signing) does that much; a Developer ID certificate
also lets the release be notarized, so Gatekeeper opens it without a warning. The release workflow
signs and notarizes when its secrets are set (see the `macos` job in `.github/workflows/release.yml`).

## Tests

`cargo test` runs everything that works on your system, including tests that drive the whole library
window headlessly through its accessibility tree. Pixel snapshots of the window
(`tests/snapshots`) run on Linux, in the image CI uses:

```
docker build -t rsnip-test ci
docker run --rm -v "$PWD:/work" -w /work -e CARGO_TARGET_DIR=/work/target/linux rsnip-test cargo test
```

After an intended UI change, add `-e UPDATE_SNAPSHOTS=1` and check every changed PNG. To look at the
window without opening it, render it to a PNG:

```
docker run --rm -v "$PWD:/work" -w /work -e CARGO_TARGET_DIR=/work/target/linux   -e "RSNIP_UI=size=1280x820 dock=bottom click=Text" -e RSNIP_UI_OUT=target/ui.png   rsnip-test cargo test render_window -- --ignored
```

## Releases

To publish a release, bump `version` in `Cargo.toml`, commit, then `git tag vX.Y.Z && git push --tags`.
The release workflow runs the tests and attaches the Windows installer, exe and zip, and a Linux
build, to a new GitHub Release. It then installs the previous release on a fresh machine and checks
that `rsnip --update` updates it to the new one. To try a release before it goes out, tag a release
candidate first, `vX.Y.Z-rc1`: it's published as a pre-release, which the update check offers only
to those who turned on *Get release candidates* (see [CONTRIBUTING.md](../CONTRIBUTING.md#releases)).
