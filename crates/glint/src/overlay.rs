//! The capture overlay: one topmost window over the whole virtual desktop showing the frozen frame.
//!
//! Drag a box and let go to capture. With capture_on_release off, adjust it with the handles or
//! the arrow keys first, then Enter.
//! Right-click captures the whole monitor under the cursor; middle-click repeats the last region.

use crate::gfx::{self, px, rgb, Dib, Font};
use glint_capture::Frame;
use glint_core::geom::{drag_handle, hit_handle, monitor_at, virtual_bounds};
use glint_core::{Handle, Image, Monitor, Rect};
use std::cell::RefCell;
use std::time::{Duration, Instant};
use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_TRANSITIONS_FORCEDISABLED};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

const ACCENT: windows::Win32::Foundation::COLORREF = rgb(139, 92, 246);
const DIM: f32 = 0.55;

/// What the overlay ended with.
pub enum Outcome {
    Capture {
        image: Image,
        rect: Rect,
        monitor: Monitor,
    },
    Cancel,
}

#[derive(Clone, Copy)]
enum Drag {
    None,
    New {
        ax: i32,
        ay: i32,
    },
    Handle {
        h: Handle,
        sx: i32,
        sy: i32,
        orig: Rect,
    },
}

struct Overlay {
    hwnd: HWND,
    frame: Frame,
    bright: Dib,
    dim: Dib,
    back: Dib,
    vb: Rect,
    /// The previous capture, for middle-click.
    last: Option<Rect>,
    sel: Option<Rect>,
    drag: Drag,
    moved: bool,
    cur: (i32, i32),
    capture_on_release: bool,
    /// The snip hotkey as key names ("Win", "Shift", "S"): pressing it again cancels, so the hint
    /// shows it next to Esc, drawn from the user's own setting.
    close_keys: Vec<String>,
    /// Ticks left of re-asserting top-most and the keyboard (see WM_TIMER).
    assert_ticks: u32,
    /// The window that had the keyboard before the overlay: it gets it back on close. Otherwise
    /// Windows activates the next window in z-order, often another app (owner report, 2026-11-13).
    prev: Option<HWND>,
    done: Option<Outcome>,
    /// What is on screen now, to repaint only what changes (see `damage`).
    shown: Shown,
    /// Paints during drags: count, total and slowest (for the log).
    drag_paints: (u32, Duration, Duration),
}

/// The parts of the picture that can change, in window coordinates.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Shown {
    sel: Option<Rect>,
    handles: bool,
    /// The size label.
    label: Option<Rect>,
    /// The monitor under the cursor: it holds the hint and sets the scale.
    mon: Rect,
    dpi: u32,
}

type DoneFn = Box<dyn FnOnce(Outcome)>;

thread_local! {
    static STATE: RefCell<Option<Overlay>> = const { RefCell::new(None) };
    static ON_DONE: RefCell<Option<DoneFn>> = RefCell::new(None);
}

pub fn is_open() -> bool {
    STATE.with(|s| s.borrow().is_some())
}

/// Closes the overlay without capturing (the hotkey pressed a second time).
pub fn cancel() {
    STATE.with(|s| {
        if let Ok(mut s) = s.try_borrow_mut() {
            if let Some(o) = s.as_mut() {
                o.finish(None);
            }
        }
    });
    close_if_done();
}

fn register() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| unsafe {
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_DBLCLKS,
            lpfnWndProc: Some(wndproc),
            hInstance: GetModuleHandleW(None).unwrap_or_default().into(),
            lpszClassName: w!("GlintOverlay"),
            hCursor: LoadCursorW(None, IDC_CROSS).unwrap_or_default(),
            ..Default::default()
        };
        RegisterClassExW(&wc);
    });
}

/// Shows the overlay over `frame`. `done` runs once, after the overlay window is gone.
pub fn show(
    frame: Frame,
    last: Option<Rect>,
    capture_on_release: bool,
    close_hotkey: &str,
    done: impl FnOnce(Outcome) + 'static,
) -> Result<(), String> {
    if is_open() {
        return Err("overlay already open".into());
    }
    register();
    let prev = previous_foreground();
    let vb = virtual_bounds(&frame.monitors);
    let bright = Dib::from_image(&frame.image, 1.0).ok_or("out of memory (bright)")?;
    let dim = Dib::from_image(&frame.image, DIM).ok_or("out of memory (dim)")?;
    let back = Dib::new(vb.w, vb.h).ok_or("out of memory (back)")?;
    let mut p = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut p);
    }
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            w!("GlintOverlay"),
            w!("Glint"),
            WS_POPUP,
            vb.x,
            vb.y,
            vb.w,
            vb.h,
            None,
            None,
            Some(GetModuleHandleW(None).unwrap_or_default().into()),
            None,
        )
    }
    .map_err(|e| format!("CreateWindowEx: {e}"))?;
    let on: i32 = 1;
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_TRANSITIONS_FORCEDISABLED,
            &on as *const _ as _,
            4,
        );
    }
    STATE.with(|s| {
        let mut o = Overlay {
            hwnd,
            frame,
            bright,
            dim,
            back,
            vb,
            last,
            sel: None,
            drag: Drag::None,
            moved: false,
            cur: (p.x, p.y),
            capture_on_release,
            close_keys: close_hotkey
                .split('+')
                .map(|k| k.trim().to_string())
                .filter(|k| !k.is_empty())
                .collect(),
            assert_ticks: ASSERT_TICKS,
            prev,
            done: None,
            shown: Shown {
                sel: None,
                handles: false,
                label: None,
                mon: Rect::new(0, 0, 0, 0),
                dpi: 96,
            },
            drag_paints: Default::default(),
        };
        o.shown = o.snapshot();
        *s.borrow_mut() = Some(o);
    });
    ON_DONE.with(|d| *d.borrow_mut() = Some(Box::new(done)));
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOW);
        force_foreground(hwnd);
        let _ = UpdateWindow(hwnd);
        // The taskbar and a closing Start menu can end up above a top-most window, and Windows may
        // keep the keyboard elsewhere: for the first second, put the overlay back on top and take
        // the keyboard again whenever it lost either.
        let _ = SetTimer(Some(hwnd), ASSERT_TIMER, 80, None);
    }
    Ok(())
}

impl Overlay {
    fn monitor(&self) -> &Monitor {
        monitor_at(&self.frame.monitors, self.cur.0, self.cur.1).unwrap_or(&self.frame.monitors[0])
    }

    fn dpi(&self) -> u32 {
        self.monitor().dpi
    }

    /// The rectangle that would be captured right now.
    fn target(&self) -> Option<Rect> {
        self.sel.filter(|r| !r.is_empty())
    }

    fn finish(&mut self, rect: Option<Rect>) {
        self.done = Some(match rect.filter(|r| !r.is_empty()) {
            Some(r) => {
                let (cx, cy) = r.center();
                let monitor = monitor_at(&self.frame.monitors, cx, cy)
                    .cloned()
                    .unwrap_or_else(|| self.frame.monitors[0].clone());
                Outcome::Capture {
                    image: self.frame.crop_virtual(&r),
                    rect: r,
                    monitor,
                }
            }
            None => Outcome::Cancel,
        });
    }

    fn to_virtual(&self, lp: LPARAM) -> (i32, i32) {
        let x = (lp.0 & 0xFFFF) as i16 as i32;
        let y = ((lp.0 >> 16) & 0xFFFF) as i16 as i32;
        (x + self.vb.x, y + self.vb.y)
    }

    /// Asks for a repaint of what changed since the last call. A whole-screen repaint on every
    /// mouse move (two 4K copies) made the selection trail the cursor (owner, 2026-12-11).
    fn invalidate(&mut self) {
        let now = self.snapshot();
        for r in damage(&self.shown, &now) {
            unsafe {
                let _ = InvalidateRect(Some(self.hwnd), Some(&gfx::win_rect(&r)), false);
            }
        }
        self.shown = now;
    }

    fn snapshot(&self) -> Shown {
        let dpi = self.dpi();
        let target = self.target();
        Shown {
            sel: target.map(|t| local_rect(t, &self.vb)),
            handles: !matches!(self.drag, Drag::New { .. }),
            label: target.map(|t| self.size_label(&t, dpi).1),
            mon: local_rect(self.monitor().rect, &self.vb),
            dpi,
        }
    }

    fn mouse_down(&mut self, x: i32, y: i32) {
        self.cur = (x, y);
        self.moved = false;
        unsafe { SetCapture(self.hwnd) };
        let tol = px(8, self.dpi());
        self.drag = match self
            .sel
            .and_then(|s| hit_handle(&s, x, y, tol).map(|h| (h, s)))
        {
            Some((h, orig)) => Drag::Handle {
                h,
                sx: x,
                sy: y,
                orig,
            },
            None => {
                self.sel = None;
                Drag::New { ax: x, ay: y }
            }
        };
    }

    fn mouse_move(&mut self, x: i32, y: i32) {
        self.cur = (x, y);
        match self.drag {
            Drag::New { ax, ay } => {
                if (x - ax).abs() > 2 || (y - ay).abs() > 2 {
                    self.moved = true;
                }
                if self.moved {
                    // Include the pixel under the cursor.
                    let (r, b) = (x.max(ax) + 1, y.max(ay) + 1);
                    self.sel = Some(Rect::from_ltrb(x.min(ax), y.min(ay), r, b).clamp_to(&self.vb));
                }
            }
            Drag::Handle { h, sx, sy, orig } => {
                self.moved = true;
                self.sel = Some(drag_handle(&orig, h, x - sx, y - sy, &self.vb));
            }
            Drag::None => {}
        }
        self.invalidate();
    }

    fn mouse_up(&mut self, x: i32, y: i32) {
        self.cur = (x, y);
        let _ = unsafe { ReleaseCapture() };
        let drag = std::mem::replace(&mut self.drag, Drag::None);
        if let Drag::New { .. } = drag {
            if !self.moved {
                // A click without a drag clears the selection.
                self.sel = None;
            } else if self.capture_on_release {
                let t = self.target();
                self.finish(t);
                return;
            }
        }
        self.invalidate();
    }

    fn key(&mut self, vk: u16) {
        let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;
        let ctrl = unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0;
        let step = if ctrl { 10 } else { 1 };
        let (dx, dy) = match VIRTUAL_KEY(vk) {
            VK_LEFT => (-step, 0),
            VK_RIGHT => (step, 0),
            VK_UP => (0, -step),
            VK_DOWN => (0, step),
            _ => (0, 0),
        };
        if dx != 0 || dy != 0 {
            match self.sel {
                Some(s) => {
                    self.sel = Some(if shift {
                        s.resize_by(dx, dy, &self.vb)
                    } else {
                        s.nudge(dx, dy, &self.vb)
                    });
                }
                _ => unsafe {
                    // No selection yet: move the cursor itself, pixel by pixel.
                    let _ = SetCursorPos(self.cur.0 + dx, self.cur.1 + dy);
                },
            }
            self.invalidate();
            return;
        }
        match VIRTUAL_KEY(vk) {
            VK_ESCAPE => self.finish(None),
            VK_RETURN => {
                let t = self.target();
                if t.is_some() {
                    self.finish(t);
                }
            }
            k if k.0 == b'C' as u16 && ctrl => {
                let t = self.target();
                if t.is_some() {
                    self.finish(t);
                }
            }
            k if k.0 == b'A' as u16 && ctrl => self.sel = Some(self.monitor().rect),
            k if k.0 == b'F' as u16 => {
                let r = if shift { self.vb } else { self.monitor().rect };
                self.finish(Some(r));
            }
            _ => {}
        }
        self.invalidate();
    }

    fn cursor_for(&self) -> PCWSTRCursor {
        let h = match self.drag {
            Drag::Handle { h, .. } => Some(h),
            Drag::New { .. } => None,
            Drag::None => self
                .sel
                .and_then(|s| hit_handle(&s, self.cur.0, self.cur.1, px(8, self.dpi()))),
        };
        match h {
            Some(Handle::N | Handle::S) => IDC_SIZENS_,
            Some(Handle::E | Handle::W) => IDC_SIZEWE_,
            Some(Handle::NW | Handle::SE) => IDC_SIZENWSE_,
            Some(Handle::NE | Handle::SW) => IDC_SIZENESW_,
            Some(Handle::Move) => IDC_SIZEALL_,
            None => IDC_CROSS_,
        }
    }

    /// Redraws `update` (the window's update region) and copies it to the window.
    fn paint(&mut self, hdc: HDC, update: HRGN) {
        let t = Instant::now();
        unsafe {
            SelectClipRgn(self.back.dc, Some(update));
        }
        self.draw();
        unsafe {
            SelectClipRgn(self.back.dc, None);
            // `hdc` is already clipped to the update region.
            let _ = BitBlt(
                hdc,
                0,
                0,
                self.vb.w,
                self.vb.h,
                Some(self.back.dc),
                0,
                0,
                SRCCOPY,
            );
        }
        if !matches!(self.drag, Drag::None) {
            let took = t.elapsed();
            let (n, total, worst) = &mut self.drag_paints;
            *n += 1;
            *total += took;
            *worst = (*worst).max(took);
        }
        self.back.dump("overlay-paint");
    }

    /// Draws the whole picture into the back buffer (GDI skips what is clipped away).
    fn draw(&self) {
        let dc = self.back.dc;
        let (vx, vy) = (self.vb.x, self.vb.y);
        let local = |r: &Rect| r.translate(-vx, -vy);
        let dpi = self.dpi();
        unsafe {
            let _ = BitBlt(
                dc,
                0,
                0,
                self.vb.w,
                self.vb.h,
                Some(self.dim.dc),
                0,
                0,
                SRCCOPY,
            );
        }
        let target = self.target();
        if let Some(t) = target {
            let l = local(&t);
            unsafe {
                let _ = BitBlt(
                    dc,
                    l.x,
                    l.y,
                    l.w,
                    l.h,
                    Some(self.bright.dc),
                    l.x,
                    l.y,
                    SRCCOPY,
                );
            }
            gfx::frame(dc, &l, ACCENT, px(2, dpi).max(1));
            if !matches!(self.drag, Drag::New { .. }) {
                self.paint_handles(&l, dpi);
            }
            self.paint_size(&t, dpi);
        }
        // The mouse icons blend straight into the pixels, past the clip, so the hint is only
        // drawn when its whole band was just cleared (`damage` makes sure of that).
        let band = hint_band(local_rect(self.monitor().rect, &self.vb), dpi);
        if unsafe { RectVisible(dc, &gfx::win_rect(&band)) }.as_bool() {
            self.paint_hint(dpi);
        }
    }

    fn paint_handles(&self, l: &Rect, dpi: u32) {
        let s = px(8, dpi);
        let (cx, cy) = l.center();
        for (x, y) in [
            (l.x, l.y),
            (cx, l.y),
            (l.right(), l.y),
            (l.x, cy),
            (l.right(), cy),
            (l.x, l.bottom()),
            (cx, l.bottom()),
            (l.right(), l.bottom()),
        ] {
            let r = Rect::new(x - s / 2, y - s / 2, s, s);
            gfx::fill(self.back.dc, &r, rgb(255, 255, 255));
            gfx::frame(
                self.back.dc,
                &Rect::new(r.x + 1, r.y + 1, r.w - 2, r.h - 2),
                ACCENT,
                1,
            );
        }
    }

    /// The size label of the selection `t` and where it goes (window coordinates).
    fn size_label(&self, t: &Rect, dpi: u32) -> (String, Rect) {
        let font = Font::ui(px(12, dpi));
        let label = format!("{} \u{00D7} {}", t.w, t.h);
        let l = local_rect(*t, &self.vb);
        let mon = local_rect(self.monitor().rect, &self.vb);
        let gap = px(6, dpi);
        let (tw, th) = gfx::text_size(self.back.dc, &font, &label);
        let (w, h) = (tw + 2 * px(8, dpi), th + 2 * px(4, dpi));
        let y = if l.y - gap - h >= mon.y {
            l.y - gap - h
        } else {
            l.y + gap
        };
        (label, Rect::new(l.x, y, w, h).nudge(0, 0, &mon))
    }

    fn paint_size(&self, t: &Rect, dpi: u32) {
        let dc = self.back.dc;
        let (label, r) = self.size_label(t, dpi);
        gfx::round_rect(dc, &r, px(6, dpi), rgb(24, 24, 28), Some(rgb(60, 60, 70)));
        gfx::text(dc, &Font::ui(px(12, dpi)), &label, &r, rgb(240, 240, 245));
    }

    fn paint_hint(&self, dpi: u32) {
        use gfx::MouseButton::{Left, Middle, Right};
        let mon = local_rect(self.monitor().rect, &self.vb);
        // What each input does: icons (a mouse with the button lit, or key caps), then a label.
        // Several icons in one group mean "any of these".
        let keys = |names: &[&str]| Hint::Keys(names.iter().map(|s| s.to_string()).collect());
        let mut items: Vec<(Vec<Hint>, &str)> = Vec::new();
        // `target`, like `Shown`: an empty selection is none.
        let selected = self.target().is_some();
        if selected && !self.capture_on_release {
            items.push((vec![keys(&["Enter"])], "Snip"));
            items.push((vec![Hint::Mouse(Left)], "Adjust with the handles"));
        } else if selected {
            items.push((vec![Hint::Mouse(Left)], "Let go to snip"));
        } else {
            items.push((vec![Hint::Mouse(Left)], "Drag to snip"));
            items.push((vec![Hint::Mouse(Right)], "Full screen"));
            if self.last.is_some() {
                items.push((vec![Hint::Mouse(Middle)], "Last area"));
            }
        }
        let mut cancel = vec![keys(&["Esc"])];
        if !self.close_keys.is_empty() {
            cancel.push(Hint::Keys(self.close_keys.clone()));
        }
        items.push((cancel, "Cancel"));

        let dc = self.back.dc;
        let font = Font::ui(px(12, dpi));
        let small = Font::ui(px(11, dpi));
        let key_font = Font::ui_bold(px(10, dpi));
        let (mw, mh) = gfx::mouse_icon_size(dpi);
        let key_h = px(19, dpi);
        let cap_gap = px(3, dpi);
        let or_w = gfx::text_size(dc, &small, "or").0 + px(10, dpi);
        let cap_w = |k: &str| {
            if k == "Win" {
                key_h + px(4, dpi)
            } else {
                (gfx::text_size(dc, &key_font, k).0 + px(12, dpi)).max(key_h)
            }
        };
        let icon_w = |h: &Hint| match h {
            Hint::Mouse(_) => mw,
            Hint::Keys(ks) => {
                ks.iter().map(|k| cap_w(k)).sum::<i32>() + cap_gap * (ks.len() as i32 - 1)
            }
        };
        let group_w = |g: &[Hint]| g.iter().map(&icon_w).sum::<i32>() + or_w * (g.len() as i32 - 1);
        let (pad, icon_gap, group_gap) = (px(12, dpi), px(7, dpi), px(18, dpi));
        let widths: Vec<(i32, i32)> = items
            .iter()
            .map(|(g, label)| (group_w(g), gfx::text_size(dc, &font, label).0))
            .collect();
        let w = 2 * pad
            + widths.iter().map(|(a, b)| a + icon_gap + b).sum::<i32>()
            + group_gap * (items.len() as i32 - 1);
        let h = px(32, dpi);
        let x = mon.x + (mon.w - w) / 2;
        let y = mon.y + px(16, dpi);
        // Always shown, also with the cursor under it (owner, 2026-11-12).
        let pill = Rect::new(x, y, w, h);
        gfx::round_rect(
            dc,
            &pill,
            px(8, dpi),
            rgb(24, 24, 28),
            Some(rgb(60, 60, 70)),
        );
        let mut at = x + pad;
        let mid = y + h / 2;
        for ((group, label), (_, tw)) in items.iter().zip(&widths) {
            for (n, hint) in group.iter().enumerate() {
                if n > 0 {
                    let r = Rect::new(at, y, or_w, h);
                    gfx::text(dc, &small, "or", &r, rgb(150, 150, 160));
                    at += or_w;
                }
                match hint {
                    Hint::Mouse(b) => gfx::mouse_icon(
                        &self.back,
                        at,
                        mid - mh / 2,
                        dpi,
                        *b,
                        rgb(225, 225, 232),
                        ACCENT,
                    ),
                    Hint::Keys(ks) => {
                        let mut kx = at;
                        for k in ks {
                            let cw = cap_w(k);
                            let r = Rect::new(kx, mid - key_h / 2, cw, key_h);
                            gfx::key_cap(dc, &key_font, k, &r, dpi);
                            kx += cw + cap_gap;
                        }
                    }
                }
                at += icon_w(hint);
            }
            at += icon_gap;
            let r = Rect::new(at, y, *tw, h);
            gfx::text(dc, &font, label, &r, rgb(240, 240, 245));
            at += tw + group_gap;
        }
    }
}

/// The strip of a monitor that holds the hint.
fn hint_band(mon: Rect, dpi: u32) -> Rect {
    Rect::new(mon.x, mon.y + px(16, dpi) - 1, mon.w, px(32, dpi) + 2)
}

/// The rectangles to repaint to get from picture `old` to picture `new`.
fn damage(old: &Shown, new: &Shown) -> Vec<Rect> {
    let mut out = Vec::new();
    if old == new {
        return out;
    }
    // The bright area: only the strips that one selection has and the other has not.
    match (old.sel, new.sel) {
        (Some(a), Some(b)) => {
            out.extend(outside(&a, &b));
            out.extend(outside(&b, &a));
        }
        (a, b) => out.extend(a.into_iter().chain(b)),
    }
    // Borders and handles, when they moved or the handles came or went.
    if old.sel != new.sel || old.handles != new.handles || old.dpi != new.dpi {
        for s in [old, new] {
            let Some(r) = s.sel else { continue };
            // Half a handle (8) or the frame (2), whichever sticks out more, plus one.
            let m = px(4, s.dpi).max(px(2, s.dpi)) + 2;
            let (w, h) = (r.w + 2 * m, r.h + 2 * m);
            out.push(Rect::new(r.x - m, r.y - m, w, 2 * m));
            out.push(Rect::new(r.x - m, r.bottom() - m, w, 2 * m));
            out.push(Rect::new(r.x - m, r.y - m, 2 * m, h));
            out.push(Rect::new(r.right() - m, r.y - m, 2 * m, h));
        }
    }
    if old.label != new.label || old.sel != new.sel {
        out.extend(old.label.into_iter().chain(new.label));
    }
    // The hint changes its words when a selection appears, and moves with the cursor's monitor.
    let (was, is) = (hint_band(old.mon, old.dpi), hint_band(new.mon, new.dpi));
    if was != is {
        out.push(was);
        out.push(is);
    } else if old.sel.is_some() != new.sel.is_some()
        || out.iter().any(|r| r.intersect(&is).is_some())
    {
        out.push(is);
    }
    out.retain(|r| !r.is_empty());
    out
}

/// The parts of `a` that `b` does not cover.
fn outside(a: &Rect, b: &Rect) -> Vec<Rect> {
    let Some(i) = a.intersect(b) else {
        return vec![*a];
    };
    [
        Rect::from_ltrb(a.x, a.y, a.right(), i.y),
        Rect::from_ltrb(a.x, i.bottom(), a.right(), a.bottom()),
        Rect::from_ltrb(a.x, i.y, i.x, i.bottom()),
        Rect::from_ltrb(i.right(), i.y, a.right(), i.bottom()),
    ]
    .into_iter()
    .filter(|r| !r.is_empty())
    .collect()
}

/// One icon in the overlay hint.
enum Hint {
    Mouse(gfx::MouseButton),
    /// Key caps for a key or a combination ("Win", "Shift", "S"); Win is drawn as its logo.
    Keys(Vec<String>),
}

const ASSERT_TIMER: usize = 7;
const ASSERT_TICKS: u32 = 13;

/// Brings `hwnd` to the front with the keyboard, also when another app has the foreground: joins
/// that app's input queue for the moment, which Windows allows for a window the user just asked for.
fn force_foreground(hwnd: HWND) {
    use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
    unsafe {
        let fg = GetForegroundWindow();
        let me = GetCurrentThreadId();
        let other = if fg.is_invalid() {
            0
        } else {
            GetWindowThreadProcessId(fg, None)
        };
        let joined = other != 0 && other != me && AttachThreadInput(me, other, true).as_bool();
        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(hwnd));
        if joined {
            let _ = AttachThreadInput(me, other, false);
        }
    }
}

/// The window the user was in, unless it is a shell flyout (Start, Search) that is being closed.
fn previous_foreground() -> Option<HWND> {
    let fg = unsafe { GetForegroundWindow() };
    if fg.is_invalid() {
        return None;
    }
    let app = glint_capture::windows_list::foreground_app()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let shell = [
        "startmenuexperiencehost",
        "searchhost",
        "searchapp",
        "shellexperiencehost",
    ];
    (!shell.iter().any(|s| app.contains(s))).then_some(fg)
}

/// The app that owns `hwnd`, for the log.
fn focus_owner(hwnd: HWND) -> String {
    if hwnd.is_invalid() {
        return "no window".into();
    }
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    glint_capture::windows_list::process_name(pid).unwrap_or_else(|| format!("pid {pid}"))
}

fn local_rect(r: Rect, vb: &Rect) -> Rect {
    r.translate(-vb.x, -vb.y)
}

type PCWSTRCursor = windows::core::PCWSTR;
const IDC_CROSS_: PCWSTRCursor = IDC_CROSS;
const IDC_SIZENS_: PCWSTRCursor = IDC_SIZENS;
const IDC_SIZEWE_: PCWSTRCursor = IDC_SIZEWE;
const IDC_SIZENWSE_: PCWSTRCursor = IDC_SIZENWSE;
const IDC_SIZENESW_: PCWSTRCursor = IDC_SIZENESW;
const IDC_SIZEALL_: PCWSTRCursor = IDC_SIZEALL;

fn close_if_done() {
    // Take the state out first: DestroyWindow sends messages back into wndproc.
    let taken = STATE.with(|s| {
        let mut s = s.try_borrow_mut().ok()?;
        s.as_ref()?.done.as_ref()?;
        s.take()
    });
    let outcome = taken.map(|mut o| {
        let done = o.done.take().unwrap_or(Outcome::Cancel);
        unsafe {
            // Hand the keyboard back first, while the overlay still has it (Windows allows that).
            if let Some(p) = o.prev.filter(|&p| IsWindow(Some(p)).as_bool()) {
                let _ = SetForegroundWindow(p);
            }
            let _ = DestroyWindow(o.hwnd);
        }
        let (n, total, worst) = o.drag_paints;
        if n > 0 {
            crate::log::line(&format!(
                "drag: {n} paints, average {:.1} ms, slowest {:.1} ms",
                total.as_secs_f64() * 1000.0 / n as f64,
                worst.as_secs_f64() * 1000.0
            ));
        }
        drop(o); // frees the frozen frame and bitmaps
        done
    });
    if let Some(outcome) = outcome {
        if let Some(f) = ON_DONE.with(|d| d.borrow_mut().take()) {
            f(outcome);
        }
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let handled = STATE.with(|s| {
        let Ok(mut guard) = s.try_borrow_mut() else {
            return None;
        };
        let o = guard.as_mut().filter(|o| o.hwnd == hwnd)?;
        match msg {
            WM_PAINT => {
                // The update region must be read before BeginPaint clears it.
                let update = CreateRectRgn(0, 0, 0, 0);
                GetUpdateRgn(hwnd, update, false);
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                o.paint(hdc, update);
                let _ = EndPaint(hwnd, &ps);
                let _ = DeleteObject(update.into());
                Some(LRESULT(0))
            }
            WM_ERASEBKGND => Some(LRESULT(1)),
            WM_TIMER if wp.0 == ASSERT_TIMER => {
                let _ = SetWindowPos(
                    hwnd,
                    Some(HWND_TOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
                );
                if GetForegroundWindow() != hwnd || GetFocus() != hwnd {
                    force_foreground(hwnd);
                }
                o.assert_ticks = o.assert_ticks.saturating_sub(1);
                if o.assert_ticks == 0 {
                    let _ = KillTimer(Some(hwnd), ASSERT_TIMER);
                }
                Some(LRESULT(0))
            }
            WM_LBUTTONDOWN => {
                let (x, y) = o.to_virtual(lp);
                o.mouse_down(x, y);
                o.invalidate();
                Some(LRESULT(0))
            }
            WM_MOUSEMOVE => {
                let (x, y) = o.to_virtual(lp);
                o.mouse_move(x, y);
                Some(LRESULT(0))
            }
            WM_LBUTTONUP => {
                let (x, y) = o.to_virtual(lp);
                o.mouse_up(x, y);
                Some(LRESULT(0))
            }
            WM_LBUTTONDBLCLK => {
                let (x, y) = o.to_virtual(lp);
                o.cur = (x, y);
                if o.sel.is_some_and(|s| s.contains(x, y)) {
                    let t = o.target();
                    o.finish(t);
                }
                Some(LRESULT(0))
            }
            WM_RBUTTONUP => {
                let (x, y) = o.to_virtual(lp);
                o.cur = (x, y);
                if matches!(o.drag, Drag::None) {
                    // Right-click: the whole monitor under the cursor.
                    let r = o.monitor().rect;
                    o.finish(Some(r));
                } else {
                    // Right-click during a drag drops the drag.
                    let _ = ReleaseCapture();
                    o.drag = Drag::None;
                    o.sel = None;
                    o.invalidate();
                }
                Some(LRESULT(0))
            }
            WM_MBUTTONUP => {
                // Middle-click: the same area as the last capture.
                if let Some(r) = o.last.and_then(|r| r.intersect(&o.vb)) {
                    o.finish(Some(r));
                }
                Some(LRESULT(0))
            }
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                o.key(wp.0 as u16);
                Some(LRESULT(0))
            }
            WM_SETCURSOR => {
                let c = o.cursor_for();
                SetCursor(LoadCursorW(None, c).ok());
                Some(LRESULT(1))
            }
            WM_KILLFOCUS => {
                if o.done.is_none() {
                    let to = focus_owner(HWND(wp.0 as *mut _));
                    if o.assert_ticks > 0 {
                        // Just opened: Windows can move the focus for a moment while the overlay
                        // takes it (it closed at once, so the hotkey seemed dead; owner report,
                        // 2026-11-13). The assert timer takes it back.
                        crate::log::line(&format!(
                            "overlay lost focus early to {to}, taking it back"
                        ));
                    } else {
                        // Another window took focus later (for example a UAC prompt): give up.
                        crate::log::line(&format!("overlay lost focus to {to}, closing"));
                        o.finish(None);
                    }
                }
                Some(LRESULT(0))
            }
            WM_DPICHANGED => Some(LRESULT(0)), // keep covering the whole desktop
            _ => None,
        }
    });
    close_if_done();
    handled.unwrap_or_else(|| DefWindowProcW(hwnd, msg, wp, lp))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An overlay with no window: only its bitmaps are drawn into.
    fn overlay() -> Overlay {
        let frame = glint_capture::synthetic_desktop();
        let vb = virtual_bounds(&frame.monitors);
        let m = frame.monitors[0].rect;
        let mut o = Overlay {
            hwnd: HWND::default(),
            bright: Dib::from_image(&frame.image, 1.0).unwrap(),
            dim: Dib::from_image(&frame.image, DIM).unwrap(),
            back: Dib::new(vb.w, vb.h).unwrap(),
            frame,
            vb,
            last: None,
            sel: None,
            drag: Drag::None,
            moved: false,
            cur: (m.x + 300, m.y + 300),
            capture_on_release: false,
            close_keys: vec!["Win".into(), "Shift".into(), "S".into()],
            assert_ticks: 0,
            prev: None,
            done: None,
            shown: Shown {
                sel: None,
                handles: false,
                label: None,
                mon: Rect::new(0, 0, 0, 0),
                dpi: 96,
            },
            drag_paints: Default::default(),
        };
        o.shown = o.snapshot();
        o
    }

    fn pixels(o: &Overlay) -> Vec<u8> {
        let _ = unsafe { GdiFlush() };
        o.back.pixels().to_vec()
    }

    /// Repainting only the damage must give the same picture as repainting everything.
    #[test]
    fn partial_repaint_equals_full_repaint() {
        let mut o = overlay();
        let m = o.frame.monitors[0].rect;
        let at = |x: i32, y: i32, w: i32, h: i32| Some(Rect::new(m.x + x, m.y + y, w, h));
        let new = Drag::New { ax: 0, ay: 0 };
        let steps = [
            (None, Drag::None),
            (at(100, 200, 50, 40), new),
            (at(100, 200, 400, 300), new),
            (at(100, 200, 90, 60), new),
            (at(500, 500, 200, 100), new),
            // Over the hint at the top, and at the very corner (the label flips inside).
            (at(200, 0, m.w - 400, 300), new),
            (at(200, 30, m.w - 400, 300), new),
            (at(0, 0, 3, 3), new),
            (at(0, 0, m.w, m.h), new),
            (at(300, 300, 200, 200), new),
            (at(300, 300, 200, 200), Drag::None),
            (at(301, 300, 200, 200), Drag::None),
            // A handle dragged onto the opposite edge leaves an empty selection.
            (at(301, 300, 0, 200), Drag::None),
            (None, Drag::None),
        ];
        o.draw();
        for (i, (sel, drag)) in steps.into_iter().enumerate() {
            let before = pixels(&o);
            (o.sel, o.drag) = (sel, drag);
            let now = o.snapshot();
            let rects = damage(&o.shown, &now);
            o.shown = now;
            // What a full repaint gives.
            o.draw();
            let full = pixels(&o);
            // The same, starting from the old picture and clipped to the damage.
            o.back.pixels_mut().copy_from_slice(&before);
            unsafe {
                let rgn = CreateRectRgn(0, 0, 0, 0);
                for r in &rects {
                    let one = CreateRectRgn(r.x, r.y, r.right(), r.bottom());
                    CombineRgn(Some(rgn), Some(rgn), Some(one), RGN_OR);
                    let _ = DeleteObject(one.into());
                }
                SelectClipRgn(o.back.dc, Some(rgn));
                o.draw();
                SelectClipRgn(o.back.dc, None);
                let _ = DeleteObject(rgn.into());
            }
            let partial = pixels(&o);
            let wrong = partial
                .chunks_exact(4)
                .zip(full.chunks_exact(4))
                .position(|(a, b)| a != b)
                .map(|p| (p as i32 % o.vb.w, p as i32 / o.vb.w));
            assert_eq!(wrong, None, "step {i}: first wrong pixel, damage {rects:?}");
        }
    }

    #[test]
    fn a_drag_step_repaints_little() {
        let mut o = overlay();
        let m = o.frame.monitors[0].rect;
        (o.sel, o.drag) = (
            Some(Rect::new(m.x + 100, m.y + 200, 800, 500)),
            Drag::New { ax: 0, ay: 0 },
        );
        let a = o.snapshot();
        o.sel = Some(Rect::new(m.x + 100, m.y + 200, 810, 508));
        let b = o.snapshot();
        let area: i64 = damage(&a, &b).iter().map(|r| r.w as i64 * r.h as i64).sum();
        assert!(area < m.w as i64 * m.h as i64 / 10, "{area}");
        assert!(damage(&b, &b).is_empty());
    }
}
