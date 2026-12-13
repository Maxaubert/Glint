# Glint

Windows 11 snipping tool in Rust. Spec, plan and decisions: `docs/2026-11-12-v1-spec-and-plan.md`.
Research (feature ideas, stack, capture APIs): `C:\Users\Admin\Documents\Claude\research\glint\2026-11-12-brainstorm-and-stack.md`.
Snip performance (causes, numbers, open items): `C:\Users\Admin\Documents\Claude\research\glint\2026-12-11-snip-performance.md`.

## Layout
- `crates/glint-core`: geometry, Image, PNG/DIB codecs, clipboard, config.toml, naming, registry settings (`system`).
- `crates/glint-capture`: GDI capture (SDR), automatic FP16 scRGB capture (WGC, DXGI as fallback) with adaptive PQ HDR tone mapping (`hdr_color_correction`), monitors.
- `crates/glint`: background daemon, plain Win32/GDI on purpose (idle RAM ~1.9 MB). Overlay, preview card.
  No tray icon (owner, 2026-11-12): a Start menu launch opens Settings; notices are message boxes.
- `crates/glint-editor`: Slint 1.18 (software renderer) + tiny-skia; model/editor/render are UI-free and unit-tested.
  Floating-dock UI (`ui/editor.slint`), settings window (`--settings`, `ui/settings.slint`), shared `ui/theme.slint`
  follows Windows light/dark. Mockups the owner chose: `docs/mockups/` (editor layout #2, settings layout #3).
- Icons: source art in `assets/icon-source/`; `python tools/icons/make_icons.py` writes `assets/glint.ico` (12 sizes)
  and the PNGs. Editor windows load the ICO from the exe resource at exact DPI sizes (`winicon.rs`).

## Rules that are easy to break
- Never add a UI toolkit, GPU context or webview to `glint.exe`: the idle RAM target is < 10 MB (e2e checks it).
- Tests must never touch the user's clipboard or screen: `GLINT_TEST_DIR` makes daemon and editor write files
  instead; e2e runs on a hidden desktop with `GLINT_TEST_SYNTHETIC` (GDI cannot copy a hidden desktop).
- Processes that post mouse messages in tests must be per-monitor DPI aware, or Windows rescales the coordinates.
- No global hotkeys that apps use (Ctrl+Shift+S/W/F/R were rejected). Default is Win+Shift+S, taken from
  Windows with a low-level keyboard hook (`hook.rs`, re-installed every 30 s); other Win+ combos also use the hook.
- Win+ hotkeys fire in any press order (`chord.rs`, owner 2026-12-11). A key pressed with Win but before the
  other modifier is held back 250 ms, then sent on, so Win+S still works.
- Overlay is a plain crosshair: no loupe, no guide lines (owner, 2026-11-12).
- Wind (owner's magnifier) zooms every capture API: `wind.rs` asks Wind for a capture blink (Wind #565).
- No window capture (owner decision, 2026-11-12).
- Installed `glint.exe` has UIAccess and runs at High integrity (works over admin apps). Start children with
  `glint_core::system::launch` (shell), never `Command`, so they stay normal. `CreateProcess` can refuse
  `glint.exe` itself. The signing certificate subject must stay `Glint Local Signing` (Wind removes its own).
- WGC uses a WARP (software) D3D device: a GPU device costs 200 to 750 ms per snip. A used capture item
  holds about 64 MB, so drop it and `wgc::prepare` a fresh one. Time it with `--example stages`.
- The overlay repaints only `damage()` (a test compares it with a full repaint). Anything new it draws
  must be in `Shown`, or it stays stale on screen.

## Build, test, release
- Typecheck/lint: `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings`
- Unit: `cargo test --workspace`
- E2E (headless): `cargo build --release && pwsh tools/e2e/run.ps1 -Release`    Run when: crates/glint/**, crates/glint-editor/**, crates/glint-capture/**
- Build / package: `pwsh tools/build.ps1; makensis /DVERSION=<version> installer\glint.nsi`   Artifact: `Glint-Setup-x64-<version>.exe`
- Known failures to tolerate: none
- Version source: `Cargo.toml` `[workspace.package] version`   Release: release.yml on push to main
- Install locally after merge: `dist\Glint-Setup-x64-<version>.exe /S`   Confirm version: `(Get-Item "$env:ProgramFiles\Glint\glint.exe").VersionInfo.ProductVersion`
  Setup needs admin: `Start-Process <setup> /S -Verb RunAs -Wait` (no UAC prompt on the owner's PC).
- Deploy: installer via GitHub Releases
- Signing: installer unsigned; setup signs `glint.exe` on each PC (`installer/local-sign.ps1`)
