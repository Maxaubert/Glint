//! The daemon: a hidden window that owns the tray icon, the hotkeys and the capture flow.

use crate::overlay::{self, Outcome};
use crate::{gfx::wide, log, toast};
use glint_capture::windows_list;
use glint_core::config::{parse_hotkey, Config, MOD_ALT, MOD_CONTROL, MOD_SHIFT, MOD_WIN};
use glint_core::geom::monitor_at;
use glint_core::{clipboard, paths, Image, Monitor, Rect};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_NOREPEAT,
};
use windows::Win32::UI::WindowsAndMessaging::*;

pub const CLASS: PCWSTR = w!("GlintDaemon");
pub const COPYDATA_TAG: usize = 0x474C_4E54; // "GLNT"
const TIMER_CONFIG: usize = 1;

/// Something the daemon can be asked to do (a hotkey or a second `glint.exe` launch).
#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    Region,
    Fullscreen,
    FullscreenAll,
    Repeat,
    Rect(Rect),
    OpenImage,
    PasteToEditor,
    /// Opens the settings window (the Start menu entry while Glint runs).
    Settings,
    Quit,
}

impl Command {
    pub fn parse(s: &str) -> Option<Command> {
        let mut it = s.split_whitespace();
        Some(match it.next()? {
            "region" => Command::Region,
            "fullscreen" => Command::Fullscreen,
            "fullscreen-all" => Command::FullscreenAll,
            "repeat" => Command::Repeat,
            "open" => Command::OpenImage,
            "paste" => Command::PasteToEditor,
            "settings" => Command::Settings,
            "quit" => Command::Quit,
            "rect" => {
                let v: Vec<i32> = it.filter_map(|n| n.parse().ok()).collect();
                if v.len() != 4 || v[2] <= 0 || v[3] <= 0 {
                    return None;
                }
                Command::Rect(Rect::new(v[0], v[1], v[2], v[3]))
            }
            _ => return None,
        })
    }
}

struct App {
    hwnd: HWND,
    config: Config,
    config_mtime: Option<SystemTime>,
    last_rect: Option<Rect>,
    test_dir: Option<PathBuf>,
    captures: u32,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|a| a.try_borrow_mut().ok().and_then(|mut a| a.as_mut().map(f)))
}

fn config() -> Config {
    with(|a| a.config.clone()).unwrap_or_default()
}

pub fn save_dir(c: &Config) -> PathBuf {
    c.save_dir
        .clone()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(paths::default_save_dir)
}

fn mtime(p: &Path) -> Option<SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

/// Runs the daemon until Quit. `first` is an optional command to run at once.
pub fn run(first: Option<Command>) {
    unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: hinst.into(),
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc);
        let Ok(hwnd) = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            CLASS,
            w!("Glint"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinst.into()),
            None,
        ) else {
            log::line("cannot create the daemon window");
            return;
        };
        let cfg_path = paths::config_file();
        if !cfg_path.exists() {
            let _ = Config::default().save(&cfg_path);
        }
        let config = Config::load(&cfg_path).unwrap_or_else(|e| {
            log::line(&format!("config error, using defaults: {e}"));
            Config::default()
        });
        let test_dir = std::env::var_os("GLINT_TEST_DIR").map(PathBuf::from);
        APP.with(|a| {
            *a.borrow_mut() = Some(App {
                hwnd,
                config,
                config_mtime: mtime(&cfg_path),
                last_rect: None,
                test_dir,
                captures: 0,
            })
        });
        register_hotkeys(true);
        SetTimer(Some(hwnd), TIMER_CONFIG, 2000, None);
        log::line(&format!("Glint {} started", env!("CARGO_PKG_VERSION")));
        if let Some(c) = first {
            run_command(c);
        }
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        toast::close_all();
    }
}

// ---------------------------------------------------------------- notices

/// A notice for the user (errors mostly). There is no tray icon (owner, 2026-11-12), so it is a
/// message box on its own thread, which never blocks the hotkeys.
pub fn notify(title: &str, text: &str) {
    log::line(&format!("{title}: {text}"));
    if test_dir_set() {
        return;
    }
    let (t, b) = (wide(title), wide(text));
    std::thread::spawn(move || unsafe {
        MessageBoxW(
            None,
            PCWSTR(b.as_ptr()),
            PCWSTR(t.as_ptr()),
            MB_OK | MB_ICONWARNING | MB_SETFOREGROUND | MB_TOPMOST,
        );
    });
}

// ---------------------------------------------------------------- hotkeys

const HOTKEY_IDS: [i32; 5] = [1, 2, 3, 4, 5];

fn register_hotkeys(report: bool) {
    let Some((hwnd, c)) = with(|a| (a.hwnd, a.config.clone())) else {
        return;
    };
    unsafe {
        for id in HOTKEY_IDS {
            let _ = UnregisterHotKey(Some(hwnd), id);
        }
    }
    let mut list = vec![
        (1, c.hotkeys.region.clone()),
        (3, c.hotkeys.fullscreen.clone()),
        (4, c.hotkeys.repeat.clone()),
    ];
    if c.print_screen {
        list.push((5, "PrintScreen".into()));
    }
    let mut failed = Vec::new();
    let mut hooked = Vec::new();
    for (id, text) in list {
        if text.trim().is_empty() {
            continue; // turned off in the config
        }
        match parse_hotkey(&text) {
            // Windows keeps most Win+ combinations (Win+Shift+S is the Snipping Tool), so those
            // go through the keyboard hook, which also takes them in any press order. The hook
            // hears nothing while an app that runs as administrator has the focus, so they are
            // registered too: that works there when Windows has released the combination
            // (`DisabledHotkeys`). Elsewhere the hook takes the key first, so it fires once.
            Ok(hk) if hk.mods & MOD_WIN != 0 => {
                hooked.push((id, hk.mods, hk.vk));
                register(hwnd, id, hk.mods, hk.vk);
            }
            Ok(hk) => {
                if !register(hwnd, id, hk.mods, hk.vk) {
                    failed.push(format!("{text} (in use by another app)"));
                }
            }
            Err(e) => failed.push(e),
        }
    }
    if let Err(e) = crate::hook::set(hwnd, &hooked) {
        failed.push(e);
    }
    if !failed.is_empty() && report {
        notify("Glint: some hotkeys do not work", &failed.join(", "));
    }
}

/// `RegisterHotKey` for a parsed hotkey. False when another program (or Windows) has it.
fn register(hwnd: HWND, id: i32, hotkey_mods: u32, vk: u32) -> bool {
    let mut mods = MOD_NOREPEAT.0;
    for (bit, m) in [
        (MOD_ALT, 0x1),
        (MOD_CONTROL, 0x2),
        (MOD_SHIFT, 0x4),
        (MOD_WIN, 0x8),
    ] {
        if hotkey_mods & bit != 0 {
            mods |= m;
        }
    }
    unsafe { RegisterHotKey(Some(hwnd), id, HOT_KEY_MODIFIERS(mods), vk) }.is_ok()
}

fn hotkey_command(id: i32) -> Option<Command> {
    Some(match id {
        1 | 5 => Command::Region,
        3 => Command::Fullscreen,
        4 => Command::Repeat,
        _ => return None,
    })
}

fn check_config_changed() {
    let path = paths::config_file();
    let now = mtime(&path);
    let changed = with(|a| a.config_mtime != now).unwrap_or(false);
    if !changed {
        return;
    }
    with(|a| a.config_mtime = now);
    match Config::load(&path) {
        Ok(c) => {
            with(|a| a.config = c);
            register_hotkeys(true);
            log::line("settings reloaded");
        }
        Err(e) => notify("Glint: settings file has an error", &e),
    }
}

// ---------------------------------------------------------------- capture flow

fn cursor() -> (i32, i32) {
    let mut p = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut p);
    }
    (p.x, p.y)
}

pub fn run_command(cmd: Command) {
    log::line(&format!("command {cmd:?}"));
    match cmd {
        Command::Quit => {
            unsafe { PostQuitMessage(0) };
            return;
        }
        Command::OpenImage => {
            spawn_editor(&["--open".into()]);
            return;
        }
        Command::Settings => {
            spawn_editor(&["--settings".into()]);
            return;
        }
        Command::PasteToEditor => {
            let c = config();
            spawn_editor(&[
                "--paste".into(),
                "--save-dir".into(),
                save_dir(&c).display().to_string(),
            ]);
            return;
        }
        _ => {}
    }
    if overlay::is_open() {
        // The hotkey a second time closes the overlay.
        if cmd == Command::Region {
            overlay::cancel();
        }
        return;
    }
    let c = config();
    let app_name = windows_list::foreground_app();
    let t = std::time::Instant::now();
    let frame = if std::env::var_os("GLINT_TEST_SYNTHETIC").is_some() {
        Ok(glint_capture::synthetic_desktop())
    } else {
        // While Wind magnifies, GDI and DXGI see the zoomed screen. Windows.Graphics.Capture sees
        // the real desktop (like the Snipping Tool), and supports FP16 scRGB for HDR monitors with
        // no visible blink. If WGC fails, fall back to normal capture + Wind's capture blink.
        if crate::wind::running() {
            let tw = std::time::Instant::now();
            match glint_capture::capture_desktop_wgc(c.hdr_color_correction) {
                Ok(frame) => {
                    log::line(&format!(
                        "captured under Wind with graphics capture in {} ms",
                        tw.elapsed().as_millis()
                    ));
                    Ok(frame)
                }
                Err(e) => {
                    log::line(&format!("graphics capture failed: {e}"));
                    let mut f = glint_capture::capture_desktop(c.hdr_color_correction);
                    if let Ok(frame) = f.as_mut() {
                        let (ox, oy) = frame.origin;
                        let (mw, mh) = frame.monitors.iter().fold((1, 1), |(w, h), m| {
                            (w.max(m.rect.w as u32), h.max(m.rect.h as u32))
                        });
                        if let Some(wf) = crate::wind::grab(mw, mh) {
                            frame.image.blit(&wf.image, wf.x - ox, wf.y - oy);
                            log::line("captured under Wind zoom with a capture blink");
                        }
                    }
                    f
                }
            }
        } else {
            glint_capture::capture_desktop(c.hdr_color_correction)
        }
    };
    let frame = match frame {
        Ok(f) => f,
        Err(e) => {
            notify("Glint could not capture the screen", &e);
            return;
        }
    };
    for n in &frame.notes {
        log::line(n);
    }
    if !frame.wgc.is_empty() {
        // Ready for the next snip: this takes 60 to 80 ms per monitor.
        let rects = frame.wgc.clone();
        std::thread::spawn(move || glint_capture::wgc::prepare(&rects));
    }
    log::line(&format!(
        "captured {:?} in {} ms",
        frame.image,
        t.elapsed().as_millis()
    ));
    let (cx, cy) = cursor();
    let mon_at = |f: &glint_capture::Frame, x: i32, y: i32| monitor_at(&f.monitors, x, y).cloned();
    let direct = match &cmd {
        Command::Fullscreen => mon_at(&frame, cx, cy).map(|m| (m.rect, m)),
        Command::FullscreenAll => {
            let vb = frame.bounds();
            mon_at(&frame, cx, cy).map(|m| (vb, m))
        }
        Command::Repeat => match with(|a| a.last_rect).flatten() {
            Some(r) => mon_at(&frame, r.center().0, r.center().1).map(|m| (r, m)),
            None => None,
        },
        Command::Rect(r) => mon_at(&frame, r.center().0, r.center().1).map(|m| (*r, m)),
        _ => None,
    };
    if let Some((rect, monitor)) = direct {
        let image = frame.crop_virtual(&rect.clamp_to(&frame.bounds()));
        drop(frame);
        finish(image, rect, monitor, app_name);
        return;
    }
    // Start menu or Search open: the frozen picture already has it (so it can be snipped); close
    // it now, or Windows keeps it, and the taskbar, above the overlay and keeps the keyboard.
    close_shell_flyout();
    let res = overlay::show(
        frame,
        with(|a| a.last_rect).flatten(),
        c.capture_on_release,
        &c.hotkeys.region,
        move |outcome| {
            crate::hook::guard_escape(HWND::default(), false);
            match outcome {
                Outcome::Capture {
                    image,
                    rect,
                    monitor,
                } => finish(image, rect, monitor, app_name),
                Outcome::Cancel => log::line("cancelled"),
            }
        },
    );
    // Esc cancels the overlay even when Windows keeps the keyboard elsewhere. Not in tests: the
    // hook would see the owner's real keyboard.
    if res.is_ok() && !test_dir_set() {
        if let Some(h) = with(|a| a.hwnd) {
            crate::hook::guard_escape(h, true);
        }
    }
    match res {
        Ok(()) => {
            SHOWN_AT.set(unsafe { GetTickCount() });
            log::line(&format!("overlay shown in {} ms", t.elapsed().as_millis()));
        }
        Err(e) => notify("Glint", &e),
    }
}

/// After a capture: clipboard (on a worker thread), test copy, and the preview card.
fn finish(image: Image, rect: Rect, monitor: Monitor, app: Option<String>) {
    let image = Arc::new(image);
    let Some((hwnd, test_dir, n)) = with(|a| {
        a.last_rect = Some(rect);
        a.captures += 1;
        (a.hwnd, a.test_dir.clone(), a.captures)
    }) else {
        return;
    };
    let img = image.clone();
    let owner = hwnd.0 as isize;
    std::thread::spawn(move || {
        let t = std::time::Instant::now();
        let owner = HWND(owner as *mut _);
        // Tests run with GLINT_TEST_DIR and must not overwrite the user's clipboard.
        if test_dir.is_none() || std::env::var_os("GLINT_TEST_CLIPBOARD").is_some() {
            match clipboard::set_image(&img, Some(owner)) {
                Ok(()) => log::line(&format!(
                    "copied {:?} in {} ms",
                    img,
                    t.elapsed().as_millis()
                )),
                Err(e) => log::line(&format!("clipboard failed: {e}")),
            }
        }
        if let Some(dir) = test_dir {
            let _ = std::fs::create_dir_all(&dir);
            let _ = std::fs::write(
                dir.join(format!("capture-{n}.png")),
                glint_core::encode::encode_png_fast(&img),
            );
        }
    });
    let c = config();
    // Feedback first, so it lines up with the moment of the snip. Tests stay silent.
    if c.capture_sound && !test_dir_set() {
        crate::feedback::play_sound();
    }
    // The frame flash is always on (owner, 2026-11-12).
    crate::feedback::flash(&rect, monitor.dpi);
    toast::show(
        image,
        monitor,
        toast::Opts {
            seconds: c.preview_seconds,
            save_dir: save_dir(&c),
            app,
        },
    );
}

fn test_dir_set() -> bool {
    std::env::var_os("GLINT_TEST_DIR").is_some()
}

fn spawn_editor(args: &[String]) {
    let exe = paths::sibling_exe("glint-editor.exe");
    if let Err(e) = std::process::Command::new(&exe).args(args).spawn() {
        notify(
            "Glint could not open the editor",
            &format!("{}: {e}", exe.display()),
        );
    }
}

/// Opens the editor on a file. `temp`: the editor deletes the file when it closes.
pub fn open_editor(path: &Path, name: &str, save_dir: &Path, temp: bool) {
    let mut args = vec![
        "--file".to_string(),
        path.display().to_string(),
        "--name".into(),
        name.into(),
        "--save-dir".into(),
        save_dir.display().to_string(),
    ];
    if temp {
        args.push("--temp".into());
    }
    spawn_editor(&args);
}

// ---------------------------------------------------------------- window procedure

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_HOTKEY => {
            if wp.0 as i32 == crate::hook::ESC_ID {
                overlay::cancel();
                return LRESULT(0);
            }
            let pressed = GetMessageTime() as u32;
            // Pressed again while a slow capture ran: it was not meant to close the overlay
            // that was not there yet.
            if overlay::is_open() && pressed_before(pressed, SHOWN_AT.get()) {
                log::line("hotkey pressed again before the overlay showed, ignored");
                return LRESULT(0);
            }
            // How long the key press waited for this thread: a slow snip that is not the capture.
            let waited = GetTickCount().wrapping_sub(pressed);
            if waited > 50 {
                log::line(&format!("hotkey waited {waited} ms"));
            }
            if let Some(c) = hotkey_command(wp.0 as i32) {
                run_command(c);
            }
            LRESULT(0)
        }
        WM_COPYDATA => {
            let cds = &*(lp.0 as *const COPYDATASTRUCT);
            if cds.dwData == COPYDATA_TAG && !cds.lpData.is_null() {
                let bytes =
                    std::slice::from_raw_parts(cds.lpData as *const u8, cds.cbData as usize);
                let text = String::from_utf8_lossy(bytes).to_string();
                // Run after this message returns, so the sender is not blocked by the overlay.
                if let Some(c) = Command::parse(&text) {
                    PENDING.with(|p| p.borrow_mut().push(c));
                    let _ = PostMessageW(Some(hwnd), WM_APP + 2, WPARAM(0), LPARAM(0));
                }
                return LRESULT(1);
            }
            LRESULT(0)
        }
        m if m == WM_APP + 2 => {
            let cmds: Vec<Command> = PENDING.with(|p| p.borrow_mut().drain(..).collect());
            for c in cmds {
                run_command(c);
            }
            LRESULT(0)
        }
        WM_TIMER if wp.0 == TIMER_CONFIG => {
            check_config_changed();
            // Every 30 s (the timer runs every 2 s): heal a keyboard hook Windows may have dropped.
            TICKS.with(|t| {
                let n = t.get() + 1;
                t.set(n);
                if n % 15 == 0 {
                    crate::hook::refresh();
                }
            });
            LRESULT(0)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

thread_local! {
    static TICKS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    static PENDING: RefCell<Vec<Command>> = const { RefCell::new(Vec::new()) };
    /// Tick count when the overlay last came up.
    static SHOWN_AT: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Tick counts wrap around after 49 days.
fn pressed_before(pressed: u32, shown: u32) -> bool {
    (shown.wrapping_sub(pressed) as i32) > 0
}

/// Closes the Start menu, Search or another shell flyout if it has the foreground (Esc, like a
/// person would), so the snip overlay can come to the front.
fn close_shell_flyout() {
    let Some(app) = glint_capture::windows_list::foreground_app() else {
        return;
    };
    let app = app.to_ascii_lowercase();
    let shell = [
        "startmenuexperiencehost",
        "searchhost",
        "searchapp",
        "shellexperiencehost",
    ];
    if !shell.iter().any(|s| app.contains(s)) {
        return;
    }
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP,
        VK_ESCAPE,
    };
    let key = |flags| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VK_ESCAPE,
                dwFlags: flags,
                ..Default::default()
            },
        },
    };
    let inputs = [key(KEYBD_EVENT_FLAGS(0)), key(KEYEVENTF_KEYUP)];
    unsafe {
        SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
    // Give the shell a moment to start hiding it.
    std::thread::sleep(std::time::Duration::from_millis(60));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_press_during_the_capture_is_old() {
        assert!(pressed_before(100, 400));
        assert!(!pressed_before(500, 400));
        assert!(pressed_before(u32::MAX - 5, 10));
    }

    #[test]
    fn parses_commands() {
        assert_eq!(Command::parse("region"), Some(Command::Region));
        assert_eq!(
            Command::parse("rect 10 -20 30 40"),
            Some(Command::Rect(Rect::new(10, -20, 30, 40)))
        );
        assert_eq!(Command::parse("rect 1 2 0 4"), None);
        assert_eq!(Command::parse("bogus"), None);
    }
}
