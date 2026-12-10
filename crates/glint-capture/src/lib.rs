//! Screen capture for Glint.
//!
//! SDR monitors are grabbed with GDI `BitBlt` (fast, no yellow border, no GPU state kept).
//! HDR monitors are detected via `QueryDisplayConfig` (in `user32.dll`, zero DirectX DLLs loaded
//! on SDR systems) and automatically captured in FP16 scRGB (via DXGI Desktop Duplication, or
//! WGC FP16 under Wind / rotated displays), then adaptively tone-mapped to sRGB.

pub mod gdi;
pub mod hdr;
pub mod monitors;
pub mod wgc;
pub mod windows_list;

use glint_core::geom::virtual_bounds;
use glint_core::{Image, Monitor, Rect};

/// A frozen copy of the desktop.
#[derive(Debug)]
pub struct Frame {
    /// The whole virtual desktop. Pixel (0,0) is virtual point `origin`.
    pub image: Image,
    /// Virtual-desktop coordinates of the image's top-left pixel.
    pub origin: (i32, i32),
    pub monitors: Vec<Monitor>,
    /// Things that went wrong but did not stop the capture (for the log).
    pub notes: Vec<String>,
}

impl Frame {
    /// The virtual-desktop rectangle the image covers.
    pub fn bounds(&self) -> Rect {
        Rect::new(
            self.origin.0,
            self.origin.1,
            self.image.width as i32,
            self.image.height as i32,
        )
    }

    /// Crops a rectangle given in virtual-desktop coordinates.
    pub fn crop_virtual(&self, r: &Rect) -> Image {
        self.image
            .crop(&r.translate(-self.origin.0, -self.origin.1))
    }
}

/// Grabs every monitor. Needs a per-monitor-DPI-aware process.
/// `hdr_correct`: automatically capture HDR monitors in FP16 scRGB and tone-map them to sRGB.
pub fn capture_desktop(hdr_correct: bool) -> Result<Frame, String> {
    let monitors = monitors::enumerate();
    if monitors.is_empty() {
        return Err("no monitors found".into());
    }
    let vb = virtual_bounds(&monitors);
    let mut notes = Vec::new();
    let hdr_infos: Vec<hdr::DisplayHdrInfo> = monitors
        .iter()
        .map(|m| {
            if hdr_correct {
                hdr::display_hdr_info(&m.device)
            } else {
                hdr::DisplayHdrInfo::default()
            }
        })
        .collect();
    let any_hdr = hdr_infos.iter().any(|i| i.enabled);
    if !any_hdr {
        let image = gdi::capture(&vb)?;
        return Ok(Frame {
            image,
            origin: (vb.x, vb.y),
            monitors,
            notes,
        });
    }

    let all_hdr = hdr_infos.iter().all(|i| i.enabled);
    let mut image = if all_hdr {
        Image::new(vb.w as u32, vb.h as u32)
    } else {
        gdi::capture(&vb)?
    };
    let dxgi_outs = match hdr::hdr_outputs() {
        Ok(outs) => outs,
        Err(e) => {
            notes.push(format!("HDR output enumeration failed: {e}"));
            Vec::new()
        }
    };
    for (m, info) in monitors.iter().zip(&hdr_infos) {
        if !info.enabled {
            continue;
        }
        let captured = dxgi_outs
            .iter()
            .find(|o| o.device == m.device)
            .map(hdr::capture_output)
            .unwrap_or_else(|| Err("no matching DXGI HDR output".into()))
            .or_else(|e1| {
                // Rotated HDR monitors or DXGI access errors fall back to WGC FP16.
                wgc::capture_monitor(&m.rect, Some(info.sdr_white_level))
                    .map_err(|e2| format!("DXGI: {e1}; WGC: {e2}"))
            });
        match captured {
            Ok(img) => image.blit(&img, m.rect.x - vb.x, m.rect.y - vb.y),
            Err(e) => {
                notes.push(format!(
                    "HDR capture of {} failed, falling back to GDI: {e}",
                    m.device
                ));
                if all_hdr {
                    if let Ok(gdi_img) = gdi::capture(&m.rect) {
                        image.blit(&gdi_img, m.rect.x - vb.x, m.rect.y - vb.y);
                    }
                }
            }
        }
    }
    Ok(Frame {
        image,
        origin: (vb.x, vb.y),
        monitors,
        notes,
    })
}

/// Grabs every monitor via Windows.Graphics.Capture (used when Wind is running so capture sees
/// the unzoomed desktop without blinking). HDR monitors capture in FP16 scRGB when `hdr_correct`
/// is true.
pub fn capture_desktop_wgc(hdr_correct: bool) -> Result<Frame, String> {
    let monitors = monitors::enumerate();
    if monitors.is_empty() {
        return Err("no monitors found".into());
    }
    let vb = virtual_bounds(&monitors);
    let mut image = Image::new(vb.w as u32, vb.h as u32);
    let mut notes = Vec::new();
    for m in &monitors {
        let hdr_white = if hdr_correct {
            let info = hdr::display_hdr_info(&m.device);
            info.enabled.then_some(info.sdr_white_level)
        } else {
            None
        };
        let img = wgc::capture_monitor(&m.rect, hdr_white)?;
        if hdr_white.is_some() {
            notes.push(format!(
                "HDR colour-corrected {} via WGC FP16 (white={})",
                m.device,
                hdr_white.unwrap_or(1000)
            ));
        }
        image.blit(&img, m.rect.x - vb.x, m.rect.y - vb.y);
    }
    Ok(Frame {
        image,
        origin: (vb.x, vb.y),
        monitors,
        notes,
    })
}

/// A made-up desktop (a colour gradient) with the real monitor layout. End-to-end tests use it,
/// because a hidden test desktop has no screen to copy from.
pub fn synthetic_desktop() -> Frame {
    let monitors = monitors::enumerate();
    let vb = virtual_bounds(&monitors);
    let mut image = Image::new(vb.w.max(1) as u32, vb.h.max(1) as u32);
    let (w, h) = (image.width as usize, image.height as usize);
    for (i, px) in image.data.chunks_exact_mut(4).enumerate() {
        let (x, y) = (i % w, i / w);
        px.copy_from_slice(&[(x * 255 / w) as u8, (y * 255 / h) as u8, 128, 255]);
    }
    Frame {
        image,
        origin: (vb.x, vb.y),
        monitors,
        notes: vec!["synthetic desktop".into()],
    }
}

/// Turns on per-monitor DPI awareness v2 for this process (tests and tools; the apps use a manifest).
pub fn make_dpi_aware() {
    use windows::Win32::UI::HiDpi::{
        SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    };
    let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reads the real screen; harmless and quick, so it runs by default.
    #[test]
    fn captures_the_desktop() {
        make_dpi_aware();
        let t = std::time::Instant::now();
        let f = match capture_desktop(false) {
            Ok(f) => f,
            // CI runners may have no interactive screen to copy from.
            Err(e) if std::env::var_os("CI").is_some() => {
                eprintln!("skipped on CI: {e}");
                return;
            }
            Err(e) => panic!("capture: {e}"),
        };
        let ms = t.elapsed().as_millis();
        eprintln!(
            "captured {:?} at {:?} in {ms} ms, notes: {:?}",
            f.image, f.origin, f.notes
        );
        assert_eq!(f.bounds(), virtual_bounds(&f.monitors));
        let m = &f.monitors[0];
        let crop = f.crop_virtual(&Rect::new(m.rect.x, m.rect.y, 10, 10));
        assert_eq!((crop.width, crop.height), (10, 10));
        assert!(
            crop.data.chunks_exact(4).all(|p| p[3] == 255),
            "GDI capture must be opaque"
        );
    }
}
