//! Hotkeys that Windows keeps for itself (such as Win+Shift+S for the Snipping Tool) cannot be
//! claimed with RegisterHotKey. A low-level keyboard hook sees them first: Glint takes the key
//! press, tells its own window, and stops Windows from acting on it.
//!
//! The hook is installed only when such a hotkey is configured, and the callback does little more
//! than compare key codes, so it adds as little as possible to the system's input path.
//! `chord.rs` decides which events make a hotkey, in any press order.
//!
//! It lives on its own thread. Windows calls a low-level hook on the thread that installed it, for
//! every key on the system: on the daemon thread each capture held up all typing, and a capture
//! past LowLevelHooksTimeout made Windows drop the hook without a word.

use crate::chord::{Chord, Entry, HOLD_MS};
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, SyncSender};
use std::sync::{Mutex, OnceLock};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

static ENTRIES: Mutex<Vec<Entry>> = Mutex::new(Vec::new());
static TARGET: AtomicIsize = AtomicIsize::new(0);
static HOOK: AtomicIsize = AtomicIsize::new(0);
static CHORD: Mutex<Chord> = Mutex::new(Chord::new());
/// The timer that ends the wait for a missing modifier.
static HOLD_TIMER: AtomicUsize = AtomicUsize::new(0);
/// True while the snip overlay is open: Esc anywhere cancels it (see `guard_escape`).
static ESC_GUARD: AtomicBool = AtomicBool::new(false);

/// The WM_HOTKEY id the hook posts for Esc while the overlay is open.
pub const ESC_ID: i32 = 0x7E5C;

/// Hotkey modifiers currently held, as RegisterHotKey bits (Alt 1, Ctrl 2, Shift 4, Win 8).
fn held() -> u32 {
    let down = |vk: VIRTUAL_KEY| unsafe { GetAsyncKeyState(vk.0 as i32) } < 0;
    let mut m = 0;
    if down(VK_MENU) {
        m |= 1;
    }
    if down(VK_CONTROL) {
        m |= 2;
    }
    if down(VK_SHIFT) {
        m |= 4;
    }
    if down(VK_LWIN) || down(VK_RWIN) {
        m |= 8;
    }
    m
}

/// Sends (key, down) events. They are marked injected, so the hook lets them through.
fn send(keys: &[(u32, bool)]) {
    let inputs: Vec<INPUT> = keys
        .iter()
        .map(|&(vk, down)| {
            let mut flags = KEYBD_EVENT_FLAGS(0);
            if !down {
                flags |= KEYEVENTF_KEYUP;
            }
            // Right Ctrl, right Alt, Win, the arrows: without the flag they count as their
            // left-hand or number-pad twins, and then stick.
            let scan = unsafe { MapVirtualKeyW(vk, MAPVK_VK_TO_VSC_EX) };
            if scan >> 8 == 0xE0 || vk == VK_LWIN.0 as u32 || vk == VK_RWIN.0 as u32 {
                flags |= KEYEVENTF_EXTENDEDKEY;
            }
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VIRTUAL_KEY(vk as u16),
                        wScan: (scan & 0xFF) as u16,
                        dwFlags: flags,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            }
        })
        .collect();
    unsafe {
        SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

/// Presses and releases an unassigned key, so releasing Win afterwards does not open Start.
fn mask_win_key() {
    send(&[(0xE8, true), (0xE8, false)]);
}

fn start_hold_timer() {
    unsafe {
        let old = HOLD_TIMER.swap(SetTimer(None, 0, HOLD_MS, None), Ordering::Relaxed);
        if old != 0 {
            let _ = KillTimer(None, old);
        }
    }
}

/// Hook thread only: no modifier came, so the held-back key goes on its way.
fn end_hold() {
    let timer = HOLD_TIMER.swap(0, Ordering::Relaxed);
    if timer != 0 {
        unsafe {
            let _ = KillTimer(None, timer);
        }
    }
    let key = CHORD.lock().ok().and_then(|mut c| c.expire());
    if let Some(vk) = key {
        send(&[(vk, true)]);
    }
}

unsafe extern "system" fn proc(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let kb = &*(lp.0 as *const KBDLLHOOKSTRUCT);
        let injected = kb.flags.0 & LLKHF_INJECTED.0 != 0;
        if !injected {
            let down = wp.0 as u32 == WM_KEYDOWN || wp.0 as u32 == WM_SYSKEYDOWN;
            let win = kb.vkCode == VK_LWIN.0 as u32 || kb.vkCode == VK_RWIN.0 as u32;
            // While the overlay is open the Win key must not open Start: a masking key while Win
            // is down makes Windows skip the Start menu on release (Win+ combos still work).
            if ESC_GUARD.load(Ordering::Relaxed) && down && win {
                mask_win_key();
            }
            if ESC_GUARD.load(Ordering::Relaxed) && kb.vkCode == VK_ESCAPE.0 as u32 {
                if down {
                    let hwnd = HWND(TARGET.load(Ordering::Relaxed) as *mut _);
                    let _ = PostMessageW(Some(hwnd), WM_HOTKEY, WPARAM(ESC_ID as usize), LPARAM(0));
                }
                return LRESULT(1);
            }
            let mods = held();
            let verdict = match (ENTRIES.lock(), CHORD.lock()) {
                (Ok(entries), Ok(mut chord)) => chord.key(&entries, kb.vkCode, down, mods, kb.time),
                _ => Default::default(),
            };
            if verdict.wait {
                start_hold_timer();
            }
            send(&verdict.send);
            if let Some(id) = verdict.fire {
                let hwnd = HWND(TARGET.load(Ordering::Relaxed) as *mut _);
                let _ = PostMessageW(Some(hwnd), WM_HOTKEY, WPARAM(id as usize), LPARAM(0));
                if win {
                    // Win completed the hotkey: mask once Windows has seen it go down.
                    post(MSG_MASK, 0);
                } else if mods & 8 != 0 {
                    mask_win_key();
                }
            }
            if verdict.swallow {
                return LRESULT(1);
            }
        }
    }
    CallNextHookEx(None, code, wp, lp)
}

/// Asks the hook thread to install or remove the hook as wanted. wParam: an optional reply box.
const MSG_SYNC: u32 = WM_APP;
/// Asks the hook thread to install the hook anew.
const MSG_REFRESH: u32 = WM_APP + 1;
/// Asks the hook thread to mask the Win key.
const MSG_MASK: u32 = WM_APP + 2;

type Reply = SyncSender<Result<(), String>>;

/// The hook thread's id; the thread starts the first time it is needed.
fn hook_thread() -> u32 {
    static THREAD: OnceLock<u32> = OnceLock::new();
    *THREAD.get_or_init(|| {
        let (tx, rx) = channel();
        // A small stack: the thread only waits and compares key codes.
        let spawned = std::thread::Builder::new()
            .name("glint-hook".into())
            .stack_size(64 * 1024)
            .spawn(move || unsafe {
                let mut msg = MSG::default();
                // Makes the message queue before anyone posts to it.
                let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
                let _ = tx.send(GetCurrentThreadId());
                while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                    match msg.message {
                        MSG_SYNC => {
                            let result = sync();
                            if msg.wParam.0 != 0 {
                                let reply = Box::from_raw(msg.wParam.0 as *mut Reply);
                                let _ = reply.send(result);
                            }
                        }
                        MSG_REFRESH => reinstall(),
                        MSG_MASK => mask_win_key(),
                        WM_TIMER => end_hold(),
                        _ => {
                            DispatchMessageW(&msg);
                        }
                    }
                }
            });
        spawned.ok().and_then(|_| rx.recv().ok()).unwrap_or(0)
    })
}

fn post(msg: u32, wp: usize) -> bool {
    unsafe { PostThreadMessageW(hook_thread(), msg, WPARAM(wp), LPARAM(0)) }.is_ok()
}

fn install() -> Result<HHOOK, String> {
    let hinst = unsafe { GetModuleHandleW(None) }.map_err(|e| e.to_string())?;
    unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(proc), Some(hinst.into()), 0) }
        .map_err(|e| format!("keyboard hook: {e}"))
}

fn remove(h: isize) {
    if h != 0 {
        unsafe {
            let _ = UnhookWindowsHookEx(HHOOK(h as *mut _));
        }
    }
}

/// Hook thread only: installed when a hotkey needs it or the overlay wants Esc.
fn sync() -> Result<(), String> {
    let wanted =
        ESC_GUARD.load(Ordering::Relaxed) || ENTRIES.lock().map(|e| !e.is_empty()).unwrap_or(true);
    if !wanted {
        remove(HOOK.swap(0, Ordering::Relaxed));
    } else if HOOK.load(Ordering::Relaxed) == 0 {
        HOOK.store(install()?.0 as isize, Ordering::Relaxed);
    }
    Ok(())
}

/// Hook thread only: the new hook first, so no key slips between the two.
fn reinstall() {
    if HOOK.load(Ordering::Relaxed) == 0 {
        return;
    }
    if let Ok(h) = install() {
        remove(HOOK.swap(h.0 as isize, Ordering::Relaxed));
    }
}

/// Sets the hotkeys the hook handles (`(id, mods, vk)`); installs or removes the hook as needed.
pub fn set(target: HWND, list: &[(i32, u32, u32)]) -> Result<(), String> {
    TARGET.store(target.0 as isize, Ordering::Relaxed);
    if let Ok(mut e) = ENTRIES.lock() {
        *e = list
            .iter()
            .map(|&(id, mods, vk)| Entry { id, mods, vk })
            .collect();
    }
    let (tx, rx) = std::sync::mpsc::sync_channel::<Result<(), String>>(1);
    let reply = Box::into_raw(Box::new(tx));
    if !post(MSG_SYNC, reply as usize) {
        drop(unsafe { Box::from_raw(reply) });
        return Err("keyboard hook thread did not start".into());
    }
    rx.recv_timeout(std::time::Duration::from_secs(2))
        .unwrap_or_else(|_| Err("keyboard hook thread did not answer".into()))
}

/// While the snip overlay is open, Esc cancels it even when the overlay does not have the keyboard
/// (with the Start menu open, Windows keeps the focus elsewhere and the overlay could not be left).
/// Installs the hook for that time if no Win+ hotkey needs it.
pub fn guard_escape(target: HWND, on: bool) {
    ESC_GUARD.store(on, Ordering::Relaxed);
    if on && TARGET.load(Ordering::Relaxed) == 0 {
        TARGET.store(target.0 as isize, Ordering::Relaxed);
    }
    post(MSG_SYNC, 0);
}

/// Re-installs the hook if one is wanted. Windows silently drops a low-level hook whose callback
/// is ever slower than LowLevelHooksTimeout (for example while a game is loading), with no error and
/// no notice, so the daemon calls this every 30 seconds to heal it (Wind issue #156 is the same bug).
pub fn refresh() {
    if HOOK.load(Ordering::Relaxed) != 0 {
        post(MSG_REFRESH, 0);
    }
}
