//! Live backdrop for Glass / Acrylic: Windows.Graphics.Capture of one monitor (our windows are excluded with
//! `WDA_EXCLUDEFROMCAPTURE`, see `Material::exclude_from_capture`), no cursor, no yellow border where allowed.
//!
//! Event-driven: Windows only delivers a frame when something on the monitor changed. `FrameArrived` runs on a
//! system worker thread: it parks the newest frame in a slot and wakes the UI thread (`live::wake`) only when
//! the change touches the area the material last painted (dirty regions, Windows 11 24H2+; older systems wake
//! on every frame), so a blinking caret elsewhere costs no redraw. The UI thread takes the parked frame while
//! painting and keeps it as a D2D bitmap until a newer one replaces it. Dropping a `Capture` stops the session
//! and frees the frame pool (the island is hidden, a game is in front, the surface changed).

use crate::gfx::Gpu;
use std::sync::{Arc, Mutex};
use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::{Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct2D::Common::{D2D1_ALPHA_MODE_IGNORE, D2D1_PIXEL_FORMAT};
use windows::Win32::Graphics::Direct2D::{D2D1_BITMAP_OPTIONS_NONE, D2D1_BITMAP_PROPERTIES1, ID2D1Bitmap1};
use windows::Win32::Graphics::Direct3D11::{ID3D11Multithread, ID3D11Texture2D};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Dxgi::IDXGISurface;
use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONULL, MonitorFromRect};
use windows::Win32::System::WinRT::Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::core::{IInspectable, Interface, Result};

pub(super) struct Capture {
    /// The monitor rect (screen px) this capture is for: the key the material looks captures up by.
    pub mon: RECT,
    /// `Gpu::generation` the pool was made on; a newer device needs a new capture.
    pub generation: u32,
    device: IDirect3DDevice,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    size: SizeInt32,
    shared: Arc<Shared>,
    /// The frame on screen (kept alive while its bitmap is in use) and its bitmap at the drawing DPI.
    frame: Option<(Direct3D11CaptureFrame, ID2D1Bitmap1)>,
    /// Counts the frames taken: tells a new picture from the one already seen.
    pub seq: u64,
}

/// Between the capture worker and the UI thread.
#[derive(Default)]
struct Shared {
    /// Newest frame the UI thread has not taken yet.
    parked: Mutex<Option<Direct3D11CaptureFrame>>,
    /// Capture px painted in the last burst of paints (a change outside them needs no redraw), and when.
    interest: Mutex<(Vec<RECT>, f64)>,
}

/// Whether this Windows can capture at all (Windows 10 1903+; exclusion needs 2004+, see `start`).
pub(super) fn supported() -> bool {
    GraphicsCaptureSession::IsSupported().unwrap_or(false)
}

impl Capture {
    pub fn start(gpu: &Gpu, mon: RECT) -> Result<Capture> {
        unsafe {
            let hmon = MonitorFromRect(&mon, MONITOR_DEFAULTTONULL);
            if hmon.is_invalid() {
                return Err(windows::core::Error::from(windows::Win32::Foundation::E_INVALIDARG));
            }
            // The frame pool touches our device from its worker thread.
            if let Ok(mt) = gpu.d3d.GetImmediateContext().and_then(|c| c.cast::<ID3D11Multithread>()) {
                let _ = mt.SetMultithreadProtected(true);
            }
            let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
            let item: GraphicsCaptureItem = interop.CreateForMonitor(hmon)?;
            let device: IDirect3DDevice = CreateDirect3D11DeviceFromDXGIDevice(&gpu.dxgi)?.cast()?;
            let size = item.Size()?;
            let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&device, DirectXPixelFormat::B8G8R8A8UIntNormalized, 2, size)?;
            let shared = Arc::new(Shared::default());
            let sh = shared.clone();
            pool.FrameArrived(&TypedEventHandler::<Direct3D11CaptureFramePool, IInspectable>::new(move |pool, _| {
                let Ok(f) = pool.ok().and_then(|p| p.TryGetNextFrame()) else { return Ok(()) };
                let dirty: Option<Vec<RECT>> = f
                    .DirtyRegions()
                    .ok()
                    .map(|v| v.into_iter().map(|r| RECT { left: r.X, top: r.Y, right: r.X + r.Width, bottom: r.Y + r.Height }).collect());
                let wake = sh.interest.lock().map_or(true, |i| touches(dirty.as_deref(), &i.0));
                if let Ok(mut p) = sh.parked.lock()
                    && let Some(old) = p.replace(f)
                {
                    let _ = old.Close();
                }
                if wake {
                    super::live::wake();
                }
                Ok(())
            }))?;
            let session = pool.CreateCaptureSession(&item)?;
            // IsCursorCaptureEnabled arrived with Windows 10 2004, the same release as WDA_EXCLUDEFROMCAPTURE:
            // without it our own windows would be in the capture (a feedback loop), so no live backdrop.
            session.SetIsCursorCaptureEnabled(false)?;
            // Windows 11: no yellow capture border (refused on Windows 10; harmless).
            let _ = session.SetIsBorderRequired(false);
            session.StartCapture()?;
            crate::log_info!("glass: capture started for {}x{}", size.Width, size.Height);
            Ok(Capture { mon, generation: gpu.generation, device, pool, session, size, shared, frame: None, seq: 0 })
        }
    }

    /// The newest captured picture of the monitor as a bitmap at `dpi` (1 bitmap px = 1 screen px), or the last
    /// one when nothing changed since. `None` until the first frame arrives.
    pub fn latest(&mut self, gpu: &Gpu, dpi: f32) -> Option<&ID2D1Bitmap1> {
        let newest = self.shared.parked.lock().ok().and_then(|mut p| p.take());
        if let Some(f) = newest {
            match bitmap(gpu, &f, dpi) {
                Ok(b) => {
                    self.seq += 1;
                    if let Some((old, _)) = self.frame.replace((f, b)) {
                        let _ = old.Close();
                    }
                }
                Err(e) => crate::log_warn!("glass: frame bitmap failed: {e}"),
            }
            // Resolution changed: the next frames come at the new size.
            if let Some(cs) = self.frame.as_ref().and_then(|(f, _)| f.ContentSize().ok())
                && (cs.Width, cs.Height) != (self.size.Width, self.size.Height)
                && cs.Width > 0
                && cs.Height > 0
            {
                self.size = cs;
                let _ = self.pool.Recreate(&self.device, DirectXPixelFormat::B8G8R8A8UIntNormalized, 2, cs);
            }
        }
        self.frame.as_ref().map(|(_, b)| b)
    }

    /// Records that `area` (capture px) was painted at `time`; paints more than 0.25 s apart start a new set.
    pub fn note_area(&self, area: RECT, time: f64) {
        if let Ok(mut i) = self.shared.interest.lock() {
            if time - i.1 > 0.25 {
                i.0.clear();
            }
            i.1 = time;
            if !i.0.contains(&area) {
                i.0.push(area);
            }
        }
    }
}

/// Whether a frame with these dirty rects (`None` = unknown) changes something under `interest`
/// (nothing painted yet = yes).
fn touches(dirty: Option<&[RECT]>, interest: &[RECT]) -> bool {
    let hit = |a: &RECT, b: &RECT| a.left < b.right && b.left < a.right && a.top < b.bottom && b.top < a.bottom;
    match dirty {
        None => true,
        Some(d) => interest.is_empty() || d.iter().any(|r| interest.iter().any(|i| hit(r, i))),
    }
}

fn bitmap(gpu: &Gpu, f: &Direct3D11CaptureFrame, dpi: f32) -> Result<ID2D1Bitmap1> {
    unsafe {
        let tex: ID3D11Texture2D = f.Surface()?.cast::<IDirect3DDxgiInterfaceAccess>()?.GetInterface()?;
        let surface: IDXGISurface = tex.cast()?;
        let props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_IGNORE },
            dpiX: dpi,
            dpiY: dpi,
            bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
            ..Default::default()
        };
        gpu.dc.CreateBitmapFromDxgiSurface(&surface, Some(&props))
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        if let Some((f, _)) = self.frame.take() {
            let _ = f.Close();
        }
        let _ = self.session.Close();
        let _ = self.pool.Close();
        if let Some(f) = self.shared.parked.lock().ok().and_then(|mut p| p.take()) {
            let _ = f.Close();
        }
        crate::log_info!("glass: capture stopped");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wakes_only_for_changes_under_the_painted_area() {
        let r = |left, top, right, bottom| RECT { left, top, right, bottom };
        let pill = [r(800, 0, 1100, 80)];
        assert!(touches(None, &pill), "no dirty info: always");
        assert!(touches(Some(&[r(0, 0, 10, 10)]), &[]), "nothing painted yet");
        assert!(touches(Some(&[r(1000, 70, 1200, 90)]), &pill));
        assert!(!touches(Some(&[r(100, 500, 102, 520)]), &pill), "a caret far away");
        assert!(!touches(Some(&[r(1100, 0, 1200, 80)]), &pill), "edges only touch");
        assert!(!touches(Some(&[]), &pill), "no change");
    }
}
