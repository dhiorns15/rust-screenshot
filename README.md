# RSnip

[![CI](https://github.com/dhiorns15/rust-screenshot/actions/workflows/ci.yml/badge.svg)](https://github.com/dhiorns15/rust-screenshot/actions/workflows/ci.yml)

A small, open-source, Snagit-style screenshot tool for Windows, Linux and macOS, written in Rust.
On Windows it does everything below; on Linux and macOS it takes screenshots and recordings too,
from the command line, a shortcut or its icon, with a few things Windows-only (see
[RSnip on Linux](docs/linux.md) and [RSnip on macOS](docs/macos.md)).

![RSnip's editor with a marked-up screenshot, and the library of screenshots beside it](docs/images/rsnip.png)

## Highlights

- **Capture** a region, a window, one screen or all screens, the same area as last time, a long
  page with a scrolling capture, after a delay, or just the text (OCR) or QR code in an area. On Windows it
  takes over Print Screen (and optionally Win+Shift+S), freezes the screen to select from, and can
  pin a capture to the screen. Or click the tray icon for a capture panel with the options for an
  image or a video, and a red button to start. [More](docs/capturing.md)
- **Copied and saved** every time: each capture goes to the clipboard and to RSnip's folder, and
  every action can have its own shortcut. [Settings](docs/settings.md)
- **Annotate** with arrows, lines, boxes, ellipses, steps, text, highlighter, spotlight, zoomed-in
  callouts and a pen, and crop or cut out a strip. Everything stays selectable, and annotations stay editable after saving.
  Copies and exports can get your watermark, a border and a drop shadow, and be shrunk on the way.
  [More](docs/editor.md)
- **Hide what shouldn't be seen** with blur, pixelate or redact, or let *Auto-redact* find the
  emails, keys and card numbers for you. [More](docs/editor.md#tools)
- **Copy text** from a screenshot: pick out the words and copy them, or what a QR code in it holds. [More](docs/editor.md#tools)
- **Record** an area to MP4 or GIF, with the computer's sound, your microphone and your camera in
  a round bubble on top, pause it (on Windows and macOS) to leave a stretch out, play it in the library with its sound, trim it to a new file without
  re-encoding, and save an MP4 as a GIF or a GIF as an MP4. [More](docs/capturing.md#sound-in-recordings), [the camera](docs/capturing.md#camera-in-recordings)
  and [the player](docs/editor.md#recordings)
- **Library and Gallery**: browse every screenshot, grouped by date (the groups fold away), and
  search by the words in them, the app and window they came from, their name, and (if you turn on
  AI descriptions, with your own key) what they show. The Gallery page
  shows large thumbnails, sorted by date, name, size or type, with the selected one's details beside
  it. Paste or drop in a picture from elsewhere to annotate it too. [More](docs/editor.md#the-library)
- **Push to other places**, as they're saved or when you choose: SFTP, WebDAV, S3, SMB shares,
  FTPS, Dropbox, Google Drive, OneDrive, Discord, Slack, Immich, PhotoPrism, or any upload API
  (ShareX `.sxcu` uploaders too), shrinking screenshots to a width you choose on the way. [More](docs/destinations.md)
- **Updates** itself when you want it to: it says when a new version is out, and an installed copy
  can download, check and install it. [Settings](docs/settings.md)
- **Windows, Linux and macOS**: Windows has everything; Linux has the library and editor,
  screenshots and recording, and scrolling capture on X11; macOS has all that too, from an icon in
  the menu bar, with pinning, dragging files out and pausing an MP4 recording as well, and lists,
  plays and trims macOS's own `.mov` screen recordings. Linux has no pinning or dragging files out,
  and can't pause a recording. [RSnip on Linux](docs/linux.md), [RSnip on macOS](docs/macos.md)

## Download

Get the [latest release](https://github.com/dhiorns15/rust-screenshot/releases/latest).

- **Windows** (10 or later, 64-bit): the installer, `rsnip-vX.Y.Z-windows-x64-setup.exe`, or
  `rsnip.exe` on its own (also in a zip). See [Installing on Windows](docs/windows.md).
- **Linux** (x86-64): a `.deb`, an `.rpm` or `rsnip-vX.Y.Z-linux-x64.tar.gz`. See
  [Installing on Linux](docs/linux.md#installing-on-linux).
- **macOS** (14 or later, Apple Silicon): `rsnip-vX.Y.Z-macos-arm64.dmg`. See
  [Installing on macOS](docs/macos.md#installing-on-macos).

## Documentation

- [Installing on Windows](docs/windows.md): the installer, or `rsnip.exe` on its own
- [Capturing](docs/capturing.md): every way to capture or record, and the shortcuts
- [The editor, library and Gallery](docs/editor.md): tools, saving, exporting, search, the Gallery
  and trimming and converting recordings
- [Places to push to](docs/destinations.md): sending to other places, and how to set up each
- [Settings](docs/settings.md): each section of the Settings window, and crash reports
- [Command line](docs/command-line.md): the `rsnip` options
- [RSnip on Linux](docs/linux.md): what works, installing, screenshots and recording
- [RSnip on macOS](docs/macos.md): what works, installing, permissions, screenshots and recording
- [Troubleshooting](docs/troubleshooting.md)
- [Building](docs/building.md): from source, the tests and releases

The full index is [docs/README.md](docs/README.md).

## Contributing

Contributions are welcome, including AI-assisted ones (every pull request is also reviewed with AI).
See [CONTRIBUTING.md](CONTRIBUTING.md) for building, the test suite and what a pull request needs.

## License

MIT
