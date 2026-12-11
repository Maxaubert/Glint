//! Windows.Graphics.Capture of one monitor. Unlike GDI and DXGI Desktop Duplication, it returns
//! the desktop as DWM composes it BEFORE a fullscreen magnifier's transform: under Wind's zoom it
//! still sees the whole real screen (measured 2026-11-12 with the `wgcprobe` example, Wind at 3-5x).
//! The Windows Snipping Tool gets its unzoomed picture the same way, with no visible blink.
//!
//! d3d11.dll is loaded only here, at capture time, like hdr.rs (static imports made RTSS attach to
//! the idle daemon). Each call builds and drops its own device, so no GPU state stays resident.
//!
//! The device is WARP (the software renderer), not the graphics card: creating a hardware device
//! loads the vendor's driver every time, 200 to 750 ms and about 30 MB (measured 2026-12-11, RTX,
//! 4K HDR), while WARP takes 3 ms and gives the same pixels. The hardware device is the fallback.
//! `CreateForMonitor` costs another 60 to 80 ms per call, so a fresh item is prepared ahead of the
//! next snip (`prepare`).

use crate::hdr::proc_addr;
use glint_core::{Image, Rect};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::Instant;
use windows::core::{IInspectable, Interface, HRESULT};
use windows::Graphics::Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Win32::Foundation::{HMODULE, POINT};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP,
};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R16G16B16A16_FLOAT;
use windows::Win32::Graphics::Dxgi::{IDXGIDevice, IDXGIDevice3};
use windows::Win32::Graphics::Gdi::{MonitorFromPoint, HMONITOR, MONITOR_DEFAULTTONEAREST};
use windows::Win32::System::WinRT::Direct3D11::IDirect3DDxgiInterfaceAccess;
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};

fn device(driver: D3D_DRIVER_TYPE) -> Result<(ID3D11Device, ID3D11DeviceContext), String> {
    type F = unsafe extern "system" fn(
        *mut c_void,
        D3D_DRIVER_TYPE,
        HMODULE,
        u32,
        *const c_void,
        u32,
        u32,
        *mut *mut c_void,
        *mut c_void,
        *mut *mut c_void,
    ) -> HRESULT;
    let f: F = unsafe {
        std::mem::transmute(proc_addr(
            windows::core::w!("d3d11.dll"),
            windows::core::s!("D3D11CreateDevice"),
        )?)
    };
    let (mut dev, mut c) = (std::ptr::null_mut(), std::ptr::null_mut());
    unsafe {
        f(
            std::ptr::null_mut(),
            driver,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT.0,
            std::ptr::null(),
            0,
            D3D11_SDK_VERSION,
            &mut dev,
            std::ptr::null_mut(),
            &mut c,
        )
    }
    .ok()
    .map_err(|e| format!("D3D11CreateDevice: {e}"))?;
    unsafe {
        Ok((
            ID3D11Device::from_raw(dev),
            ID3D11DeviceContext::from_raw(c),
        ))
    }
}

/// The WinRT wrapper of a D3D11 device, also loaded from d3d11.dll at run time.
fn winrt_device(d: &ID3D11Device) -> Result<IDirect3DDevice, String> {
    type F = unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT;
    let f: F = unsafe {
        std::mem::transmute(proc_addr(
            windows::core::w!("d3d11.dll"),
            windows::core::s!("CreateDirect3D11DeviceFromDXGIDevice"),
        )?)
    };
    let dxgi: IDXGIDevice = d.cast().map_err(|e| e.to_string())?;
    let mut raw = std::ptr::null_mut();
    unsafe { f(dxgi.as_raw(), &mut raw) }
        .ok()
        .map_err(|e| format!("CreateDirect3D11DeviceFromDXGIDevice: {e}"))?;
    let insp = unsafe { IInspectable::from_raw(raw) };
    insp.cast().map_err(|e| e.to_string())
}

/// Unused capture items, one per monitor (see the module comment).
static ITEMS: Mutex<Vec<(isize, GraphicsCaptureItem)>> = Mutex::new(Vec::new());

fn items() -> MutexGuard<'static, Vec<(isize, GraphicsCaptureItem)>> {
    ITEMS.lock().unwrap_or_else(|e| e.into_inner())
}

fn monitor_of(rect: &Rect) -> HMONITOR {
    let centre = POINT {
        x: rect.x + rect.w / 2,
        y: rect.y + rect.h / 2,
    };
    unsafe { MonitorFromPoint(centre, MONITOR_DEFAULTTONEAREST) }
}

fn forget(mon: HMONITOR) {
    items().retain(|(k, _)| *k != mon.0 as isize);
}

fn new_item(mon: HMONITOR) -> Result<GraphicsCaptureItem, String> {
    let e = |e: windows::core::Error| e.to_string();
    let interop =
        windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>().map_err(e)?;
    unsafe { interop.CreateForMonitor(mon) }.map_err(e)
}

/// The capture item of `mon`: the prepared one when it still has the monitor's size. It leaves the
/// cache, because an item is used once.
fn item_for(mon: HMONITOR, rect: &Rect) -> Result<GraphicsCaptureItem, String> {
    let ready = {
        let mut items = items();
        let at = items.iter().position(|(k, _)| *k == mon.0 as isize);
        at.map(|i| items.swap_remove(i).1)
    };
    match ready {
        Some(item)
            if item
                .Size()
                .is_ok_and(|s| s.Width == rect.w && s.Height == rect.h) =>
        {
            Ok(item)
        }
        _ => new_item(mon),
    }
}

/// Makes the capture items for the next snip (60 to 80 ms each), so that snip does not wait.
/// Call after a capture, from any thread.
pub fn prepare(rects: &[Rect]) {
    unsafe {
        let _ = RoInitialize(RO_INIT_MULTITHREADED);
    }
    for rect in rects {
        let mon = monitor_of(rect);
        if let Ok(item) = new_item(mon) {
            forget(mon);
            items().push((mon.0 as isize, item));
        }
    }
}

/// Captures the monitor that holds `rect`'s centre, without the cursor. Physical pixels.
/// When `hdr_white_level` is `Some(white)` (1000 = 80 nits), captures FP16 scRGB and tone-maps
/// it to sRGB so HDR displays are not washed out.
pub fn capture_monitor(rect: &Rect, hdr_white_level: Option<u32>) -> Result<Image, String> {
    capture_monitor_timed(rect, hdr_white_level).map(|(image, _)| image)
}

/// `capture_monitor`, plus where the time went (for the log).
pub fn capture_monitor_timed(
    rect: &Rect,
    hdr_white_level: Option<u32>,
) -> Result<(Image, String), String> {
    unsafe {
        let _ = RoInitialize(RO_INIT_MULTITHREADED);
    }
    /// Set once the software device failed where the GPU worked: do not wait for it again.
    static GPU_ONLY: AtomicBool = AtomicBool::new(false);
    let gpu = || capture_with(D3D_DRIVER_TYPE_HARDWARE, rect, hdr_white_level);
    if GPU_ONLY.load(Ordering::Relaxed) {
        return gpu();
    }
    let warp = || capture_with(D3D_DRIVER_TYPE_WARP, rect, hdr_white_level);
    // A prepared item goes stale when a monitor drops off and comes back: then try once more with
    // a fresh one. Without one, a second try would only repeat a failure (and its 1 s wait).
    let mon = monitor_of(rect).0 as isize;
    let prepared = items().iter().any(|(k, _)| *k == mon);
    let first = warp().or_else(|e| if prepared { warp() } else { Err(e) });
    first.or_else(|first| {
        let (image, times) = gpu().map_err(|second| format!("software: {first}; GPU: {second}"))?;
        GPU_ONLY.store(true, Ordering::Relaxed);
        Ok((image, format!("{times}, on the GPU after: {first}")))
    })
}

fn capture_with(
    driver: D3D_DRIVER_TYPE,
    rect: &Rect,
    hdr_white_level: Option<u32>,
) -> Result<(Image, String), String> {
    let e = |e: windows::core::Error| e.to_string();
    let t0 = Instant::now();
    let ms = || t0.elapsed().as_millis();
    unsafe {
        let (dev, ctx) = device(driver)?;
        let d3d = winrt_device(&dev)?;
        let at_device = ms();
        let mon = monitor_of(rect);
        let item = item_for(mon, rect)?;
        let size = item.Size().map_err(e)?;
        let at_item = ms();
        let pixel_format = if hdr_white_level.is_some() {
            DirectXPixelFormat::R16G16B16A16Float
        } else {
            DirectXPixelFormat::B8G8R8A8UIntNormalized
        };
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&d3d, pixel_format, 1, size)
            .map_err(e)?;
        let session = pool.CreateCaptureSession(&item).map_err(e)?;
        let _ = session.SetIsCursorCaptureEnabled(false);
        // No yellow capture border (allowed for a one-frame capture on Windows 11).
        let _ = session.SetIsBorderRequired(false);
        session.StartCapture().map_err(e)?;
        let t = Instant::now();
        let frame = loop {
            if let Ok(f) = pool.TryGetNextFrame() {
                break f;
            }
            if t.elapsed().as_millis() > 1000 {
                let _ = session.Close();
                let _ = pool.Close();
                return Err("no frame within 1 s".into());
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        };
        let at_frame = ms();
        let access: IDirect3DDxgiInterfaceAccess = frame.Surface().map_err(e)?.cast().map_err(e)?;
        let tex: ID3D11Texture2D = access.GetInterface().map_err(e)?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        tex.GetDesc(&mut desc);
        desc.Usage = D3D11_USAGE_STAGING;
        desc.BindFlags = 0;
        desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
        desc.MiscFlags = 0;
        let mut staging = None;
        dev.CreateTexture2D(&desc, None, Some(&mut staging))
            .map_err(e)?;
        let staging = staging.ok_or("no staging texture")?;
        ctx.CopyResource(&staging, &tex);
        let mut map = D3D11_MAPPED_SUBRESOURCE::default();
        ctx.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut map))
            .map_err(e)?;
        let (w, h) = (desc.Width, desc.Height);
        let stride = map.RowPitch as usize;
        let src = std::slice::from_raw_parts(map.pData as *const u8, stride * h as usize);
        let img = if desc.Format == DXGI_FORMAT_R16G16B16A16_FLOAT {
            crate::hdr::tone_map_fp16(w, h, src, stride, hdr_white_level.unwrap_or(1000))
        } else {
            Image::from_bgra(w, h, src, stride, true)
        };
        ctx.Unmap(&staging, 0);
        drop((staging, tex, access));
        let _ = frame.Close();
        drop(frame);
        let _ = session.Close();
        drop(session);
        let _ = pool.Close();
        drop(pool);
        // A used item keeps frame buffers alive (about 64 MB at 4K HDR), and D3D11 destroys
        // released objects late. Drop both now; `prepare` makes a fresh item for the next snip.
        drop(item);
        ctx.ClearState();
        ctx.Flush();
        if let Ok(d3) = dev.cast::<IDXGIDevice3>() {
            d3.Trim();
        }
        let times = format!(
            "device {at_device} ms, item {at_item} ms, frame {at_frame} ms, done {} ms",
            ms()
        );
        Ok((img, times))
    }
}
