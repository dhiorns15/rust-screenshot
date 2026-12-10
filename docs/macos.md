# RSnip on macOS

## What works on macOS

RSnip runs on Apple Silicon Macs with macOS 14 or later. The library and editor work
as on the other systems, and RSnip takes screenshots (a region, all screens, the last area, text and
QR codes, scrolling captures) and records the screen, with the Mac's sound, your microphone and your
camera. Everything is done with what macOS has built in: there's nothing else to install. It keeps
its icon in the menu bar, which holds your [keyboard shortcuts](#keyboard-shortcuts), and opens the
capture panel when you click it. Copying as files (screenshots, recordings, several from the
library) works as on Windows, to paste into Finder, a chat or an email. In the library and editor,
the shortcuts these docs write with Ctrl use Command (⌘Z to undo, ⇧⌘Z to redo), and the hover
texts say so.

Drag a thumbnail out of the library to copy the file into Finder, onto the Desktop, or into Mail,
Messages, a chat app or a browser's upload area; if it's one of several selected, all of them go.
It's always a copy (holding Command doesn't make it a move), and dropping it back on the library
does nothing.

The library also lists macOS's own screen recordings (QuickTime `.mov` files from Shift-Command-5
or QuickTime Player) in its folder. They show their first frame, play with their sound, can be
trimmed (the trimmed copy is another `.mov` beside it, starting at the keyframe at or before where
you chose) and can be saved as a GIF. A `.mov` that can't be played (a codec macOS has no decoder
for, a damaged file) says why in the player. *Bring in macOS's screenshots and recordings*, in
*Settings → Library & editor*, moves new ones into RSnip's folder as they're made (see [Installing
on macOS](#installing-on-macos)).

*Pin to screen* (in the editor's *Export* menu and a thumbnail's right-click menu, or `rsnip --pin
<file>`) keeps a picture on top of other windows on every Space. Drag it to move it, scroll over it
to fade it, Command-scroll or pinch to zoom it, and double-click it or press Esc to close it.
Right-click or Control-click it to copy it, save it to the library or show it at its actual size.
Pins stay open after the library and the menu-bar icon close.

Not on macOS yet:

- Pausing a GIF recording (an MP4 can be [paused](#pausing)).
- WebM recordings, which RSnip makes on Linux when there's no H.264 encoder: the library lists
  them, but they can't be played on a Mac.

To build it yourself instead, see [Building](building.md#on-macos).

## Installing on macOS

Download `rsnip-vX.Y.Z-macos-arm64.dmg` from the
[latest release](https://github.com/dhiorns15/rust-screenshot/releases/latest), open it and drag
**RSnip** onto **Applications**, then open RSnip from Applications. (The `.zip` beside it is the
same app, for RSnip's updater.) Open it from Applications rather than from the disk image or your
Downloads folder: a copy run from there can't [update itself](#settings-and-updates-on-macos).

A release that isn't notarized by Apple is one macOS won't open the first time, as it can't check
who made it: allow it under *System Settings → Privacy & Security*, then open it again. After that
it opens as any other app.

Opening RSnip opens the library, which puts RSnip's icon in the menu bar. Screenshots and recordings
go to `~/RSnip` (the `RSnip` folder in your home folder) unless you choose another in *Settings →
Library & editor*. macOS's own screenshot keys (Shift-Command-3, 4 and 5) keep working and keep
saving where they did, to the Desktop or the folder chosen in the Screenshot app's *Options*. Turn
on *Bring in macOS's screenshots and recordings*, in the same place, and RSnip moves each new
screenshot and screen recording from there into its folder as it's made, so the library has them
too. It moves only the files macOS marked as its own captures, never anything else in that folder,
and a recording only once macOS has finished writing it. Only those made since you turned it on are
moved (*Move them here*, when you change RSnip's folder, is for the ones before). It's off unless
you turn it on; the menu-bar icon or the library does it.

To remove RSnip, first turn off *Start when you sign in* in *Settings → General* if it's on, then
move RSnip.app to the Trash. Your screenshots and settings are kept.

## Permissions

macOS asks before an app may see the screen, use the microphone or the camera, scroll other apps'
windows, or show notifications. RSnip asks for each when you first use what needs it:

| Permission | What needs it | When it's asked for |
| --- | --- | --- |
| *Screen & System Audio Recording* (*Screen Recording* on macOS 14) | Every screenshot, scrolling capture and recording, and the Mac's sound in recordings | The first time you capture or record. That first one stops, and a notification says where to allow it; after that, a screenshot without it opens the right pane of System Settings |
| *Microphone* | Recordings with *Microphone* on | Just before the first such recording starts. RSnip waits up to a minute for an answer, then records without it |
| *Camera* | The camera's bubble | When the bubble first opens: for a recording with *Camera* on, on the capture panel's Video tab, or with `rsnip --camera` |
| *Accessibility* | Scrolling capture, which turns the mouse wheel in another app's window | The first scrolling capture. That one stops, and the notification says where to allow it; after that, a scrolling capture without it opens the right pane |
| Notifications | RSnip's messages: "Screenshot copied to clipboard", "Recording saved", and why something didn't work | The first time RSnip.app has something to say |

The first four are in *System Settings → Privacy & Security*; notifications are in *System Settings
→ Notifications*. Keyboard shortcuts need no permission. Whenever one is missing, RSnip's message
says which pane to allow it in, so nothing fails without a word. With notifications refused, or
not answered yet, RSnip still shows its messages through AppleScript, as from Script Editor; it
always does when it isn't run as RSnip.app.

macOS gives each permission to the app RSnip runs as: **RSnip.app** when it's opened from Finder
or the Dock, or started at sign-in. Run `rsnip` from a terminal (as `cargo run` does) and it's the
terminal that's asked, and allowed, for everything RSnip starts from there, the menu-bar
icon included. A command run in a terminal while the menu-bar icon is already running from
RSnip.app, such as `rsnip --region`, is handed to the icon, so RSnip.app's permissions apply.

The releases are signed ad hoc unless the project has a developer certificate to sign them with.
macOS knows an ad-hoc signed app only by its code, which every new version changes, so to macOS
each update is a new app: it asks for the permissions again (allow RSnip as before), and the
Keychain asks once more whether RSnip may use its saved passwords. RSnip says so when it installs
an update. A release signed with a certificate keeps them (see [Building](building.md#on-macos)
for why).

## Screenshots on macOS

Press Shift-Command-2, the one shortcut RSnip has from the start, or click the menu-bar icon for
the capture panel, or run one of these (the program is inside the app, so give its whole path,
e.g. `/Applications/RSnip.app/Contents/MacOS/rsnip --region`):

| Command | What it does on macOS |
| --- | --- |
| `rsnip --region` | Freezes every display at once and shows the [picker](#the-area-picker) on all of them, to drag over the part to capture, click a window or take a whole display. Esc cancels |
| `rsnip --full` | Captures every display at once, as one image laid out as they're arranged |
| `rsnip --delay 5` | A region capture in 5 seconds (1 to 60): the displays are frozen when the time is up |
| `rsnip --last` | The same area as last time, on the display under the pointer; if that display isn't the size the area was picked on, you pick again |
| `rsnip --text` | Drag over text, on any display, to copy it, or over a QR code to copy what it holds |
| `rsnip --scroll` | A [scrolling capture](#scrolling-capture) |

As on the other systems, the screenshot is copied to the clipboard and saved to RSnip's folder (or
opened in the editor, as Settings says), and a notification says so. Captures don't include the
mouse pointer. RSnip's icon takes the screenshot, starting if it isn't running.

### The area picker

`rsnip --region`, `--text`, `--scroll` and recording an area all pick the same way. RSnip freezes
every display at once and shows the picker on each, covering the whole display, menu bar and Dock
too, pixel for pixel; pick on whichever display you like. A line at the top says what to do: "Drag
over the area to capture · Click a window · Return: this whole screen · M: magnifier · Esc:
cancel". Hovering outlines the window under the pointer. A click takes that window as it looked,
with anything in front of it; a click on bare desktop takes the whole screen; a drag takes the
area; Return takes the whole of the display the pointer is on; Esc cancels. When recording, a
clicked window means that part of its display (recording a window by itself is still macOS's own
picker, see [Recording on macOS](#recording-on-macos)).

A magnifier next to the pointer shows the pixels under it, enlarged, with the pixel's position
(unlike on Windows, not its colour). M hides or shows it. *Show the magnifier* in *Settings →
Capture* (or *Magnifier* in the capture panel) decides whether it starts shown; it's on unless you
turn it off.
`rsnip --last` is unchanged: the same area as last time, on the display under the pointer.

Text is read with macOS's own text recognition (Vision), so there's nothing to install, and the
text never leaves the Mac. It also makes screenshots searchable by their words in the library
(*Read text in screenshots for search*, in *Settings → Library & editor*). QR codes are read
without it.

### Scrolling capture

*Scrolling capture…* in the icon's menu, *Scrolling* in the capture panel, or `rsnip --scroll`
captures a page or document longer than the screen. Pick the part that scrolls in the
[picker](#the-area-picker), on any display: drag over it, or click its window (Return takes the
whole display the pointer is on). RSnip moves the mouse pointer there, turns the mouse wheel until
the page stops moving, and stitches what it saw into one tall image, with a sticky header or footer
once. It then goes on like any screenshot: copied, saved and opened in the editor as Settings says.
Esc stops it early, keeping what it has; it also stops after 60 steps or 30,000 pixels. Keep the
mouse still meanwhile, as the wheel scrolls whatever is under the pointer, which goes back where it
was at the end. It needs the Accessibility permission (see [Permissions](#permissions)).

## Keyboard shortcuts

*Settings → Shortcuts* gives each action a key: *Capture region* (`--region`), *Capture all
screens* (`--full`), *Capture last region* (`--last`), *Scrolling capture* (`--scroll`), *Record
screen area* (`--record`, which stops the recording too) and *Capture text (OCR)* (`--text`). Only
*Capture region* has one from the start: Shift-Command-2, beside macOS's own Shift-Command-3, 4 and
5. *Set…* waits for you to press the keys (Esc or *Cancel* stops waiting): Command, Control or
Option with a key, or a function key on its own. Giving a key another action has moves it, and
*Clear* removes the shortcut. While recording, any of them stops the recording.

RSnip's icon in the menu bar holds the shortcuts, so they work with the library closed, as long as
the icon is there (Settings says when it isn't, with *Start RSnip*). A change takes effect within a
second, without restarting anything.

- Keys macOS keeps for itself never reach RSnip: Shift-Command-3, Shift-Command-4 and
  Shift-Command-5 are its own screenshot keys, unless you turn them off in *System Settings →
  Keyboard → Keyboard Shortcuts → Screenshots*. A key another app already holds doesn't reach
  RSnip either: pick another.
- Keys are taken by their place on the keyboard, as macOS registers shortcuts that way, so on a
  keyboard that isn't laid out as a US one, Settings may name a key by what the US key in its
  place is called.
- A key the Settings window uses itself, such as Command-Q, can't be recorded there.

## Recording on macOS

From RSnip's icon in the menu bar, choose *Record an area…* or *Record screen or window…* (or the
same on the capture panel's Video tab, or run `rsnip --record` / `rsnip --record-screen`; Settings →
Shortcuts gives *Record screen area* a key, see [Keyboard shortcuts](#keyboard-shortcuts)). For an
area, RSnip shows the [picker](#the-area-picker) on every display, still, to drag over, click a
window or take a whole display with Return. For a screen or window, macOS shows its own picker, as
it does for screen sharing, to choose a display or a window. The icon gets a red dot while
recording: click it (or *Stop recording* in its menu, or run the command again, or take a
screenshot) to finish. The recording, mouse pointer included, is saved to RSnip's folder in the
format set in *Settings → Recording* and copied as a file, ready to paste, and a "Recording saved"
notification says so. If macOS stops it part way through (the display goes, or you stop sharing from
macOS's own controls), what was recorded until then is kept and the notification says so.

Recordings are MP4s, H.264 or H.265 at 15, 24, 30 or 60 frames a second, or GIFs (12 frames a
second, no sound). There's no WebM on macOS. Recordings stop by themselves 30 minutes after they
start, time spent paused included. `rsnip --check-recording` records a moment of a test picture
with a tone, the way a recording would be made now, and says what it came out as, whether RSnip may
record the screen, which microphones it found and whether it may use them.

### Pausing

While an MP4 is recording, the icon's menu has *Pause recording* above *Stop recording*, as the
tray menu does on Windows. Everything from when you pause until you choose *Resume recording* (in
the same place) is left out of the video and its sound, so the recording plays straight through
without a gap, a frozen picture or a silence where the pause was. You can pause as often as you
like. While it's paused, the icon's tip (hold the pointer over it) says so, and the camera's bubble
stays where it is. Clicking the icon, *Stop recording*, running the command again or taking a
screenshot finishes it, paused or not; stopped while paused, the recording ends where you paused
it. There's no bar with the time and a *Pause* button, as there is on Windows: pause from the menu.
A GIF can't be paused on a Mac, so the menu has only *Stop recording* while one is recording.

### Sound

MP4 recordings include what the Mac plays (*Computer sound*, on by default) and the microphone
(off by default), mixed into one AAC track; turn either on or off in *Settings → Recording*, or on
the capture panel's Video tab. macOS records what the Mac plays without a choice of output, so
there's only the switch for it; the microphone is the default one unless you pick another. Quiet
stretches and a still screen are recorded as silence, so the sound stays in step with the picture.

Sound doesn't stop a recording from starting: if the Mac's sound can't be recorded, or the
microphone isn't connected, isn't allowed or won't start, RSnip records without it and the
"Recording saved" notification says why (and, for a microphone that wasn't allowed, where to allow
it).

### Camera

With *Camera* on in *Settings → Recording* (or on the capture panel's Video tab), recordings show
your camera in a round bubble on top (see [Camera in recordings](capturing.md#camera-in-recordings)).
The built-in camera, one plugged in and an iPhone's Continuity Camera are all listed to pick from.
The bubble stays above other windows on every Space and out of the Dock and the app switcher. A
window is recorded by itself, without what's in front of it, so there's no bubble for *Record screen
or window…* when you pick a window; the notification says so. If the camera can't be used (another
app has it, there's none, or it isn't allowed), the recording goes on without it and the
notification says why.

## The icon in the menu bar

Closing the library leaves RSnip's icon in the menu bar. Click it to open the capture panel just
below it, to take a screenshot or start a recording with the options that matter for it (see
*Capture panel* in [Capturing](capturing.md#usage)). On a Mac the panel opens below the icon each
time, wherever you dragged it before, and its Image tab has *Open in editor*, *Save to folder* and
*Magnifier*. While recording, clicking the icon stops the recording. Right-click it, or
Control-click it, for its menu:

- *Record screen or window…*, *Record an area…* and *Scrolling capture…* (while recording,
  *Pause recording* or *Resume recording*, and *Stop recording*, instead; see [Pausing](#pausing))
- *Open library*, *Open screenshots folder*, *Capture panel…* and *Settings*
- *Quit RSnip*, which takes the icon away (a recording under way is saved first)

*Settings → General* turns it off (*Keep RSnip in the background*), or puts it in the menu bar when
you sign in, without opening the library (*Start when you sign in*). That writes a LaunchAgent,
`~/Library/LaunchAgents/io.github.dhiorns15.RSnip.plist`, which takes effect from your next
sign-in and starts this copy of RSnip: if you move RSnip.app, turn it on again. The icon only goes in
the menu bar of a session signed in on the Mac itself, not, say, over SSH.

## Settings and updates on macOS

Settings live in `~/Library/Application Support/RSnip/settings.json`, or open *Settings* from the
library, the icon's menu or the capture panel. Crash reports are kept beside it in `crashes`, and
the lock files and requests RSnip's windows and icon leave each other in `run`. *Settings →
General* has the theme and the menu-bar icon's two switches; *Settings → Capture* has *Save
screenshots to the folder*, *Open the editor after capture* and *Show the magnifier*.

Passwords and keys for *Push to* and *Descriptions* are kept in the Keychain (the login keychain,
named "RSnip: …" in Keychain Access), never in RSnip's settings. Pushing to an SMB share uses
Samba's `smbclient`, as on Linux, which macOS doesn't come with: install Homebrew's `samba`
package (see [SMB share](destinations.md#smb-share)).

When a new version is out, the library's status bar links to it; turn the check off in *Settings →
Updates*. *Install* there (or `rsnip --update`) downloads the release's `.zip` of the app, checks it
against GitHub's SHA-256, checks that what's in it is RSnip, that version, for Apple Silicon, with
its signature whole, then puts it in place of RSnip.app and offers to restart RSnip. A copy signed
with a certificate is only ever replaced by one signed with the same certificate. After an
update of an ad-hoc signed copy, macOS asks for the [permissions](#permissions) again.

Where RSnip can't replace itself, Settings offers *Download* instead, with a line saying why and
what to do:

- It's running from the disk image, or from where it was downloaded (macOS runs such an app from a
  read-only copy): move RSnip.app to Applications and open it from there.
- You aren't allowed to change RSnip.app or the folder it's in (another user's, or only an
  administrator can).
- RSnip.app was moved or renamed after it was opened: quit RSnip and open it again, then update.
- It isn't in RSnip.app at all, as when it's built and run with `cargo run`.
