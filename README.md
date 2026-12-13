<div align="center">

<img src="assets/glint-256.png" width="96" alt="Glint logo">

# Glint

**A fast, tiny snipping tool for Windows 11. Snip, it is on your clipboard. Click the preview to draw on it.**

[![Release](https://img.shields.io/github/v/release/Maxaubert/Glint?color=8b5cf6&label=release)](https://github.com/Maxaubert/Glint/releases/latest)
[![CI](https://img.shields.io/github/actions/workflow/status/Maxaubert/Glint/ci.yml?branch=main&label=ci)](https://github.com/Maxaubert/Glint/actions/workflows/ci.yml)
[![Platform](https://img.shields.io/badge/platform-Windows%2011-8b5cf6?logo=windows11&logoColor=white)](#install)
[![Rust](https://img.shields.io/badge/built%20with-Rust-8b5cf6?logo=rust&logoColor=white)](https://www.rust-lang.org)
[![License](https://img.shields.io/badge/license-MIT-8b5cf6)](LICENSE)

<img src="assets/editor.png" width="760" alt="The Glint editor with an arrow and a circle drawn on a capture">

</div>

## Why Glint

- **Under 2 MB of RAM while it waits** in the background, with no tray icon. The editor is a separate program that starts only
  when you open it and frees everything when you close it.
- **Instant.** The screen is frozen the moment you press the hotkey (about 60 ms on a 4K screen), so
  menus and tooltips stay in the shot.
- **Clipboard first.** Every snip is copied (PNG with transparency, plus the formats older apps need).
  Nothing is saved unless you ask.

## Features

| Snip | Preview | Editor |
|---|---|---|
| `Win+Shift+S` opens the overlay (press again to close) | Card in the bottom-right corner | Arrow (drag the middle to curve it) |
| Drag a box, then fine-tune with handles or arrow keys | **Click** to open the editor | Ellipse for circling things, rectangle |
| **Right-click**: the whole screen under the mouse | **Drag** it into Discord, Slack, Explorer | Highlighter that keeps text readable |
| **Middle-click**: the same area as last time | Save with one click | Text, numbered steps, pen |
| Works with the Wind magnifier: snip while zoomed, zoom out in the overlay | Stacks when you snip quickly | Blur (permanent) |
| Works across monitors with different scaling | Never steals focus | Crop, undo, copy, save PNG, JPEG or WebP |

<img src="assets/overlay.png" width="600" alt="The snip overlay: dimmed screen, selected area with handles and its size">

## Install

Download `Glint-Setup-x64-<version>.exe` from the [latest release](https://github.com/Maxaubert/Glint/releases/latest)
and run it. It needs admin rights, installs to `C:\Program Files\Glint` and starts with Windows.
The installer is not signed yet, so SmartScreen may warn on first run.

To work over apps that run as administrator (such as Task Manager), Windows requires a signed program.
Setup therefore makes a certificate on your PC (`CN=Glint Local Signing`), trusts it, signs `glint.exe`
with it and deletes the private key. Uninstalling removes the certificate. The editor runs with normal
rights. Commands such as `glint.exe region` must be started through the shell (Explorer, a shortcut,
`Start-Process`).

## Use

| Where | Key or action | Does |
|---|---|---|
| Anywhere | `Win+Shift+S` | Open the snip overlay |
| Overlay | Drag and let go | Snip the box (with `capture_on_release = false`: adjust, then `Enter`) |
| Overlay | Right-click / middle-click | Full screen / last area |
| Overlay | Arrows, `Shift`+arrows, `Ctrl` for 10 px | Move / resize the box |
| Overlay | `F`, `Shift+F`, `Esc` | Full screen, all screens, cancel |
| Editor | `V A R O H P T N B C` | Select, arrow, rectangle, ellipse, highlight, pen, text, step, blur, crop |
| Editor | `1` to `6`, `[` and `]` | Colour, thinner and thicker |
| Editor | `Ctrl+Z`, `Ctrl+Y`, `Delete` | Undo, redo, delete the selected shape |
| Editor | `Ctrl+C`, `Ctrl+S`, `Enter` | Copy, save, copy and close |

Glint has no tray icon. Open **Glint** from the Start menu while it runs to get Settings; quit it
from Settings > About.

## Settings

Open **Settings** from the gear in the editor or from Glint in the Start menu. It follows Windows light and dark mode, and every change applies within a few seconds. The same settings live in `%APPDATA%\Glint\config.toml`:

```toml
preview_seconds = 6          # how long the preview card stays
save_dir = 'D:\Screenshots'   # default: Pictures\Glint
capture_on_release = true    # snip when you let go; false = adjust the box, then Enter
hdr_color_correction = true  # automatically tone-map HDR displays so colours are not washed out

[hotkeys]
region = "Win+Shift+S"   # Glint takes this from the Windows Snipping Tool
fullscreen = ""              # optional, for example "Ctrl+Alt+F"
repeat = ""                  # optional, for example "Ctrl+Alt+R"
```

## Build from source

```powershell
pwsh tools/build.ps1                     # release build: glint.exe, glint-ua.exe (installer), glint-editor.exe
cargo test --workspace                   # unit tests
pwsh tools/e2e/run.ps1 -Release          # end-to-end, on a hidden desktop
makensis /DVERSION=0.1.0 installer\glint.nsi   # dist\Glint-Setup-x64-0.1.0.exe
```

| Crate | Role |
|---|---|
| `glint-core` | Geometry, images, PNG and DIB codecs, clipboard, config |
| `glint-capture` | GDI, WGC and DXGI screen capture, automatic HDR tone mapping, monitor layout |
| `glint` | The background daemon: hotkeys, overlay, preview card (plain Win32, no UI toolkit, no tray icon) |
| `glint-editor` | The editor (Slint UI, tiny-skia drawing) |

Design notes and the roadmap of ideas: [docs/2026-11-12-v1-spec-and-plan.md](docs/2026-11-12-v1-spec-and-plan.md).

## Credits

The capture sound is "Camera shutter" (6305) from the Freesound community on
[Pixabay](https://pixabay.com/sound-effects/), used under the Pixabay Content License, pitched up one semitone.

## License

[MIT](LICENSE)
