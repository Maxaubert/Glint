//! HDR monitors: DXGI Desktop Duplication / WGC in FP16 scRGB, adaptively tone-mapped to sRGB.
//!
//! scRGB is linear with 1.0 = 80 nits. Windows shows SDR white at the user's "SDR content
//! brightness", reported as `SDRWhiteLevel` where 1000 = 80 nits. Dividing by that level puts
//! SDR white at 1.0. Pure SDR frames convert 1:1 to exact sRGB (white stays 255); frames with
//! real HDR highlights (> 1.02x SDR white) or wide-gamut colours use an adaptive PQ-domain
//! luminance-preserving shoulder roll-off that keeps darks and midtones exact while preserving
//! highlight detail and hue.

use crate::monitors::{rect, wide_to_string};
use glint_core::{Image, Rect};
use std::ffi::c_void;
use windows::core::{s, w, Interface, GUID, HRESULT, PCSTR, PCWSTR};
use windows::Win32::Devices::Display::{
    DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QueryDisplayConfig,
    DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO,
    DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL, DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
    DISPLAYCONFIG_DEVICE_INFO_HEADER, DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO,
    DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_SDR_WHITE_LEVEL,
    DISPLAYCONFIG_SOURCE_DEVICE_NAME, QDC_ONLY_ACTIVE_PATHS,
};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, D3D11_CPU_ACCESS_READ,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_SDK_VERSION,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020, DXGI_FORMAT_B8G8R8A8_UNORM,
    DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_MODE_ROTATION_IDENTITY, DXGI_MODE_ROTATION_UNSPECIFIED,
};
use windows::Win32::Graphics::Dxgi::{
    IDXGIAdapter, IDXGIAdapter1, IDXGIFactory1, IDXGIOutput6, IDXGIResource,
    DXGI_OUTDUPL_FRAME_INFO,
};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

// dxgi.dll and d3d11.dll are loaded only when HDR capture runs. Importing them at startup made
// overlay tools such as RivaTuner (RTSS) treat the idle daemon as a Direct3D app and attach to it,
// which cost about 55 MB of private memory (measured 2026-11-12).

pub(crate) fn proc_addr(
    dll: PCWSTR,
    name: PCSTR,
) -> Result<unsafe extern "system" fn() -> isize, String> {
    unsafe {
        let h = LoadLibraryW(dll).map_err(|e| format!("LoadLibrary: {e}"))?;
        GetProcAddress(h, name).ok_or_else(|| "GetProcAddress failed".to_string())
    }
}

fn create_factory() -> Result<IDXGIFactory1, String> {
    type F = unsafe extern "system" fn(*const GUID, *mut *mut c_void) -> HRESULT;
    let f: F = unsafe { std::mem::transmute(proc_addr(w!("dxgi.dll"), s!("CreateDXGIFactory1"))?) };
    let mut raw = std::ptr::null_mut();
    unsafe { f(&IDXGIFactory1::IID, &mut raw) }
        .ok()
        .map_err(|e| e.to_string())?;
    Ok(unsafe { IDXGIFactory1::from_raw(raw) })
}

fn create_device(
    adapter: &IDXGIAdapter,
    device: &mut Option<ID3D11Device>,
    ctx: &mut Option<ID3D11DeviceContext>,
) -> Result<(), String> {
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
    let f: F = unsafe { std::mem::transmute(proc_addr(w!("d3d11.dll"), s!("D3D11CreateDevice"))?) };
    let (mut dev, mut c) = (std::ptr::null_mut(), std::ptr::null_mut());
    unsafe {
        f(
            adapter.as_raw(),
            D3D_DRIVER_TYPE_UNKNOWN,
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
        *device = Some(ID3D11Device::from_raw(dev));
        *ctx = Some(ID3D11DeviceContext::from_raw(c));
    }
    Ok(())
}

/// An output that is in HDR mode right now.
pub struct HdrOutput {
    adapter: IDXGIAdapter1,
    output: IDXGIOutput6,
    pub rect: Rect,
    pub device: String,
}

/// Lists HDR outputs. Cheap: makes a DXGI factory, no D3D device.
pub fn hdr_outputs() -> Result<Vec<HdrOutput>, String> {
    let mut out = Vec::new();
    unsafe {
        let factory = create_factory()?;
        let mut ai = 0;
        while let Ok(adapter) = factory.EnumAdapters1(ai) {
            ai += 1;
            let mut oi = 0;
            while let Ok(o) = adapter.EnumOutputs(oi) {
                oi += 1;
                let Ok(o6) = o.cast::<IDXGIOutput6>() else {
                    continue;
                };
                let Ok(desc) = o6.GetDesc1() else { continue };
                if desc.AttachedToDesktop.as_bool()
                    && desc.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020
                {
                    let rotated = desc.Rotation != DXGI_MODE_ROTATION_IDENTITY
                        && desc.Rotation != DXGI_MODE_ROTATION_UNSPECIFIED;
                    if rotated {
                        continue; // rare; the GDI copy is kept
                    }
                    out.push(HdrOutput {
                        adapter: adapter.clone(),
                        output: o6,
                        rect: rect(&desc.DesktopCoordinates),
                        device: wide_to_string(&desc.DeviceName),
                    });
                }
            }
        }
    }
    Ok(out)
}

/// Grabs one HDR output and tone-maps it to sRGB.
pub fn capture_output(o: &HdrOutput) -> Result<Image, String> {
    let white = sdr_white_level(&o.device).unwrap_or(1000);
    let t0 = std::time::Instant::now();
    let trace = |what: &str| {
        if std::env::var_os("GLINT_TRACE").is_some() {
            eprintln!("hdr {what}: {:?}", t0.elapsed());
        }
    };
    unsafe {
        let mut device: Option<ID3D11Device> = None;
        let mut ctx: Option<ID3D11DeviceContext> = None;
        create_device(
            &o.adapter
                .cast::<IDXGIAdapter>()
                .map_err(|e| e.to_string())?,
            &mut device,
            &mut ctx,
        )?;
        let (device, ctx) = (device.ok_or("no device")?, ctx.ok_or("no context")?);
        trace("device");
        let dup = o
            .output
            .DuplicateOutput1(
                &device,
                0,
                &[DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_B8G8R8A8_UNORM],
            )
            .map_err(|e| format!("DuplicateOutput1: {e}"))?;
        trace("duplicate");
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut res: Option<IDXGIResource> = None;
        // The first frame after creating a duplication holds the current desktop image.
        let mut tries = 0;
        loop {
            dup.AcquireNextFrame(500, &mut info, &mut res)
                .map_err(|e| format!("AcquireNextFrame: {e}"))?;
            if info.LastPresentTime != 0 || tries >= 3 {
                break;
            }
            res = None;
            let _ = dup.ReleaseFrame();
            tries += 1;
        }
        trace("acquire");
        let tex: ID3D11Texture2D = res.ok_or("no frame")?.cast().map_err(|e| e.to_string())?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        tex.GetDesc(&mut desc);
        let mut sdesc = desc;
        sdesc.Usage = D3D11_USAGE_STAGING;
        sdesc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
        sdesc.BindFlags = 0;
        sdesc.MiscFlags = 0;
        sdesc.MipLevels = 1;
        sdesc.ArraySize = 1;
        let mut staging: Option<ID3D11Texture2D> = None;
        device
            .CreateTexture2D(&sdesc, None, Some(&mut staging))
            .map_err(|e| e.to_string())?;
        let staging = staging.ok_or("no staging texture")?;
        ctx.CopyResource(&staging, &tex);
        let _ = dup.ReleaseFrame();
        let mut map = D3D11_MAPPED_SUBRESOURCE::default();
        ctx.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut map))
            .map_err(|e| e.to_string())?;
        trace("map");
        let (w, h) = (desc.Width, desc.Height);
        let stride = map.RowPitch as usize;
        let src = std::slice::from_raw_parts(map.pData as *const u8, stride * h as usize);
        let img = if desc.Format == DXGI_FORMAT_R16G16B16A16_FLOAT {
            tone_map_fp16(w, h, src, stride, white)
        } else {
            Image::from_bgra(w, h, src, stride, true)
        };
        ctx.Unmap(&staging, 0);
        trace("tonemap");
        Ok(img)
    }
}

/// HDR state of one monitor, queried via DisplayConfig (`user32.dll` only, no DirectX load).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DisplayHdrInfo {
    /// True when Windows HDR output is active on this display (excludes SDR Auto Color Management).
    pub enabled: bool,
    /// SDR content brightness level where 1000 = 80 nits (fallback 1000).
    pub sdr_white_level: u32,
}

impl Default for DisplayHdrInfo {
    fn default() -> Self {
        Self {
            enabled: false,
            sdr_white_level: 1000,
        }
    }
}

/// Queries HDR status and SDR white level for a GDI display name (`\\.\DISPLAY1`).
/// Uses `QueryDisplayConfig` in `user32.dll`, so it loads no DirectX DLLs on SDR systems.
pub fn display_hdr_info(gdi_device: &str) -> DisplayHdrInfo {
    unsafe {
        let (mut np, mut nm) = (0u32, 0u32);
        if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut np, &mut nm)
            .ok()
            .is_err()
        {
            return DisplayHdrInfo::default();
        }
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); np as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); nm as usize];
        if QueryDisplayConfig(
            QDC_ONLY_ACTIVE_PATHS,
            &mut np,
            paths.as_mut_ptr(),
            &mut nm,
            modes.as_mut_ptr(),
            None,
        )
        .ok()
        .is_err()
        {
            return DisplayHdrInfo::default();
        }
        for p in &paths[..np as usize] {
            let mut name = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
                header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                    r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                    size: std::mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
                    adapterId: p.sourceInfo.adapterId,
                    id: p.sourceInfo.id,
                },
                ..Default::default()
            };
            if DisplayConfigGetDeviceInfo(&mut name.header) != 0
                || wide_to_string(&name.viewGdiDeviceName) != gdi_device
            {
                continue;
            }
            let mut adv = DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO {
                header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                    r#type: DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO,
                    size: std::mem::size_of::<DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO>() as u32,
                    adapterId: p.targetInfo.adapterId,
                    id: p.targetInfo.id,
                },
                ..Default::default()
            };
            let enabled = if DisplayConfigGetDeviceInfo(&mut adv.header) == 0 {
                let bits = adv.Anonymous.value;
                let adv_enabled = bits & 0x2 != 0;
                let wcg_enforced = bits & 0x4 != 0;
                let forced_disabled = bits & 0x8 != 0;
                adv_enabled && !wcg_enforced && !forced_disabled
            } else {
                false
            };
            let mut white = DISPLAYCONFIG_SDR_WHITE_LEVEL {
                header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                    r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL,
                    size: std::mem::size_of::<DISPLAYCONFIG_SDR_WHITE_LEVEL>() as u32,
                    adapterId: p.targetInfo.adapterId,
                    id: p.targetInfo.id,
                },
                ..Default::default()
            };
            let sdr_white_level =
                if DisplayConfigGetDeviceInfo(&mut white.header) == 0 && white.SDRWhiteLevel > 0 {
                    white.SDRWhiteLevel
                } else {
                    1000
                };
            return DisplayHdrInfo {
                enabled,
                sdr_white_level,
            };
        }
        DisplayHdrInfo::default()
    }
}

/// The SDR white level of a GDI device (`\\.\DISPLAY1`), in units where 1000 = 80 nits.
pub fn sdr_white_level(gdi_device: &str) -> Option<u32> {
    let info = display_hdr_info(gdi_device);
    Some(info.sdr_white_level)
}

/// IEEE half to f32.
pub fn half_to_f32(h: u16) -> f32 {
    let sign = if h & 0x8000 != 0 { -1.0 } else { 1.0 };
    let exp = ((h >> 10) & 0x1F) as i32;
    let man = (h & 0x3FF) as f32;
    match exp {
        0 => sign * man * 2f32.powi(-24),
        31 => {
            if man == 0.0 {
                sign * f32::INFINITY
            } else {
                f32::NAN
            }
        }
        _ => sign * (1.0 + man / 1024.0) * 2f32.powi(exp - 15),
    }
}

/// Linear `[0, 1]` to 8-bit sRGB.
pub fn linear_to_srgb_u8(y: f32) -> u8 {
    let y = if y.is_nan() { 0.0 } else { y.clamp(0.0, 1.0) };
    let s = if y <= 0.003_130_8 {
        12.92 * y
    } else {
        1.055 * y.powf(1.0 / 2.4) - 0.055
    };
    (s * 255.0).round().clamp(0.0, 255.0) as u8
}

// ST.2084 PQ OETF / EOTF (nits in [0, 10000] <-> perceptual [0, 1]).
const PQ_M1: f32 = 2610.0 / 16384.0;
const PQ_M2: f32 = 2523.0 / 4096.0 * 128.0;
const PQ_C1: f32 = 3424.0 / 4096.0;
const PQ_C2: f32 = 2413.0 / 4096.0 * 32.0;
const PQ_C3: f32 = 2392.0 / 4096.0 * 32.0;

fn nits_to_pq(nits: f32) -> f32 {
    let y = (nits / 10000.0).clamp(0.0, 1.0).powf(PQ_M1);
    ((PQ_C1 + PQ_C2 * y) / (1.0 + PQ_C3 * y)).powf(PQ_M2)
}

fn pq_to_nits(e: f32) -> f32 {
    let ep = e.clamp(0.0, 1.0).powf(1.0 / PQ_M2);
    let num = (ep - PQ_C1).max(0.0);
    let den = (PQ_C2 - PQ_C3 * ep).max(1e-6);
    (num / den).powf(1.0 / PQ_M1) * 10000.0
}

const SHOULDER_KNEE: f32 = 0.75;

/// Monotone C1 rational highlight roll-off in ST.2084 PQ space.
/// Leaves `[0, SHOULDER_KNEE]` untouched and maps `[SHOULDER_KNEE, peak]` smoothly into
/// `[SHOULDER_KNEE, 1.0]`.
fn map_luminance_pq(lum: f32, white_nits: f32, peak: f32) -> f32 {
    if lum <= SHOULDER_KNEE {
        return lum.max(0.0);
    }
    let peak = peak.max(1.5);
    let peak_nits = (peak * white_nits).min(10000.0);
    let pq_k = nits_to_pq(SHOULDER_KNEE * white_nits);
    let pq_max = nits_to_pq(white_nits);
    let pq_peak = nits_to_pq(peak_nits).max(pq_max + 1e-4);
    let s = pq_max - pq_k;
    let m = pq_peak - pq_k;
    let ratio = (m - s) / m;
    let pq_in = nits_to_pq((lum * white_nits).min(peak_nits));
    let d = (pq_in - pq_k).clamp(0.0, m);
    let pq_out = pq_k + (d * s) / (s + d * ratio);
    (pq_to_nits(pq_out) / white_nits).clamp(SHOULDER_KNEE, 1.0)
}

/// Maps a single linear value (1.0 = SDR white) to 8-bit sRGB using a default 4x HDR ceiling.
pub fn tone_map_channel(x: f32) -> u8 {
    let x = if x.is_nan() { 0.0 } else { x.max(0.0) };
    let y = map_luminance_pq(x, 200.0, 4.0);
    linear_to_srgb_u8(y)
}

/// FP16 scRGB rows to an sRGB image. `white` is the SDR white level (1000 = 80 nits).
///
/// Adapts to the captured scene:
/// - Pure SDR frames (99.9th percentile <= 1.02x SDR white, no wide-gamut negatives) convert 1:1
///   to exact sRGB so pure white stays 255 and desktop UI matches SDR pixels exactly.
/// - Frames with HDR highlights or wide-gamut colours apply a luminance-preserving PQ-domain
///   shoulder roll-off tuned to the scene peak, keeping darks and midtones (<= 0.75 linear)
///   untouched while preserving highlight detail and colour saturation.
pub fn tone_map_fp16(w: u32, h: u32, src: &[u8], stride: usize, white: u32) -> Image {
    let k = 1000.0 / white.max(1) as f32; // scRGB value -> multiple of SDR white
    let f32_lut: Vec<f32> = (0..=u16::MAX)
        .map(|bits| {
            let v = half_to_f32(bits);
            if v.is_finite() {
                v * k
            } else {
                0.0
            }
        })
        .collect();
    let srgb_lut: Vec<u8> = f32_lut.iter().map(|&v| linear_to_srgb_u8(v)).collect();

    // Pass 1: inspect the frame to detect real HDR highlights and wide-gamut colours.
    let step = if w >= 64 && h >= 64 { 8 } else { 1 };
    let mut peaks = Vec::with_capacity(((w as usize / step) + 1) * ((h as usize / step) + 1));
    let mut has_neg = false;
    for y in (0..h as usize).step_by(step) {
        let row = &src[y * stride..y * stride + w as usize * 8];
        for p in row.chunks_exact(8).step_by(step) {
            let r = f32_lut[u16::from_le_bytes([p[0], p[1]]) as usize];
            let g = f32_lut[u16::from_le_bytes([p[2], p[3]]) as usize];
            let b = f32_lut[u16::from_le_bytes([p[4], p[5]]) as usize];
            if r < -0.002 || g < -0.002 || b < -0.002 {
                has_neg = true;
            }
            let lum = 0.2126 * r + 0.7152 * g + 0.0722 * b;
            let hi = lum.max(r.max(g).max(b));
            if hi > 0.0 {
                peaks.push(hi);
            }
        }
    }
    let scene_peak = if peaks.is_empty() {
        1.0
    } else {
        // On full frames use the 99.9th percentile so 1px specular outliers do not over-compress;
        // on tiny synthetic buffers (< 1000 samples) use the true max.
        let idx = if peaks.len() >= 1000 {
            ((peaks.len() - 1) as f32 * 0.999) as usize
        } else {
            peaks.len() - 1
        };
        peaks.select_nth_unstable_by(idx, |a, b| a.total_cmp(b));
        peaks[idx]
    };

    let mut img = Image::new(w, h);
    let row_out = w as usize * 4;

    // Fast path: pure SDR content, exact 1:1 linear -> sRGB (no highlight roll-off).
    if scene_peak <= 1.02 && !has_neg {
        for (y, out_row) in img.data.chunks_exact_mut(row_out).enumerate() {
            let row = &src[y * stride..y * stride + w as usize * 8];
            for (o, p) in out_row.chunks_exact_mut(4).zip(row.chunks_exact(8)) {
                o[0] = srgb_lut[u16::from_le_bytes([p[0], p[1]]) as usize];
                o[1] = srgb_lut[u16::from_le_bytes([p[2], p[3]]) as usize];
                o[2] = srgb_lut[u16::from_le_bytes([p[4], p[5]]) as usize];
                o[3] = 255;
            }
        }
        return img;
    }

    // Adaptive HDR path: precompute a sqrt-spaced LUT over [SHOULDER_KNEE, peak] so the pixel
    // loop does zero powf() calls.
    let white_nits = (white.max(1) as f32 * 0.08).clamp(80.0, 1000.0);
    let peak = scene_peak.max(1.5).min(10000.0 / white_nits);
    let span = (peak - SHOULDER_KNEE).max(0.5);
    const LUT_N: usize = 4096;
    let shoulder_lut: Vec<f32> = (0..LUT_N)
        .map(|i| {
            let u = i as f32 / (LUT_N - 1) as f32;
            let lum = SHOULDER_KNEE + u * u * span;
            map_luminance_pq(lum, white_nits, peak)
        })
        .collect();
    let lin_to_srgb: Vec<u8> = (0..LUT_N)
        .map(|i| linear_to_srgb_u8(i as f32 / (LUT_N - 1) as f32))
        .collect();
    let inv_span = 1.0 / span;
    let max_idx = (LUT_N - 1) as f32;
    let to_u8 = |v: f32| -> u8 { lin_to_srgb[(v.clamp(0.0, 1.0) * max_idx).round() as usize] };

    for (y, out_row) in img.data.chunks_exact_mut(row_out).enumerate() {
        let row = &src[y * stride..y * stride + w as usize * 8];
        for (o, p) in out_row.chunks_exact_mut(4).zip(row.chunks_exact(8)) {
            let b0 = u16::from_le_bytes([p[0], p[1]]) as usize;
            let b1 = u16::from_le_bytes([p[2], p[3]]) as usize;
            let b2 = u16::from_le_bytes([p[4], p[5]]) as usize;
            let (mut r, mut g, mut b) = (f32_lut[b0], f32_lut[b1], f32_lut[b2]);
            let max_c = r.max(g).max(b);
            let min_c = r.min(g).min(b);
            if min_c >= 0.0 && max_c <= SHOULDER_KNEE {
                o[0] = srgb_lut[b0];
                o[1] = srgb_lut[b1];
                o[2] = srgb_lut[b2];
                o[3] = 255;
                continue;
            }
            let lum = (0.2126 * r + 0.7152 * g + 0.0722 * b).max(0.0);
            // Bring negative wide-gamut (P3/Rec.2020) scRGB channels into sRGB while keeping lum.
            if min_c < 0.0 {
                if lum <= 0.0 {
                    r = 0.0;
                    g = 0.0;
                    b = 0.0;
                } else {
                    let t = lum / (lum - min_c);
                    r = lum + t * (r - lum);
                    g = lum + t * (g - lum);
                    b = lum + t * (b - lum);
                }
            }
            let mapped_lum = if lum <= SHOULDER_KNEE {
                lum
            } else {
                let u = ((lum - SHOULDER_KNEE) * inv_span).clamp(0.0, 1.0).sqrt();
                let pos = u * max_idx;
                let idx = (pos as usize).min(LUT_N - 2);
                let frac = pos - idx as f32;
                shoulder_lut[idx] + frac * (shoulder_lut[idx + 1] - shoulder_lut[idx])
            };
            if lum > 1e-6 {
                let scale = mapped_lum / lum;
                r *= scale;
                g *= scale;
                b *= scale;
            }
            // Soft desaturation toward mapped_lum if any saturated channel still exceeds 1.0.
            let hi = r.max(g).max(b);
            if hi > 1.0 {
                let target = mapped_lum.min(1.0);
                let denom = (hi - target).max(1e-6);
                let t = ((1.0 - target) / denom).clamp(0.0, 1.0);
                r = target + t * (r - target);
                g = target + t * (g - target);
                b = target + t * (b - target);
            }
            o[0] = to_u8(r);
            o[1] = to_u8(g);
            o[2] = to_u8(b);
            o[3] = 255;
        }
    }
    img
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f32_to_half(v: f32) -> u16 {
        // Simple encoder for unit-test constants (normal positive/negative values and zero).
        if v == 0.0 {
            return 0;
        }
        let bits = v.to_bits();
        let sign = ((bits >> 16) & 0x8000) as u16;
        let exp = ((bits >> 23) & 0xFF) as i32 - 127 + 15;
        let man = ((bits >> 13) & 0x3FF) as u16;
        if exp <= 0 {
            sign
        } else if exp >= 31 {
            sign | 0x7C00
        } else {
            sign | ((exp as u16) << 10) | man
        }
    }

    fn px_fp16(r: f32, g: f32, b: f32) -> [u8; 8] {
        let mut out = [0u8; 8];
        out[0..2].copy_from_slice(&f32_to_half(r).to_le_bytes());
        out[2..4].copy_from_slice(&f32_to_half(g).to_le_bytes());
        out[4..6].copy_from_slice(&f32_to_half(b).to_le_bytes());
        out[6..8].copy_from_slice(&0x3C00u16.to_le_bytes());
        out
    }

    #[test]
    fn halves() {
        assert_eq!(half_to_f32(0x3C00), 1.0);
        assert_eq!(half_to_f32(0x4000), 2.0);
        assert_eq!(half_to_f32(0xBC00), -1.0);
        assert_eq!(half_to_f32(0x3800), 0.5);
        assert_eq!(half_to_f32(0), 0.0);
    }

    #[test]
    fn tone_curve() {
        assert_eq!(tone_map_channel(0.0), 0);
        assert_eq!(tone_map_channel(-1.0), 0);
        assert_eq!(tone_map_channel(0.5), 188); // exact sRGB of 0.5 linear
        assert!(tone_map_channel(1.0) >= 240);
        assert_eq!(tone_map_channel(100.0), 255);
        // Monotonic
        let mut last = 0;
        for i in 0..2000 {
            let v = tone_map_channel(i as f32 / 200.0);
            assert!(v >= last);
            last = v;
        }
    }

    #[test]
    fn pure_sdr_frame_keeps_exact_white_and_midtones() {
        // SDR white level 2500 (200 nits): scRGB 2.5 = SDR white (1.0), scRGB 1.25 = 0.5 linear.
        let mut buf = Vec::new();
        buf.extend_from_slice(&px_fp16(2.5, 2.5, 2.5));
        buf.extend_from_slice(&px_fp16(1.25, 1.25, 1.25));
        buf.extend_from_slice(&px_fp16(0.0, 0.0, 0.0));
        let img = tone_map_fp16(3, 1, &buf, 24, 2500);
        assert_eq!(img.pixel(0, 0), [255, 255, 255, 255]);
        assert_eq!(img.pixel(1, 0), [188, 188, 188, 255]);
        assert_eq!(img.pixel(2, 0), [0, 0, 0, 255]);
    }

    #[test]
    fn hdr_frame_preserves_highlight_separation_and_midtones() {
        // SDR white level 2000 (160 nits): scRGB values 0.4, 2.0 (1x), 4.0 (2x), 8.0 (4x).
        let mut buf = Vec::new();
        buf.extend_from_slice(&px_fp16(0.4, 0.4, 0.4)); // 0.2 linear (untouched midtone)
        buf.extend_from_slice(&px_fp16(2.0, 2.0, 2.0)); // 1.0x SDR white
        buf.extend_from_slice(&px_fp16(4.0, 4.0, 4.0)); // 2.0x HDR highlight
        buf.extend_from_slice(&px_fp16(8.0, 8.0, 8.0)); // 4.0x HDR peak
        let img = tone_map_fp16(4, 1, &buf, 32, 2000);
        let p0 = img.pixel(0, 0)[0];
        let p1 = img.pixel(1, 0)[0];
        let p2 = img.pixel(2, 0)[0];
        let p3 = img.pixel(3, 0)[0];
        assert_eq!(p0, linear_to_srgb_u8(0.2));
        assert!(
            p1 < p2 && p2 < p3,
            "expected separated HDR highlights: {p1} < {p2} < {p3}"
        );
        assert_eq!(p3, 255);
    }

    #[test]
    fn wide_gamut_negative_channels_stay_valid_and_saturated() {
        // Saturated P3 green in scRGB (negative red/blue), plus SDR mid-gray.
        let mut buf = Vec::new();
        buf.extend_from_slice(&px_fp16(-0.1, 0.8, -0.05));
        buf.extend_from_slice(&px_fp16(0.5, 0.5, 0.5));
        let img = tone_map_fp16(2, 1, &buf, 16, 1000);
        let p = img.pixel(0, 0);
        assert!(p[1] > p[0] && p[1] > p[2], "expected green dominant: {p:?}");
        assert_eq!(p[3], 255);
    }
}
