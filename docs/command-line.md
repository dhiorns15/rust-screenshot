# Command line

The installer doesn't put RSnip on the PATH, so on Windows give its full path, e.g. in PowerShell
`& "$env:LOCALAPPDATA\Programs\RSnip\rsnip.exe" --system-info` (or `rsnip.exe` in the folder the
zip was unpacked to).
On macOS the program is inside the app: `/Applications/RSnip.app/Contents/MacOS/rsnip`.

```
rsnip                  start the tray app
rsnip --region         start a region capture (uses the running instance if there is one)
rsnip --full           capture all monitors
rsnip --delay N        start a region capture in N seconds
rsnip --text           select an area and copy the text in it, or the QR code in it
rsnip --last           capture the same area as last time
rsnip --scroll         pick a window, scroll it and capture its whole length
rsnip --record         pick an area and record it (run again to stop)
rsnip --gallery [file] open the library, optionally with a file selected
rsnip --pin <file>      pin an image on top of other windows
rsnip --update         check for a newer version and install it
rsnip --settings       open the Settings window
rsnip --capture-panel   open the capture panel, as clicking the tray icon does
rsnip --camera [camera] show the camera's bubble, as recordings do, to try it
rsnip --system-info    print what Settings → System info shows, for a bug report
```

On Linux:

```
rsnip [file]           open the library, optionally with a file selected
rsnip --region         pick an area of the screen and capture it
rsnip --full           capture the whole screen
rsnip --delay N        pick an area to capture in N seconds
rsnip --text           select an area and copy the text in it (needs Tesseract), or the QR code in it
rsnip --last           capture the same area as last time
rsnip --scroll         drag over what scrolls, scroll it and capture its whole length (X11 only)
rsnip --gallery [file] open the library, optionally with a file selected
rsnip --update         check for a newer version and install it (.deb and .rpm installs)
rsnip --settings       open the Settings window
rsnip --capture-panel   open the capture panel, as the icon's menu does
rsnip --record         pick an area and record it (run again to stop)
rsnip --record-screen  pick a screen or window and record it (run again to stop)
rsnip --camera [camera] show the camera's bubble, as recordings do, to try it
rsnip --tray           put RSnip's icon in the top bar or panel (the library does this itself)
rsnip --tray-quit      remove it again
rsnip --system-info    print what Settings → System info shows, for a bug report
```

On macOS (see [RSnip on macOS](macos.md) for what each does there):

```
rsnip [file]           open the library, optionally with a file selected
rsnip --region         pick an area, or click a window, on any display and capture it
rsnip --full           capture all displays, as one image
rsnip --delay N        pick an area to capture in N seconds
rsnip --text           select an area and copy the text in it, or the QR code in it
rsnip --last           capture the same area as last time
rsnip --scroll         drag over what scrolls, scroll it and capture its whole length
rsnip --pin <file>     pin an image on top of other windows
rsnip --gallery [file] open the library, optionally with a file selected
rsnip --update         check for a newer version and install it over RSnip.app
rsnip --settings       open the Settings window
rsnip --capture-panel   open the capture panel, as clicking the menu-bar icon does
rsnip --record         pick an area and record it (run again to stop)
rsnip --record-screen  pick a screen or window in macOS's picker and record it (run again to stop)
rsnip --check-recording record a moment of a test picture and say how recording works
rsnip --camera [camera] show the camera's bubble, as recordings do, to try it
rsnip --tray           put RSnip's icon in the menu bar (the library does this itself)
rsnip --tray-quit      remove it again
rsnip --system-info    print what Settings → System info shows, for a bug report
```

macOS asks for the terminal's permissions, not RSnip.app's, for what RSnip does from a terminal,
except what it hands to a menu-bar icon already running from RSnip.app (see
[Permissions](macos.md#permissions)).
