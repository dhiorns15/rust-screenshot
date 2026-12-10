# Troubleshooting

## On Windows

If Print Screen still opens the Windows Snipping Tool, turn off
*Settings → Accessibility → Keyboard → "Use the Print screen key to open screen capture"*.

## On macOS

**A screenshot or recording says "macOS didn't let RSnip see the screen".** Screen Recording was
refused, or hasn't been allowed yet: macOS asks only once. Turn RSnip on under *System Settings →
Privacy & Security → Screen & System Audio Recording* (*Screen Recording* on macOS 14; a
screenshot opens that pane itself after the first time). The same goes for the microphone (*Microphone*), the camera (*Camera*) and scrolling
capture (*Accessibility*): the "Recording saved" notification, or the one saying why a capture
stopped, names the pane. If RSnip runs from a terminal, it's the terminal that has to be allowed
(see [Permissions](macos.md#permissions)). If RSnip is allowed and still says it isn't, quit it
(*Quit RSnip* in the menu-bar icon's menu, and close the library) and open it again.

**macOS asks for the permissions again after an update.** An ad-hoc signed copy is a new app to
macOS each time it changes, so it's asked again: allow RSnip again, and allow it to use its saved
passwords when the Keychain asks. RSnip says so when it installs an update; a copy signed with a
certificate doesn't need it (see [Permissions](macos.md#permissions)).

**A keyboard shortcut does nothing.**

- Check that RSnip's icon is in the menu bar: the icon holds the shortcuts, and *Settings →
  Shortcuts* says *RSnip isn't in the menu bar, so these shortcuts don't work until it is*, with
  *Start RSnip*.
- macOS keeps Shift-Command-3, Shift-Command-4 and Shift-Command-5 for its own screenshots, and
  another app may hold the key you chose: give the action another key in *Settings → Shortcuts*,
  or turn macOS's off in *System Settings → Keyboard → Keyboard Shortcuts → Screenshots*.

**No notification after a capture.** RSnip.app's notifications may be turned off: turn them on for
RSnip in *System Settings → Notifications*. Until they're allowed, RSnip shows them through
AppleScript, as from Script Editor, so check that one there too.

**A recording has no sound.** GIFs never have sound. For an MP4, check that *Computer sound* (or
*Microphone*) is on in *Settings → Recording*; the "Recording saved" notification says why any
sound was left out, such as a microphone that isn't connected or wasn't allowed. A microphone
needs *System Settings → Privacy & Security → Microphone*; the Mac's own sound comes with Screen
Recording. `rsnip --check-recording` records a test tone and says whether sound works and which
microphones RSnip may use.

**RSnip's icon isn't in the menu bar.** Opening RSnip (the library) puts it there. If it doesn't
appear, check *Settings → General → Keep RSnip in the background*: it's what keeps the icon, and
Settings says *The icon isn't showing in the menu bar yet* when it's on and the icon isn't there;
turn it off and on again. The icon only goes in the menu bar of a session signed in on the Mac
itself.
