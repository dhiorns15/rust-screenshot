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

### By hand, on a Mac

Some macOS tests need the real screen, microphone or camera, or a person, so `cargo test` leaves
them out (`#[ignore]`), and CI's hosted Mac (which hasn't even the Screen Recording permission) never
runs them.
Run them in a terminal on the Mac itself: macOS asks for each permission for the terminal, which
you allow in *System Settings → Privacy & Security* as for RSnip (see
[Permissions](macos.md#permissions)). Each command runs only the ignored tests whose names contain
its filter:

| What it needs | Run |
| --- | --- |
| Screen Recording: screenshots and recordings of the display under the pointer, with the Mac's sound | `cargo test mac::screen -- --ignored`, `cargo test recorder::sck -- --ignored`, `cargo test record_mac::tests::records_an_area -- --ignored` |
| The microphone, after a person has answered macOS's prompt once (`asks_for_the_microphone` shows it); `RSNIP_MICROPHONE` names one other than the default | `cargo test asks_for_the_microphone -- --ignored`, then `cargo test microphone -- --ignored` |
| The camera (macOS asks the first time) | `cargo test camera::avf -- --ignored` |
| Accessibility as well as Screen Recording: a scrolling capture of a window of the test's own, which moves the pointer | `cargo test mac::scroll -- --ignored` |
| A person, to pick a display or window in macOS's picker | `cargo test shows_the_picker -- --ignored`, `cargo test records_what_is_picked -- --ignored` |
| The speakers, on a quiet machine: sound played in real time | `cargo test plays_the_sound_in_real_time -- --ignored` |
| The login keychain, unlocked | `cargo test secrets -- --ignored` |

Drag out (macOS) has no test to run, only a person: drag a thumbnail to a Finder window and check
a copy arrives and the original stays; select two and drag both; drag one back onto the library and
check nothing is added; press Esc mid-drag and check nothing happens.

`recorder::sck` includes `a_minute_stays_in_step`, which records for a minute, and `for_measuring`
(`RSNIP_RECORD_SECONDS`, `RSNIP_RECORD_FPS`, `RSNIP_RECORD_AREA`). Others measure or take a while
rather than needing a permission: `cargo test --release encoding_speed -- --ignored --nocapture`
and `decoding_speed` the same way, `cargo test --bin rsnip -- --ignored updates_a_built_app`
(builds two copies of RSnip.app and updates one with the other), and `cargo test reads_a_screenshot
-- --ignored --nocapture` with `RSNIP_OCR_FILE` naming a screenshot to read the text of.

## Releases

To publish a release, bump `version` in `Cargo.toml`, commit, then `git tag vX.Y.Z && git push --tags`.
The release workflow runs the tests and attaches the Windows installer, exe and zip, a Linux
build, and the macOS disk image and zip, to a new GitHub Release. It then installs the previous
Windows release on a fresh machine and checks that `rsnip --update` updates it to the new one. To try a release before it goes out, tag a release
candidate first, `vX.Y.Z-rc1`: it's published as a pre-release, which the update check offers only
to those who turned on *Get release candidates* (see [CONTRIBUTING.md](../CONTRIBUTING.md#releases)).
