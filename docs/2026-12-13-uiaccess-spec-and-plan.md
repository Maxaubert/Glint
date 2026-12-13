# Glint over admin apps (UIAccess): spec and plan

Status: **withdrawn in 0.4.1** (2026-12-13). The UIAccess overlay covered Wind's drawn cursor while zoomed
(confirmed by an A/B test). UIAccess was not needed: a `RegisterHotKey` registration of Win+Shift+S reaches a
normal process while Task Manager has the focus (measured with a probe), once Windows has released the
combination with `DisabledHotkeys`. Below is the 0.4.0 design, kept for the record.

Measured on the installed build: daemon uiAccess=1, High integrity; a child from it has uiAccess=0,
Medium integrity; `explorer.exe` with a shortcut passes `--background`; idle 2.7 MB private (87 MB after
real HDR snips, the capture buffers noted in the 2026-12-11 performance research).

## Problem
Win+Shift+S over Task Manager opens the Windows Snipping Tool, not Glint.
Task Manager runs elevated. `glint.exe` does not (checked: elevated=0, uiAccess=0). Windows does not
send an elevated window's key presses to a normal process's keyboard hook (`hook.rs`).

## Spec
- Glint starts from its hotkey over elevated apps, and the overlay is above Task Manager
  (also with "Always on top").
- Only `glint.exe` gets UIAccess. The editor, and anything Glint opens, stays a normal process.
- Drag from the preview card, clipboard, Start with Windows, Settings and Quit work as before.
- Snips still work while Wind is zoomed.
- Idle RAM stays under 10 MB.
- If signing fails, setup keeps a working normal build and says so.

## Design (same method as Wind, issue #261)
- Two builds of `glint.exe`: plain (dev, e2e, fallback) and `glint-ua.exe` (manifest `uiAccess=true`).
- Setup needs admin and installs to `C:\Program Files\Glint`.
- On each PC, setup makes a code-signing certificate `CN=Glint Local Signing`, trusts it
  (LocalMachine Root and TrustedPublisher), signs the UIAccess build and deletes the private key.
  Uninstall removes the trust.
- The subject name must differ from Wind's: Wind's script removes every `CN=Wind Local Signing`
  certificate, and Wind cannot start without its own.
- The installer download stays unsigned.

Rejected: run Glint as admin (the editor becomes admin too). A small UIAccess helper that only holds
the hook (the overlay would likely stay under an always-on-top Task Manager; not tested). The helper
is the fallback if the spike fails.

## Plan
Branch `feat/uiaccess`, one PR.

1. **Spike first** (signed throwaway build in Program Files, removed with its certificate after).
   a. Hotkey and overlay over Task Manager.
   b. The daemon's integrity level (likely High on an admin account).
   c. Drag from the preview card into Explorer and a browser.
   d. A `ShellExecute` child has a normal token (Wind verified this for `WindTray.exe`,
      `tray_host.cpp:18`).
   e. A snip while Wind is zoomed: overlay, flash, preview card, selection position, capture blink.
   f. Whether `explorer.exe` can pass `--background`; if not, start it through a shortcut.
   If (c) or (e) fails and cannot be fixed, stop and report.
2. **Build:** `crates/glint/build.rs` embeds the UIAccess manifest when `GLINT_UIACCESS=1`
   (with `rerun-if-env-changed`). Build it, copy to `glint-ua.exe`, then build the plain one. Delete
   any old `glint-ua.exe` first.
3. **Child processes:** `spawn_editor` (`app.rs`) and the `explorer.exe` call (`toast.rs`) use
   `ShellExecute`, so they do not get UIAccess.
4. **Launching glint.exe:** `CreateProcess` refuses a UIAccess exe. Change Quit in `settings.rs`, and
   `nsExec::Exec ... quit` in `glint.nsi`. Commands such as `glint.exe region` work only when the
   launch goes through the shell; document this.
5. **Installer** (`glint.nsi` + `installer/local-sign.ps1`):
   - admin, Program Files, stage and sign, fall back to the plain build;
   - remove the old per-user install (folder, uninstall key, shortcut), keep settings and screenshots;
   - keep the user's Start with Windows choice;
   - start Glint without admin rights (never `Exec` from setup).
6. **CI:** `release.yml` builds both variants and packs both.
7. **Docs:** README, CLAUDE.md (build steps, install path, version check, signing). Bump to 0.4.0.
8. **Verify:** fmt, clippy, unit, e2e (plain build). Install the branch on this PC. Check the version,
   `uiAccess=1` on the running process, idle RAM, and every line under Spec. Then ask before merge.

## Needs your yes
- A certificate added to this PC's trusted roots (spike and every install). This PC shows no UAC
  prompt, so the elevated signing script and installer run silently.
- Adapting Wind's `local-sign.ps1` (your proprietary code) into Glint, which is MIT and public.
- Task Manager, Wind zoom and Glint windows on your screen for steps 1 and 8 (asked again first).

## Not covered
- Other Windows users on the same PC (only the user who runs setup is migrated).
