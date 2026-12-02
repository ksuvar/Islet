//! GPU plumbing shared by every window: one D3D11 device (BGRA), one D2D device + context, DWrite, WIC and
//! one DirectComposition device. Each window owns a [`Surface`] (a composition swapchain bound to its HWND).
//! Device loss: drawing returns an error for which [`is_device_lost`] is true; the app then builds a new
//! `Gpu` (with a higher `generation`) and calls `Surface::rebuild`. Cache GPU bitmaps per `generation`.
//!
//! Pacing: a frame presents only the windows that changed; the first of them presents with vsync
//! (`sync = 1`), the rest immediately, so one frame waits for one vblank however many windows there are.
//! When nothing presented with vsync (`Gpu::vsynced`), the app waits on `DwmFlush` instead.

pub mod a11y;
pub mod anim;
pub mod controls;
pub mod draw;
pub mod material;

pub use draw::{Canvas, Color, Font, Rect};

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::{
    Direct2D::{Common::*, *},
    Direct3D::*,
    Direct3D11::*,
    DirectComposition::*,
    DirectWrite::*,
    Dxgi::{Common::*, *},
    Imaging::*,
};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::core::*;

#[allow(dead_code)] // d3d/wic are for features (video, capture, image decode)
pub struct Gpu {
    pub d3d: ID3D11Device,
    pub dxgi: IDXGIDevice,
    pub factory: IDXGIFactory2,
    pub d2f: ID2D1Factory1,
    pub dc: ID2D1DeviceContext,
    pub dw: IDWriteFactory,
    pub wic: IWICImagingFactory,
    pub dcomp: IDCompositionDevice,
    pub brush: ID2D1SolidColorBrush,
    /// Bumped on every device re-creation; GPU resources made with an older generation are dead.
    pub generation: u32,
    /// "Segoe Fluent Icons" (Windows 11) or "Segoe MDL2 Assets" (Windows 10).
    pub icon_family: &'static str,
    pub(crate) formats: RefCell<HashMap<(Font, &'static str), IDWriteTextFormat>>,
    /// Some surface presented with vsync since the app last cleared it (frame pacing, see module doc).
    pub vsynced: Cell<bool>,
}

impl Gpu {
    pub fn new(warp: bool, generation: u32) -> Result<Self> {
        unsafe {
            let mut d3d = None;
            let driver = if warp { D3D_DRIVER_TYPE_WARP } else { D3D_DRIVER_TYPE_HARDWARE };
            // No driver worker threads on hardware: our frames are a few small D2D batches, and those threads
            // would idle for the whole session. WARP keeps its threads: it rasterizes on the CPU, and a
            // full-refresh card animation needs them.
            let threads = if warp { D3D11_CREATE_DEVICE_FLAG(0) } else { D3D11_CREATE_DEVICE_PREVENT_INTERNAL_THREADING_OPTIMIZATIONS };
            D3D11CreateDevice(
                None,
                driver,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | threads,
                None,
                D3D11_SDK_VERSION,
                Some(&mut d3d),
                None,
                None,
            )?;
            let d3d: ID3D11Device = d3d.ok_or_else(|| Error::from(E_FAIL))?;
            let dxgi: IDXGIDevice = d3d.cast()?;
            let factory: IDXGIFactory2 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))?;
            let d2f: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let dc = d2f.CreateDevice(&dxgi)?.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
            dc.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            let dw: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
            let dcomp: IDCompositionDevice = DCompositionCreateDevice(&dxgi)?;
            let brush = dc.CreateSolidColorBrush(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 1.0 }, None)?;
            let icon_family = if has_font(&dw, "Segoe Fluent Icons") { "Segoe Fluent Icons" } else { "Segoe MDL2 Assets" };
            crate::log_info!("gpu: generation {generation}, warp={warp}, icons={icon_family}");
            Ok(Self {
                d3d,
                dxgi,
                factory,
                d2f,
                dc,
                dw,
                wic,
                dcomp,
                brush,
                generation,
                icon_family,
                formats: RefCell::new(HashMap::new()),
                vsynced: Cell::new(false),
            })
        }
    }

    pub fn commit(&self) {
        unsafe {
            let _ = self.dcomp.Commit();
        }
    }
}

fn has_font(dw: &IDWriteFactory, family: &str) -> bool {
    unsafe {
        let mut coll = None;
        if dw.GetSystemFontCollection(&mut coll, false).is_err() {
            return false;
        }
        let Some(coll) = coll else { return false };
        let (mut idx, mut exists) = (0u32, BOOL(0));
        coll.FindFamilyName(&HSTRING::from(family), &mut idx, &mut exists).is_ok() && exists.as_bool()
    }
}

/// Seconds since the first call (process start, in practice): the time base for `Canvas::time` in feature
/// windows, so control springs can step while drawing.
pub fn clock() -> f64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_secs_f64()
}

pub fn is_device_lost(e: &Error) -> bool {
    let c = e.code();
    c == D2DERR_RECREATE_TARGET || c == DXGI_ERROR_DEVICE_REMOVED || c == DXGI_ERROR_DEVICE_RESET
}

/// A composition swapchain bound to one HWND. Size is in physical pixels; drawing is in DIPs at `dpi`.
pub struct Surface {
    pub hwnd: HWND,
    swap: IDXGISwapChain1,
    /// An HWND accepts one DComp target at a time: `rebuild` releases this before binding a new one.
    target: Option<IDCompositionTarget>,
    visual: IDCompositionVisual,
    bmp: Option<ID2D1Bitmap1>,
    pub px_w: u32,
    pub px_h: u32,
    pub dpi: f32,
}

impl Surface {
    pub fn new(gpu: &Gpu, hwnd: HWND, px_w: u32, px_h: u32, dpi: f32) -> Result<Self> {
        unsafe {
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: px_w.max(1),
                Height: px_h.max(1),
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
                ..Default::default()
            };
            let swap = gpu.factory.CreateSwapChainForComposition(&gpu.dxgi, &desc, None)?;
            let target = gpu.dcomp.CreateTargetForHwnd(hwnd, true)?;
            let visual = gpu.dcomp.CreateVisual()?;
            visual.SetContent(&swap)?;
            target.SetRoot(&visual)?;
            Ok(Self { hwnd, swap, target: Some(target), visual, bmp: None, px_w: px_w.max(1), px_h: px_h.max(1), dpi })
        }
    }

    /// Re-creates everything on a new device (after device loss), keeping size and DPI.
    pub fn rebuild(&mut self, gpu: &Gpu) -> Result<()> {
        self.bmp = None;
        // Unbind the old (dead) device's target first, or CreateTargetForHwnd fails: window already composed.
        if let Some(t) = self.target.take() {
            unsafe {
                let _ = t.SetRoot(None::<&IDCompositionVisual>);
            }
        }
        *self = Surface::new(gpu, self.hwnd, self.px_w, self.px_h, self.dpi)?;
        Ok(())
    }

    /// Resizes the swapchain buffers. Cheap when the size is unchanged.
    pub fn resize(&mut self, px_w: u32, px_h: u32, dpi: f32) -> Result<()> {
        self.dpi = dpi;
        let (w, h) = (px_w.max(1), px_h.max(1));
        if (w, h) == (self.px_w, self.px_h) {
            return Ok(());
        }
        self.bmp = None;
        unsafe { self.swap.ResizeBuffers(2, w, h, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SWAP_CHAIN_FLAG(0))? };
        self.px_w = w;
        self.px_h = h;
        Ok(())
    }

    /// Moves the content inside the window (physical px). Takes effect on the next `Gpu::commit`.
    pub fn set_offset(&self, x: f32, y: f32) {
        unsafe {
            let _ = self.visual.SetOffsetX2(x);
            let _ = self.visual.SetOffsetY2(y);
        }
    }

    /// Clears to transparent, runs `f`, then presents with `sync` vblanks (1 = vsync, 0 = immediate).
    pub fn draw(&mut self, gpu: &Gpu, pal: material::Palette, time: f64, sync: u32, f: impl FnOnce(&mut Canvas)) -> Result<()> {
        unsafe {
            if self.bmp.is_none() {
                let surface: IDXGISurface = self.swap.GetBuffer(0)?;
                let props = D2D1_BITMAP_PROPERTIES1 {
                    pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                    dpiX: self.dpi,
                    dpiY: self.dpi,
                    bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                    ..Default::default()
                };
                self.bmp = Some(gpu.dc.CreateBitmapFromDxgiSurface(&surface, Some(&props))?);
            }
            let dc = &gpu.dc;
            let target: ID2D1Image = self.bmp.as_ref().ok_or_else(|| Error::from(E_FAIL))?.cast()?;
            dc.SetTarget(&target);
            dc.SetDpi(self.dpi, self.dpi);
            dc.BeginDraw();
            dc.SetTransform(&windows_numerics::Matrix3x2::identity());
            dc.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
            let mut c = Canvas::new(gpu, pal, time);
            f(&mut c);
            let r = dc.EndDraw(None, None);
            dc.SetTarget(None::<&ID2D1Image>);
            r?;
            if sync > 0 {
                gpu.vsynced.set(true);
            }
            self.swap.Present(sync, DXGI_PRESENT(0)).ok()
        }
    }
}
