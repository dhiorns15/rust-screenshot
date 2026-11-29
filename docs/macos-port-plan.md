# RSnip on macOS: port plan

## Context

RSnip supports Windows (native Win32 / Media Foundation) and Linux (D-Bus, portals, X11, GStreamer).
On a Mac the non-Windows code path now compiles and the library opens, but nearly every OS service
it calls is a Linux desktop service: there is no menu-bar icon, no recording, no camera, no playback,
no OCR, no keychain, no hotkeys, no file chooser, and "open folder" silently does nothing. The goal
is a real macOS version: everything Linux can do today, then the Windows-only extras.

Decisions already taken:

- **Scope:** Linux parity first, then the Windows-only extras (pin, drag-out, pause, window-click
  capture, magnifier).
- **Media:** native Apple frameworks through the `objc2` crates (ScreenCaptureKit, AVFoundation,
  Vision). No GStreamer, Tesseract or Homebrew on macOS.
- **Signing:** decided later. Bundle, dmg and updater work ad-hoc signed; a real identity is a
  release-workflow switch.
- **Targets:** Apple Silicon only (`aarch64-apple-darwin`), macOS 14 or later.
- **Workflow:** planning and review in the Fable session; Opus subagents build one package each.
  A failed review goes back to the building agent once; if still wrong, Fable fixes it.
- **Landing:** one pull request per package against `main`, merged by the owner once CI is green
  and the review has passed. Nothing ships for Mac until P7 adds release assets.
- **Menu-bar icon:** click opens the capture panel, right-click or Control-click opens the menu,
  as on Windows and Linux.

Starting point: branch `macos-build`, 7 uncommitted files (Linux-only calls gated, `screencapture`
screenshot, `osascript` notifications, picker texture fix). Build works; tests 631 pass / 1 fail.

## Target architecture

**cfg vocabulary** (plain built-in cfgs, no build-script aliases):
`mac` = `cfg(target_os = "macos")`, `linux` = `cfg(not(any(windows, target_os = "macos")))`,
`unix-shared` = `cfg(not(windows))`. BSDs stay on the `linux` side, as today.

**Rule for all packages:** Linux and Windows behaviour must not change. Shared code is changed only
by moving it or adding a cfg; new behaviour lives in mac-only files. We cannot build Linux or Windows
here, so GitHub CI on the pushed branch is the check for those two.

**Module layout after P0**

| Area | Shared | Linux | macOS (new) |
|---|---|---|---|
| OS services | `gallery/platform/unix.rs` (locks, runtime dir, settings JSON, spawn, clipboard, dates) | `platform/linux.rs` (xdg-open, portals, autostart .desktop, fc-match, tesseract, gsettings, /proc) | `platform/mac.rs` |
| Native bindings | | | `src/mac/{mod,app,screen,ocr,encode,audio,tray,notify,hotkeys,scroll}.rs` (like the Windows top-level modules) |
| Recorder | `gallery/recorder/mod.rs` (`Format`, `Area`, `Recorded`, `MAX_LENGTH`, `write_gif`) | `recorder/gst.rs` | `recorder/sck.rs` |
| Background process | `gallery/background/mod.rs` (command loop, request file, `finish`) | `background/{tray_linux,record_linux}.rs` | `background/{tray_mac,record_mac}.rs` |
| Camera / player | `camera/mod.rs`, `player/mod.rs`, `player/convert.rs` | `camera/gst.rs`, `player/gst.rs` | `camera/avf.rs`, `player/avf.rs` |
| Linux-only modules | | `portal`, `file_clipboard`, X11 `scroll`, `settings_window/linux_shortcuts` | |

Cargo: ksni, zbus, x11rb and eframe's x11/wayland features move to the `linux` target table; a new
mac table adds the objc2 0.6 family at 0.3.2 (the versions already in `Cargo.lock` via arboard and
eframe), `block2` 0.6, `dispatch2` 0.3, `security-framework` 3 (already locked), `global-hotkey` 0.10.

**Process model.** RSnip stays multi-process (library, Settings, capture panel, picker, camera
bubble, background icon, all the same executable). On macOS only the library is a regular app with a
Dock icon; every other role runs with the Accessory activation policy, set through eframe's
`NativeOptions::event_loop_builder` and winit's `with_activation_policy`. One bundle id,
`io.github.dhiorns15.RSnip` (matches the Linux metainfo id). Opening `RSnip.app` opens the library,
which starts the background icon, as on Linux.

**Permissions.** Screen Recording, Camera, Microphone and Accessibility are granted to the
responsible app: `RSnip.app` when bundled, the terminal for `cargo run`. Every feature checks first
and, when refused, says which System Settings pane to open. Nothing fails silently.

**Displays (v1).** Capture and the picker work on the display under the mouse pointer; `--full`
takes all displays composed into one image. A picker across all displays comes with the overlay
extras (E3).

## Work packages

Each package is built by one Opus agent in its own git worktree, from a brief that quotes its
section here. "Owns" lists the files it may edit; anything else needs a note in its report.

### P0. Foundation (L, runs alone, first)
- Commit the current `macos-build` work as the first commit.
- Do the split in the table above as **pure moves plus cfg**: `platform/unix.rs` into
  unix/linux/mac; `recorder.rs` into `recorder/{mod,gst,sck}`; `background.rs` into
  `background/{mod,tray_linux,record_linux,tray_mac,record_mac}`; gate the Linux-only modules.
- `platform/mac.rs` exports every function `linux.rs` does. Where the real version comes later it
  returns a clear "not available on macOS yet" error or `None`; it never reports false success.
  Fix now the ones that are trivially wrong: `open` (`/usr/bin/open`), `show_in_folder`
  (`open -R`), autostart (returns an error instead of writing a `.desktop` file),
  "bring in the desktop's screenshots" (off on macOS until P1).
- Create every `src/mac/*.rs`, `camera/avf.rs`, `player/avf.rs`, `recorder/sck.rs` as stubs with
  the final function signatures, and add all mac dependencies now, so later packages edit only
  their own files and never `Cargo.toml`.
- Add `platform::launch_options(Role)` at the five eframe launch sites (`gallery/mod.rs`,
  `settings_window.rs`, `capture_panel.rs`, `pick_area.rs`, `camera/mod.rs`); a no-op on Windows
  and Linux, filled in on macOS by P2 and P8.
- Make `converts_on_a_thread_beside_the_recording` skip when no encoder exists, like its siblings
  (`player/convert.rs:537`); clear the two macOS dead-code warnings.
- Add a `macos` job to `.github/workflows/ci.yml` (`macos-15`, arm64): clippy `-D warnings`,
  `cargo test --locked`, `ci/skipped-tests.sh`.
- **Done when:** on this Mac build, clippy and tests are clean; `rsnip`, `rsnip --settings`,
  `rsnip --full` behave as before; CI is green on windows, linux and macos; the Linux and Windows
  diff is moves and cfg only.

### P1. Platform services (M) — owns `platform/mac.rs`, `secrets.rs`, wording sites
- File chooser: `NSOpenPanel`, hopped to the main queue (`Env::pick_folder` calls from a thread,
  `env.rs:379-407`).
- Secrets: a mac `imp` in `secrets.rs` on Keychain generic passwords via `security-framework`
  (same surface as the Windows and Secret Service ones, including `get_quietly`).
- Start at sign-in: `~/Library/LaunchAgents/io.github.dhiorns15.RSnip.plist` running `rsnip --tray`
  (same shape as the Linux autostart file, `unix.rs:55-76`).
- Paths: settings, crashes and push history under `~/Library/Application Support/RSnip`; runtime
  folder there too (`run/`), not `$TMPDIR`, which macOS purges.
- Annotation font: `/System/Library/Fonts/SFNS.ttf` if `ab_glyph` renders it well, else
  `Supplemental/Arial Bold.ttf` (both exist on this Mac).
- Trash through `NSFileManager` (`trash` crate's `DeleteMethod::NsFileManager`), avoiding the
  Finder automation prompt. System info from `sysctl` and `NSProcessInfo`.
- Bring-in: folder from `com.apple.screencapture location` (else `~/Desktop`), and only files
  carrying the `com.apple.metadata:kMDItemIsScreenCapture` attribute, so nothing else on the
  Desktop is ever moved. Off by default on macOS.
- Wording: Ctrl to ⌘ in hover texts and notifications, keychain wording, no Linux package hints.
- **Done when:** Settings can pick a folder; a push destination password round-trips through
  Keychain; sign-in start survives a logout; unit tests cover plist text, path choice, bring-in filter.

### P2. Screen capture and picker (L) — owns `src/mac/{screen,app}.rs`, `screenshot.rs` (mac grab), `pick_area.rs`
- `screen.rs`: displays (id, frame in points, scale), `CGPreflightScreenCaptureAccess` /
  `CGRequestScreenCaptureAccess`, and `SCScreenshotManager` capture of a display or rect to RGBA.
  Replaces the `screencapture` shell-out.
- `app.rs`: activation policy per role, and window helpers reached through the eframe frame's
  AppKit handle (`NSWindow` level, collection behaviour, frame), as eframe's own
  `native/macos.rs` does.
- Picker: a borderless window covering the whole display above the menu bar and Dock, no Space
  switch, frame drawn 1:1 in pixels. Replaces `with_fullscreen(true)` on macOS only.
- **First step is a spike:** prove the overlay window (level, key focus for Esc/Enter, accessory
  policy) before building on it. Fallback: winit's `set_simple_fullscreen`.
- **Done when:** `--full`, `--region`, `--last`, `--delay`, `--text` (QR) work; the saved region
  matches the drag to the pixel on this Retina screen; a refused permission gives the Settings hint.

### P3. Text recognition (S) — owns `src/mac/ocr.rs`
Vision `VNRecognizeTextRequest` (accurate, automatic language), producing the word-and-box structure
`words.rs` consumes; library indexing runs at utility priority. **Done when:** `--text` copies text,
library search finds words in a screenshot, a fixture-image test passes.

### P4. Encoder and GIF to MP4 (M) — owns `src/mac/encode.rs`, mac `Mp4Out` in `player/convert.rs`
`AVAssetWriter` wrapper shaped like Windows' `encode::Mp4` (`frame`, `audio`, `finish`): H.264 or
HEVC, one keyframe per second, no frame reordering, AAC 48 kHz stereo. **Done when:** the convert
tests pass for real on macOS and `mp4::Movie::open` reads the output.

### P5. Player (M) — owns `player/avf.rs`
`AVAssetReader` to RGBA frames with real seeking; sound through `AVPlayer` on the same file, tied to
the existing clock in `player/mod.rs`; `first_frame` for thumbnails. WebM files show as not playable
on macOS with a clear note. **Done when:** an MP4 plays with sound, scrubs and trims in the library.

### P6. Camera (M) — owns `camera/avf.rs`
`AVCaptureSession` frames cropped to the 480×480 RGBA `Sink`; camera list from
`AVCaptureDeviceDiscoverySession`; permission check with a clear refusal note. Window behaviour
comes from P8. **Done when:** `rsnip --camera` shows the live bubble and lists this Mac's cameras.

### P7. Packaging (M) — owns `installer/macos/*`, `--write-icon` sizes, `release.yml` mac job
`RSnip.app` (Info.plist with camera and microphone usage strings, min version 14.0), `.icns` from
`icon_art.rs` via `iconutil`, `codesign` with `${CODESIGN_IDENTITY:--}`, `rsnip-vX.Y.Z-macos-arm64.dmg`
for people and `.zip` for the updater. Notarization step runs only when its secrets exist.
**Done when:** the bundle built here launches from Finder, permissions are attributed to RSnip, and
a release-candidate tag produces both assets.

### P8. Menu-bar icon and notifications (L, after P2) — owns `background/tray_mac.rs`, `src/mac/{tray,notify}.rs`, the mac arm of `background/mod.rs`
- `NSStatusItem` built directly on `objc2-app-kit`, with the Linux menu (`background.rs:413`) and a
  recording state. The AppKit run loop takes the main thread; the existing 500 ms command loop runs
  on a worker and receives menu clicks through its existing channel.
- Click opens the capture panel under the icon (`flyout_anchor` on macOS); right-click or
  Control-click opens the menu. Panel and camera bubble get floating, all-Spaces, no-Dock behaviour.
- Notifications through `UNUserNotificationCenter` when bundled, `osascript` when not.
- **Done when:** the icon appears, every menu item works, captures notify as RSnip, and the Linux
  desktop tests in CI still pass.

### P9. Recorder core (XL, after P2 and P4) — owns `recorder/sck.rs`, `src/mac/audio.rs`
- `SCStream` (display or `sourceRect` area, cursor on) feeding a fixed-rate writer loop that
  re-sends the last frame when the screen is still, so files are constant frame rate like the
  other platforms. This also makes pause cheap later.
- Sound: system audio from `SCStream`; microphone from `AVCaptureAudioDataOutput` (SCK's own
  microphone needs macOS 15); both mixed to one AAC track. macOS cannot pick an output device, so
  `outputs()` is empty and Settings shows only the on/off switch.
- GIF through the shared `write_gif`; MP4 H.264/HEVC; no WebM on macOS. 30-minute cap, notes
  instead of failures for sound problems, `--check-recording`.
- **Done when:** an ignored test records 3 s of the screen with a tone and `mp4.rs` reads video plus
  one sound track; trimming the file works.

### P10. Recording wired in (M, after P6, P8, P9) — owns `background/record_mac.rs`, recording flags in `env.rs`, settings rows
`--record` (area on the pointer's display), `--record-screen` (system `SCContentSharingPicker`),
stop by running again or from the icon, camera bubble, file copied and notified.
**Done when:** area, screen and window recordings work from the icon and the command line.

### P11. Hotkeys and Settings → Shortcuts (M, after P8) — owns `src/mac/hotkeys.rs`, `settings_window/mac_shortcuts.rs`
`global-hotkey` (no Accessibility permission) registered by the background icon; shortcuts stored
in RSnip's own settings and recorded in the Settings window like the Linux page. Only one default:
⌘⇧2 for region capture. **Done when:** keys work with the library closed and rebinding takes effect
without restarting.

### P12. Scrolling capture (M, after P2) — owns `src/mac/scroll.rs`, mac arm of `gallery/scroll.rs`
`CGEvent` wheel events (Accessibility permission, requested with an explanation), frames from
`screen.rs`, stitched by `stitch.rs`; Esc stops. **Done when:** a long page captures as one image.

### P13. Self-update (M, after P1 and P7) — owns the mac module in `update.rs`
Pick the `-macos-arm64.zip` asset, verify the digest as today, unpack with `ditto`, verify the
bundle id and signature, swap the bundle, relaunch. Not bundled or not writable: open the release
page. **Done when:** an older local bundle updates itself from a test release.

### P14. Docs and parity pass (S, last)
`docs/macos.md`, README, CONTRIBUTING, issue templates, troubleshooting; then the full checklist below.

## Status and corrections (kept up to date during the build)

- **P0:** built, reviewed, pull request #15 open against `main` (branch `macos/p0-foundation`).
  Also fixed there: macOS reports a server that hangs up at once as EINVAL, which made one
  `http` test fail about one run in fifteen under load.
- **P2:** built, one round of fixes (keyboard focus), reviewed. Pull request #16, stacked on #15
  (branch `macos/p2-screen-capture`, worktree `.claude/worktrees/p2-screen-capture`). Adds `winit`
  to the macOS dependencies so the activation policy is set through its event loop builder: P8
  should do the same for the other accessory roles. Still to check by a person: drag accuracy, Esc
  and Enter, a second display.
- **P1:** built, reviewed. Pull request #17, stacked on #15 (branch `macos/p1-platform-services`,
  worktree `.claude/worktrees/agent-a9648f6cb72a058e0`). Still to check by a person: the open
  panels, sign-in start across a sign-out.
- **P3:** built, reviewed. Pull request #18, stacked on #15 (`macos/p3-text-recognition`).
- **P4:** built, reviewed. Pull request #19, stacked on #15 (`macos/p4-encoder`, tip 8523e60).
  Open question for its CI: whether the hosted macOS VM has an H.264/HEVC encoder.
- **P7:** built, reviewed. Pull request #20, stacked on #15 (`macos/p7-packaging`).
- **P5:** built, reviewed. Pull request #21, stacked on #19 (`macos/p5-player`). Sound uses
  `AVAudioEngine`, not `AVPlayer` (main-thread only). Adds the `objc2-core-media` feature to
  `objc2-av-foundation`.
- **`macos/integration`** (pushed to origin, worktree `.claude/worktrees/integration`): every
  package built so far is merged into it (P0–P9, P12, P13 and the follow-ups; see the end of this
  section for the latest). Later packages branch from it until the pull requests merge; then they
  are rebased onto `main`.
- **P13:** built, reviewed (install path read line by line), branch `macos/p13-self-update` pushed
  for CI. No pull request yet: it sits on the integration branch, so it is opened against `main`
  (rebased) once #15–#21 have merged. Its certificate-signed branch is tested only with canned
  `codesign` output.
- **P9:** built, reviewed, branch `macos/p9-recorder` pushed for CI; pull request after the merges.
  Real recordings of the display, an area and a still screen pass here (constant frame count, 0
  dropped; 19 ms picture/sound difference over 3 minutes, no drift). **The microphone has never
  run on a real device**: the agent's command to raise the prompt was refused by the permission
  system; the owner can run `asks_for_the_microphone`, `records_the_microphone` and
  `mixes_the_microphone_with_the_macs_sound` (ignored tests) by hand. P10 must: ask for Screen
  Recording and the microphone, present `SCContentSharingPicker` (`Source::picked`), start the
  camera bubble (not for windows: `Source::is_window`), read the Format settings, notify.
- **Follow-ups:** built, reviewed, branch `macos/followups` pushed for CI; pull request after the
  merges.
- **P5 follow-up in progress:** `player::avf::tests::plays_the_sound` asserts real-time playback
  against the wall clock and failed on the hosted Mac (P13's branch run) and once here under
  load; sent back to make the timing checks ignored-by-hand and the rest deterministic.
- **P9 microphone:** both real-microphone tests now pass (the owner ran the prompt and allowed it).
- **P5 fix:** pushed to #21 (4d9c777): real-time sound checks are a by-hand test now.
- **P12:** built, reviewed, branch `macos/p12-scrolling-capture` pushed for CI; pull request after
  the merges. With iTerm allowed under Accessibility, the real test scrolled its own window and
  stitched 1232×13,796 from a 1,384 px area, all 300 lines once and in order (27 s in a debug
  build under load). Untested: a browser, Terminal and Finder; natural scrolling turned on; Esc
  mid-way. The tray menu's scrolling entry needs one line in `background/mod.rs`
  (`screenshot::x11()` → `screenshot::scrolls()`), to do when P8 lands.
- **P6, P8:** built, reviewed, branches `macos/p6-camera` and `macos/p8-menu-bar` pushed, CI green
  on all three systems, merged into integration; pull requests after the merges.
- **Waiting for the owner at the Mac** (screen locked since about 13:30): P6 camera (permission
  prompt), P8 menu-bar icon (has to be seen), P12 scrolling capture (Accessibility prompt), the
  microphone half of P9, and every hands-on check listed in the pull requests.
- **Follow-ups to do on `main` once the pull requests merge:** the "Ctrl+V" and Tesseract wording
  in `screenshot.rs`/`gallery/mod.rs`/`env.rs`/`words.rs` (lines listed in P3's report), drop the
  `AVAILABLE` gate in `platform/mac.rs`, and draw the window (Dock) icon with `render_mac` on macOS
  (`window_icon()` in `gallery/mod.rs`).
- **Existing Windows flake, not ours:** `encode::tests::mp4_without_sound_has_only_video_and_ignores_audio`
  fails now and then on the hosted Windows runner ("no samples were processed by the sink").
- **Wording follow-up after #16 and #17 merge:** the "Ctrl+V" notification in `screenshot.rs`, and
  the Tesseract messages P3 reports.
- **Agent worktrees are created from `main`:** every brief must tell the agent to
  `git switch -c <branch> <base commit>` first. Run two agents at a time (8 GB of memory).
- **No session URL** in commit messages or pull requests (owner's instruction); #15's existing
  commits keep theirs.
- **Correction:** `settings_window/linux_shortcuts.rs` is compiled and tested on Windows too, so it
  stays compiled everywhere. Until P11, Settings → Shortcuts on macOS shows the Linux "copy this
  command" page; P11 adds the macOS page beside it and picks it on macOS.
- **Review aid:** Linux and Windows can be linted from this Mac without linking
  (`cargo clippy --locked --target x86_64-unknown-linux-gnu|x86_64-pc-windows-msvc --all-targets`,
  with the rustup targets installed, `clang` as the C compiler with a few stub headers, and a
  stand-in for `lib.exe`). It proves they compile warning-free, not that they behave the same.
  Scripts: `lcheck.sh` and `wcheck.sh` in this session's scratchpad.
- **P9 finished (second session):** the hosted Mac once recorded 64 ticks with only 62 frames in
  the file or counted. Fixed in `8742560` on `macos/p9-recorder`: a repeat asked for before the
  first frame did nothing and wasn't counted (it counts as dropped now); a frame dropped because
  the encoder was busy is still the one repeated next; dropped sound has its own count
  (`Mp4::dropped_sound`) instead of being added to the frames'. The failure never reproduced here
  (23 runs under load), so the cause on the hosted Mac is not proven; the test's message now says
  where the frames in the file are, should it fail again. The hosted Mac then passed 4 runs of 4.
  Merged into integration.
- **P5 fix found on the way (`bfd4cb3`, pushed to #21, merged into integration):** `AVAudioEngine`
  throws an Objective-C exception when the Mac's sound output isn't running ("player did not see an
  IO cycle"), which ended the library when a recording with sound was played, and ended the whole
  test run at `player::avf::tests::plays_the_sound`. The sound's thread catches it and says why
  (`player::avf::caught`). Adds objc2's `exception` feature (one small crate,
  `objc2-exception-helper`). Other packages that drive `AVAudioEngine` or AppKit off the main
  thread can use the same `objc2::exception::catch`.
- **P11:** built, one round of fixes, reviewed, branch `macos/p11-hotkeys` pushed and merged into
  integration; pull request after the merges. Shortcuts are stored as Windows' are (the Win bit
  is Command), default Shift-Command-2 for a region; the menu-bar icon holds them
  (`mac/hotkeys.rs`) and re-reads the settings twice a second; Settings records them
  (`settings_window/mac_shortcuts.rs`, chosen by `Env::mac_shortcuts`), and a key that is already
  a shortcut is handed from the icon to the window through two files in the runtime folder
  (`shortcuts::mac::Relay`). Modifiers and arrows in key caps are drawn with the bundled icon
  font (egui's fonts have no ⌃ or ⌥); `shortcuts::mac::words` gives "Shift-Command-2" for
  terminals. Checked without a person: registration, live re-registration after the settings
  file changes, a refused key reported on stderr. **Not checked (the screen was locked):** a key
  press starting a capture, a rebind taking effect from the Settings window, a key handed over
  to it. Known limits for the docs: keys are taken by their place on the keyboard, so on a
  non-US layout the name shown is the US one; keys the Settings window itself uses (Command-Q)
  can't be recorded.
- **P8 fix (`6284c78` on `macos/p8-menu-bar`, merged into integration):** the icon left running
  from the first session was found hung: AppKit held the main thread following a right mouse
  button that never came up, so `--tray-quit` did everything but end the process. The process
  now ends 3 s after its work is done if the main thread hasn't noticed (`leave_if_stuck`).
  Checked: a normal start and quit still take about a second. The hang itself wasn't reproduced.
- **P10:** built, reviewed (no fix round needed), branch `macos/p10-recording` pushed and merged
  into integration; pull request after the merges. `record_mac::begin`: Screen Recording asked
  for, then RSnip's area picker on the pointer's display or macOS's picker
  (`mac/share_picker.rs`, shown through `on_main`, 5 minutes to pick), then the microphone asked
  for if Settings wants it (a minute to answer), then `recorder::start`; the camera's bubble is
  handed to the recording (`Recording::with_camera`) and its note ends up in the notification.
  A bubble that closes by itself doesn't end the recording (as on Linux). Settings and the
  capture panel show only the switch for the Mac's sound. **Nothing of P10 has run on a real
  screen: the Mac was locked for the whole session.** To do at the Mac: the ignored tests in
  `record_mac`, `share_picker` and `sck`; `rsnip --record` and `--record-screen` with and without
  the icon running, and again to stop; the picker for a window; where the camera's bubble lands
  on a Retina display and on a second display. Unproven in particular: that the picker's window
  comes to the front for an accessory app, and what `contentRect` holds for a picked display
  before macOS 15.2 (`Source::picked_display` accepts either reading).
- **Integration after P10:** clippy clean, 734 tests pass, Linux and Windows lint clean.
- **P14, documents:** written, reviewed against the code (labels, defaults, limits and paths
  checked by search), branch `macos/p14-docs` pushed and merged into integration: `docs/macos.md`
  (new), README, the docs index, command line, capturing, settings, building (the by-hand
  tests), troubleshooting, CONTRIBUTING and the issue forms. They describe what the app is built
  to do; what no person has tried yet is listed under P10 and P11 above.
- **P14, end-to-end pass:** not done. It needs the owner at the unlocked Mac, from a bundle
  built by `installer/macos/build.sh` (see "End-to-end verification" below).
- **Tried on the real screen once the Mac was unlocked (integration build, run from iTerm):**
  - P9 and P10's by-hand tests that need no person: 9 of 9 pass (`record_mac::records_an_area_*`
    with sound and with the camera's stand-in; `sck`: the display with its sound, an area, a
    still screen, a GIF, HEVC, stopped at once), 0 frames dropped.
  - P11: with only the icon running, Control-Option-Command-8 set for "Capture all screens" in
    the settings file took a screenshot; changed to …-9 while the icon ran, the old key did
    nothing and the new one took a screenshot. Keys sent through System Events.
  - P10: `rsnip --record` with the icon running opened the area picker, Enter took the whole
    display, it recorded, and `rsnip --record` again stopped it: a 6 s MP4, 3274 × 2048, H.264
    with one AAC track, in the screenshots folder.
  - **Still for a person:** dragging an area in the picker; `--record-screen` and the system
    picker (a display and a window); the camera's real bubble and where it lands; the microphone
    prompt; recording started from the icon's menu and the capture panel; `--record` with no
    icon running; setting a shortcut in the Settings window, and re-using a key that's already a
    shortcut (the hand-over); Shift-Command-2 itself; and everything in a built `RSnip.app`
    rather than from the terminal.
- **Found while writing the documents, not fixed** (small; for a follow-up pass):
  1. `src/mac/screen.rs` and every message naming "Screen & System Audio Recording": that is the
     pane's name from macOS 15; macOS 14 calls it "Screen Recording". The documents give both.
  2. `src/mac/hotkeys.rs`: a shortcut macOS refuses (another app holds it) is only reported on
     stderr; Settings → Shortcuts shows it as set and it does nothing.
  3. `src/push/smb.rs:185` and `settings_window/push.rs:279`: the missing-`smbclient` hint and
     "On Linux it needs Samba's smbclient" speak of Linux only; a Mac needs it too.
  4. `src/push/sftp.rs`: the "SFTP needs OpenSSH's sftp" message names Windows and Linux only.
  5. `.github/workflows/ci.yml:44-48`: the macOS job's comment still says recording, the camera
     and playing MP4s aren't there.
  6. `.github/workflows/release.yml:189`: the `candidates` job needs `[linux, update]` but not
     `macos`, so release-candidate pages are deleted even if the macOS assets failed to upload.
  7. Stale module comments: `src/main.rs:3-6`, `gallery/background/mod.rs:1-7`,
     `gallery/screenshot.rs:1-6` and `:41` (Linux and X11 only).
  8. `docs/settings.md`, General: "System (follows Windows' light or dark mode)" shows on every
     system.
- **CI failures looked at (second session):** the only one not already fixed was Windows'
  `encode::tests::mp4_without_sound_has_only_video_and_ignores_audio` ("no samples were processed
  by the sink", about one run in twenty): the test gave Media Foundation a single frame. It gets
  15 now, on `fix/windows-one-frame-mp4-test` (off `main`, pushed, merged into integration; no
  pull request yet; the owner can run it on Windows). A real recording of one frame may fail the
  same way on Windows: not looked into. `macos/p13-self-update` was red only for lacking the
  player fixes; `macos/p5-player` is merged into it.
- **Follow-up pass (`macos/followups-2`, merged into integration):** the eight items below are
  done. The pane is named by macOS version (`screen::pane`); a shortcut macOS refuses is written
  to `shortcuts-refused` in the runtime folder and Settings → Shortcuts warns of it; macOS wording
  for `smbclient` and `sftp`, and a Homebrew `smbclient` is found from an app opened in Finder
  (`/opt/homebrew/bin`, `/usr/local/bin`); the two workflow items; the comments; the settings
  page. Left from it: `record_mac`'s test of the refusal wording names the macOS 15 pane (to fix
  when E1 lands, which has that file); `sck.rs`'s microphone note leaves out "or the app it was
  started from"; `push/mod.rs:121`'s comment; and for the documents: SMB on a Mac in
  `docs/destinations.md`, and the Windows-only rows of `docs/settings.md`'s General section.
- **E1 pause:** built, reviewed (no fix round), `macos/e1-pause` pushed and merged into
  integration (clippy clean, 748 tests, the recorder's tests 8 runs of 8). While an MP4 is
  recording the icon's menu has "Pause recording" / "Resume recording"; the paused stretch is left
  out of picture and sound (`sck::PauseSwitch`, `Pauses`); `record_mac::Pausing` gives the menu
  the recording's switch, so the shared loop is untouched. Known gaps: **a GIF can't be paused**
  (the shared `write_gif` times frames by when they arrive; its menu shows only Stop); the
  30-minute limit counts paused time (Windows counts recorded time); there's no time display.
  The real-screen pause test passes; choosing Pause from the menu with a real click is for a
  person. With it: the `record_mac` test follows the pane's name, and `--check-recording`'s
  microphone line says "or the app it was started from".
- **E4 drag out:** built, reviewed (no fix round), `macos/e4-drag-out` pushed and merged into
  integration. `mac/drag.rs` begins an AppKit dragging session of file URLs from the library's
  view; it's always a copy. Dragging out has its own switch, `platform::DRAG_OUT` (Windows and
  macOS); `EXTRAS` still gates the rest. AppKit keeps the mouse-up, so the source hands winit one
  when the drag ends (inside the window, then a "pointer left", or egui never sees it). A drop
  back on the library still arrives (answering "none" for drops inside the app doesn't stop
  it), so the library leaves out the files of its own drag (`leave_out_dragged`). Tried with
  synthetic mouse events: one file and two files to a Finder folder, back onto the library,
  onto the menu bar. For a person: Esc to cancel, Mail/Messages/a browser, the built app.
- **E5 `.mov`:** built, one fix round, reviewed, `macos/e5-mov` pushed and merged into
  integration (clippy clean, 768 tests, Linux and Windows lint clean). On macOS only, `.mov` is
  a library file (`Kind::Mov`): listed, played (length, size and sound asked of AVFoundation,
  not `mp4.rs`), trimmed, saved as a GIF. Bring-in takes macOS's screen recordings too, but only
  once the file is finished (its boxes add up, it has a `moov`, not fragmented): macOS writes
  nothing while the screen is still, so the modified time alone would move one mid-recording.
  "Screen Recording …" files count as recordings for clean-up and Move them here. Tried since
  on a real one (`screencapture -V 4`, 2 MB, no sound; the command doesn't mark its file, so
  the mark was put on by hand): bring-in moved it from the Desktop of a throwaway home folder
  into RSnip's, the library listed it with its first frame, and it played to its end. Not tried
  on a real one: trimming, saving as a GIF, one with sound, and one Shift-Command-5 marked.
- **Trimming fault found by E5 and fixed in shared `mp4.rs`:** a cut dropped the AAC roll sample
  group (`sgpd`/`sbgp`) that AVFoundation writes, so every trimmed macOS recording played its
  sound 44 ms early. A cut keeps a sound track's roll group now; a source without one cuts
  exactly as before (tested). Whether Windows' or Linux's recordings carry the group, and so
  change, is not known here. Other sample groups are still left out of a cut.
- **E2 pin:** built, reviewed (no fix round), `macos/e2-pin` merged into integration.
  `rsnip --pin <file> [--temporary]` is a role of its own on macOS (`gallery/pin.rs`, plain
  egui; `Role::Pin`, floating on every Space): opens at actual size (shrunk to 90% of the
  display under the pointer), drag to move, scroll to fade (never under 20%), Command-scroll or
  pinch to zoom (25% to 400%, less if the graphics card's largest texture is smaller),
  double-click or Esc closes, Command-C copies, Command-0 is actual size; the right-click menu
  is AppKit's own (`mac/menu.rs`), as an egui menu is cut off by a small pin. The editor's pin
  writes the edited picture to the runtime folder and the pin deletes it (`--temporary` only
  ever deletes a file in that folder). Pinning has its own switch, `platform::PIN` (Windows and
  macOS). Integration with it: clippy clean, 785 tests, Linux and Windows lint clean. Tried on
  the real screen with a throwaway home folder and synthetic input: it opens on the floating
  level at the picture's size in points, centred; scrolling fades it (to 0.7, back to 0.9);
  Command-scroll zooms it about the pointer; the native menu opens and looks right, and its
  Actual size and Save to library items work; the temporary file is deleted; a double-click and
  Esc close it. For a person: the pinch, dragging it about, Command-C, and other Spaces.
- **Sentences the extras' builders gave for the documents (one pass, after E3):**
  - `docs/macos.md`, what works / library: "Drag a thumbnail out of the library to copy the file
    into Finder, onto the Desktop, or into Mail, Messages, a chat app or a browser's upload area;
    if it's one of several selected, all of them go. It's always a copy (holding Command doesn't
    make it a move), and dropping it back on the library does nothing."
  - same: "The library also lists macOS's own screen recordings (QuickTime `.mov` files from
    Shift-Command-5 or QuickTime Player) in its folder. They show their first frame, play with
    their sound, can be trimmed (the trimmed copy is another `.mov` beside it, starting at the
    keyframe at or before where you chose) and can be saved as a GIF. A `.mov` that can't be
    played (a codec macOS has no decoder for, a damaged file) says why in the player."
  - same: "Pin to screen (in the editor's Export menu and a thumbnail's right-click menu) keeps a
    picture on top of other windows on every Space. Drag it to move it, scroll over it to fade
    it, Command-scroll or pinch to zoom it, and double-click it or press Esc to close it.
    Right-click or Control-click it to copy it, save it to the library or show it at its actual
    size. Pins stay open after the library and the menu-bar icon close."
  - `docs/settings.md`, Library & editor: "**Bring in macOS's screenshots and recordings** (macOS,
    off by default): moves new screenshots and screen recordings from where macOS saves them into
    RSnip's folder. Only files macOS marked as its own captures are moved, never anything else
    there, and a recording only once macOS has finished writing it." And for clean-up and Move
    them here: "On macOS, macOS's screen recordings ("Screen Recording …") count as recordings
    too."
  - `docs/command-line.md`: "`rsnip --pin <file>` (Windows and macOS) pins a picture to the
    screen."
  - `docs/building.md`, by hand: "Drag out (macOS): drag a thumbnail to a Finder window and check
    a copy arrives and the original stays; select two and drag both; drag one back onto the
    library and check nothing is added; press Esc mid-drag and check nothing happens."
  - Wherever pinning, dragging files out, `.mov` or "the display under the pointer" is given as a
    limit of macOS (README, `docs/macos.md`'s "Not on macOS yet"), it no longer is. Also owed
    from the follow-up pass: SMB on a Mac in `docs/destinations.md` (Homebrew's `samba`), and the
    Windows-only rows of `docs/settings.md`'s General section.
- **E3 overlay: merged** (`macos/e3-overlay`, read in the main session). Every display is frozen
  at once (`mac::screen::freeze`, with the windows the window server lists, no names read) and
  the picker opens a window over each (`pick_area::Request`: `--frame` for each display after
  the first, `--windows <file>`, `--magnifier`; the answer ends with the frame's number when
  there's more than one). The reckoning is in `gallery/picking.rs`, built and tested on every
  system. A click takes the window under the pointer (bare desktop: the whole screen), a drag
  the pixels dragged over (both ends included, as on Windows), Return the screen the pointer is
  on, M shows or hides the magnifier (Settings' Show magnifier, on by default). Recording an
  area and the scrolling capture pick on any display the same way. Tried on the real screen
  (one display, a throwaway home folder, synthetic input): hovering outlines the window in
  front, the magnifier follows and flips at the corner, a click gave the window's 3044 × 1844,
  a 200 × 150 point drag 401 × 301 pixels, Return the whole 3274 × 2048, Esc nothing. For a
  person with a second display: the picker on both at once, the keyboard following the pointer
  across them (Esc, Return and M on the other display), and an area picked on the second one.
  Sentences for the documents: `docs/macos.md` (the picker is on every display; click a window;
  the magnifier and M), and the overlay no longer under "Not on macOS yet".
- **Extras:** E1 to E5 are in, and so is their documents pass (`macos/extras-docs`: `README.md`
  and `docs/` say what macOS now does, the builders' sentences above among them). The pass found
  that the magnifier's setting had no switch on macOS: Settings → Capture now has *Show the
  magnifier* and the capture panel *Magnifier* there (`platform::MAGNIFIER`, as `platform::PIN`),
  seen on the real screen. E6 waits for a certificate. Left: the hands-on pass.
- **A crash on the hosted Mac, seen once, cause not found:** on 02737c7 the macOS job's
  `cargo test` died with SIGSEGV (run 46245255003, first attempt) and named no test. By the order
  tests run in, it was during `gallery::player::avf::tests` (`a_cut_keeps_the_sound_in_step`,
  `fits_frames_into_the_size_asked_for`, `plays_every_frame_in_order` or `plays_in_the_library`
  were under way; `keeps_the_sound_in_step` had just finished). Nothing in that push touches the
  player. Rerunning the job passed, and on this Mac the player's tests passed 25 times alone and
  10 times with their neighbours (`gallery::pl`). If it comes back: it may be a real fault in
  `player/avf.rs` (a decoder or the audio engine torn down while a callback runs), so look there
  before calling it the runner's. The crash reports on this Mac named
  `crash::tests::crash_child` are that test's own, made on purpose.
- **Stand-ins to remove:** code comments name the package that fills each stub ("P4", "P8"…); each
  package deletes its own markers and any `allow(dead_code)` put there for it.

## The hands-on pass: what's left for a person, in one list

Gathered from the entries above, to go through at the Mac, best in a built `RSnip.app`
(`installer/macos/build.sh`), which macOS asks for its permissions afresh (the terminal's don't
count for it).

1. **Permissions, first run:** the prompts for Screen Recording, the camera, the microphone and
   Accessibility (scrolling capture), and what RSnip says when each is refused.
2. **The picker:** drag accuracy at the edges, Esc and Return, clicking a window, M. With a second
   display: the picker on both at once, Esc, Return and M after moving to the other one, and an
   area picked on the second (a screenshot, a recording and a scrolling capture).
3. **Recording:** dragging an area; `--record-screen` and macOS's picker (a display, a window);
   the camera's bubble and where it lands; recording from the icon's menu and from the capture
   panel; `--record` with no icon running; pausing from the icon's menu. The microphone: the
   ignored tests `asks_for_the_microphone`, `records_the_microphone` and
   `mixes_the_microphone_with_the_macs_sound`.
4. **Shortcuts:** setting one in Settings, re-using a key that's already a shortcut, and
   Shift-Command-2 itself.
5. **The menu-bar icon** as it looks, its menu, the capture panel (with its new *Magnifier*).
6. **Platform services:** the open panels (a folder, a watermark picture), and *Start when you
   sign in* across a sign-out.
7. **Pin:** pinching, dragging it about, Command-C, other Spaces.
8. **Drag out:** Esc mid-drag, into Mail, Messages and a browser.
9. **`.mov`:** a Shift-Command-5 recording with sound, brought in, trimmed and saved as a GIF.
10. **The rest of "End-to-end verification"** below: a push with a Keychain password, an update
    from a previous build.

## Order and parallelism

| Wave | Packages | Notes |
|---|---|---|
| 0 | P0 | Alone. Everything else branches from it. |
| 1 | P1, P2, P3, P4, P5, P6, P7 | File-disjoint. At most 3 agents at once (6 CPU threads, one build tree each). P2 first: three packages wait on it. |
| 2 | P8, P9, P12, P13 | |
| 3 | P10, P11 | |
| 4 | P14 | |

## Build and review loop (per package)

1. Opus agent works in a worktree from the current base, follows its section, and reports: what it
   did, what it could not verify, any file touched outside "Owns".
2. Fable reviews here: reads the whole diff; runs `cargo build`, `cargo clippy --locked
   --all-targets -- -D warnings`, `cargo test --locked`; runs the package's "Done when" steps on
   this Mac (you are asked only for steps needing a person: permission prompts, dragging).
3. Problems go back to the same agent once. Anything still wrong is fixed in this session.
4. The branch is pushed and opened as a pull request against `main`, so Windows, Linux and macOS
   CI run. The owner merges; nothing merges with a red job. The next wave branches from the
   updated `main`.

## Risks, each checked early in its package

- **Overlay window through eframe** (P2): level and focus may fight winit. Spike first; fallback named.
- **Main-thread run loop for the icon** (P8): the one real restructuring of shared Linux code.
  Guarded by keeping the loop body unchanged and by the Linux desktop tests.
- **objc2 coverage and delegate threading** (P9): `SCStreamOutput` on a dispatch queue feeding
  Rust. If a binding is missing, call it with `msg_send!`; do not add Swift.
- **Ad-hoc signing and permissions** (P7, P13): macOS ties grants to the code signature, so with
  ad-hoc signing users must re-grant Screen Recording after each update. A stable identity
  (Developer ID, or a self-signed certificate kept as a CI secret) removes this; the workflow takes
  either through `CODESIGN_IDENTITY`.
- **Hosted macOS runners** lack screen and camera permission: such tests skip through
  `testing::skipped` and are run by hand here.
- **Regression on Linux/Windows** from P0's moves: reviewed as moves, proven by CI.

## End-to-end verification (P14)

On this Mac, from a bundle built by P7: first-run permission prompts; every capture mode; picker
accuracy; library, editor, search by text; MP4 and GIF recording with system sound, microphone and
camera; playback, trim, convert; menu-bar menu, capture panel, hotkeys; push to one destination with
a Keychain password; start at sign-in; update from a previous build. `cargo test` and clippy clean;
CI green on all three systems.

## Later: extras (planned after parity)

E1 pause recording (icon menu). E2 pin to screen. E3 capture overlay: all displays at once, click a
window, magnifier. E4 drag files out of the library. E5 `.mov` in the library and bring-in of macOS
screen recordings. E6 Developer ID signing, notarization, `SMAppService`.
